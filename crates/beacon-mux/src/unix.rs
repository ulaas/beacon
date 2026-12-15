//! The Unix transport: a socket in the user's runtime directory, and a
//! daemon started in a session of its own.

use crate::client::Launch;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use tokio::net::{UnixListener, UnixStream};

/// One connection, as the daemon and as the client hold it.
pub type ServerStream = UnixStream;
pub type ClientStream = UnixStream;

/// The socket the current user's daemon listens on. It is called a
/// pipe everywhere, after the Windows transport.
pub fn default_pipe() -> String {
    pipe_of(crate::protocol::VERSION)
}

/// Whether a daemon listens on `pipe`.
pub fn listening(pipe: &str) -> bool {
    std::os::unix::net::UnixStream::connect(pipe).is_ok()
}

/// End the process serving `pipe`, if its program is called beacon,
/// and wait for it to be gone.
#[cfg(target_os = "linux")]
pub fn end_daemon(pipe: &str) -> io::Result<()> {
    let ours = std::os::unix::net::UnixStream::connect(pipe)?;
    // SAFETY: the structure and its length are ours and outlive the call.
    let pid = unsafe {
        let mut peer: libc::ucred = std::mem::zeroed();
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        if libc::getsockopt(ours.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, (&mut peer as *mut libc::ucred).cast(), &mut len) != 0 {
            return Err(io::Error::last_os_error());
        }
        peer.pid
    };
    let program = std::fs::read_link(format!("/proc/{pid}/exe"))?;
    if !program.file_name().is_some_and(|name| name.to_string_lossy().starts_with("beacon")) {
        return Err(io::Error::other(format!("the socket is served by {}, which is not Beacon; it was left alone", program.display())));
    }
    // SAFETY: a plain system call.
    if unsafe { libc::kill(pid, libc::SIGTERM) } != 0 {
        return Err(io::Error::last_os_error());
    }
    drop(ours);
    for _ in 0..200 {
        if !listening(pipe) {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    Err(io::Error::new(io::ErrorKind::TimedOut, "the daemon did not end"))
}

#[cfg(not(target_os = "linux"))]
pub fn end_daemon(_pipe: &str) -> io::Result<()> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "ending a daemon of another version is not supported here"))
}

/// The user this process runs as.
fn uid() -> u32 {
    // SAFETY: a plain system call that cannot fail.
    unsafe { libc::getuid() }
}

/// Where the sockets go when the user has no runtime directory: a
/// directory of the user's own in /tmp, where anyone can make files.
fn shared_dir() -> PathBuf {
    PathBuf::from(format!("/tmp/beacon-{}", uid()))
}

/// The socket of the current user's daemon of protocol version `version`.
pub fn pipe_of(version: u32) -> String {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").filter(|dir| !dir.is_empty()).map(PathBuf::from);
    let path = match runtime {
        Some(dir) => dir.join(format!("beacon-mux-v{version}.sock")),
        // Where the daemons before version 9 had theirs, to find those.
        None if version < 9 => std::env::temp_dir().join(format!("beacon-mux-v{version}-{}.sock", uid())),
        None => shared_dir().join(format!("beacon-mux-v{version}.sock")),
    };
    path.to_string_lossy().into_owned()
}

/// For a socket in [`shared_dir`]: fail unless that directory is the
/// user's alone and really a directory. Anyone could have made one by
/// its name first, or a link by its name to somewhere else. With `make`
/// it is made if it is not there. Sockets elsewhere are not looked at.
fn check_dir(pipe: &str, make: bool) -> io::Result<()> {
    let dir = shared_dir();
    if Path::new(pipe).parent() != Some(dir.as_path()) {
        return Ok(());
    }
    if make {
        match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
            _ => {}
        }
    }
    // Not following a link: a link is not a directory.
    let found = std::fs::symlink_metadata(&dir)?;
    if !found.file_type().is_dir() || found.uid() != uid() || found.mode() & 0o077 != 0 {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, format!("{} is not a directory of this user's alone; it was left alone", dir.display())));
    }
    Ok(())
}

/// Fail unless the other end of `stream` is a process of this user's.
fn same_user(stream: &UnixStream) -> io::Result<()> {
    if stream.peer_cred()?.uid() != uid() {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "the other end of the session daemon's socket is another user's; nothing was said to it"));
    }
    Ok(())
}

/// Where the daemon takes connections.
pub struct Listener {
    pipe: String,
    server: UnixListener,
    /// The device and file number of the socket this daemon made.
    made: (u64, u64),
    /// Held, locked, for as long as the daemon lives: see `bind`.
    _lock: std::fs::File,
}

impl Listener {
    /// Fails at once if another daemon already owns the socket.
    pub fn bind(pipe: &str) -> io::Result<Self> {
        check_dir(pipe, true)?;
        // One daemon at a time has the lock beside the socket, for as
        // long as it lives. Without it, two that start together could
        // each take the other's new socket for one left behind, and
        // remove it. The lock file is never removed.
        let lock = std::fs::OpenOptions::new().write(true).create(true).truncate(false).mode(0o600).open(format!("{pipe}.lock"))?;
        // SAFETY: a plain system call on a file that is open.
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            let e = io::Error::last_os_error();
            return Err(if e.kind() == io::ErrorKind::WouldBlock { io::Error::new(io::ErrorKind::AddrInUse, "another session daemon has the socket") } else { e });
        }
        // With the lock held, a file at the path is what a daemon that
        // was killed left behind, unless somebody answers there: a
        // daemon from before there was a lock.
        if std::os::unix::net::UnixStream::connect(pipe).is_ok() {
            return Err(io::Error::new(io::ErrorKind::AddrInUse, "another session daemon answers on the socket"));
        }
        match std::fs::remove_file(pipe) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        // Only this user may connect, wherever the socket is, and from
        // the moment it is there: the mask is in place while it is made.
        // SAFETY: plain system calls that cannot fail.
        let mask = unsafe { libc::umask(0o177) };
        let server = UnixListener::bind(pipe);
        unsafe { libc::umask(mask) };
        let server = server?;
        let made = std::fs::symlink_metadata(pipe)?;
        Ok(Listener { pipe: pipe.to_string(), server, made: (made.dev(), made.ino()), _lock: lock })
    }

    /// The next client to connect.
    pub async fn accept(&mut self) -> io::Result<ServerStream> {
        loop {
            let stream = self.server.accept().await?.0;
            // Another user's process that got this far is hung up on.
            if same_user(&stream).is_ok() {
                return Ok(stream);
            }
        }
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        // Only the socket this daemon made: the path may be another's by now.
        if std::fs::symlink_metadata(&self.pipe).is_ok_and(|found| (found.dev(), found.ino()) == self.made) {
            let _ = std::fs::remove_file(&self.pipe);
        }
    }
}

/// Connect to the daemon on `pipe`: `NotFound` if none is listening,
/// `PermissionDenied` if what listens there is not this user's.
pub async fn connect(pipe: &str) -> io::Result<ClientStream> {
    check_dir(pipe, false)?;
    let stream = UnixStream::connect(pipe).await.map_err(|e| match e.kind() {
        // The socket of a daemon that is gone.
        io::ErrorKind::ConnectionRefused => io::Error::new(io::ErrorKind::NotFound, e),
        _ => e,
    })?;
    same_user(&stream)?;
    Ok(stream)
}

/// Start the daemon as a process of its own: in a new session, with no
/// terminal and none of our standard streams, so it does not keep the
/// terminal or pipes of whoever started this program open after we are
/// gone, and is not ended along with us.
pub fn start_detached(launch: &Launch) -> io::Result<()> {
    let mut command = Command::new(&launch.program);
    command.args(&launch.args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    // SAFETY: only system calls that are safe after fork. The process
    // we wait for below is the one in between, which ends at once: the
    // daemon is its child, and so is nobody's to wait for.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(io::Error::last_os_error());
            }
            match libc::fork() {
                0 => Ok(()),
                pid if pid > 0 => libc::_exit(0),
                _ => Err(io::Error::last_os_error()),
            }
        });
    }
    command.spawn()?.wait().map(drop)
}
