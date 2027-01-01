//! Unix backend: `openpty`, with the child as the leader of a session of
//! its own whose controlling terminal is the pseudo-terminal.

use crate::SpawnOptions;
use std::{
    fs::File,
    io, mem,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::process::CommandExt,
    },
    process::{Command, Stdio},
    ptr,
    sync::OnceLock,
};

fn last_err() -> io::Error {
    io::Error::last_os_error()
}

fn check(result: libc::c_int) -> io::Result<libc::c_int> {
    if result < 0 { Err(last_err()) } else { Ok(result) }
}

pub struct Pty {
    /// Our end of the pseudo-terminal; None once closed.
    master: Option<OwnedFd>,
    /// Dropping this is what tells the reader that the terminal closed.
    closing: Option<OwnedFd>,
    pid: libc::pid_t,
    /// The exit code, once the child has been waited for.
    exited: OnceLock<u32>,
    reader: Option<Reader>,
    writer: Option<File>,
}

/// The output stream. It ends when the child side of the terminal is
/// gone, or when the [`Pty`] is closed and what was left has been read:
/// a program the shell left running may keep the child side open.
struct Reader {
    master: File,
    closed: OwnedFd,
}

impl io::Read for Reader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            let mut fds = [libc::pollfd { fd: self.master.as_raw_fd(), events: libc::POLLIN, revents: 0 }, libc::pollfd { fd: self.closed.as_raw_fd(), events: 0, revents: 0 }];
            // SAFETY: `fds` is two valid entries for the length of the call.
            if unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) } < 0 {
                match last_err() {
                    e if e.kind() == io::ErrorKind::Interrupted => continue,
                    e => return Err(e),
                }
            }
            if fds[0].revents != 0 {
                return match self.master.read(buf) {
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    // Linux reports the child side closing as an error.
                    Err(e) if e.raw_os_error() == Some(libc::EIO) => Ok(0),
                    other => other,
                };
            }
            if fds[1].revents != 0 {
                return Ok(0);
            }
        }
    }
}

/// The program and arguments of a command line: words are separated by
/// blanks; quotes of either kind keep blanks in a word, and a backslash
/// outside single quotes takes the next character as it is.
fn words(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut quote = None;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match (c, quote) {
            ('\\', None) => word.get_or_insert_default().extend(chars.next()),
            ('\\', Some('"')) if matches!(chars.peek(), Some('"' | '\\')) => word.get_or_insert_default().extend(chars.next()),
            ('"' | '\'', None) => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            (c, Some(q)) if c == q => quote = None,
            (c, None) if c.is_whitespace() => words.extend(word.take()),
            (c, _) => word.get_or_insert_default().push(c),
        }
    }
    words.extend(word);
    words
}

fn size(cols: u16, rows: u16) -> libc::winsize {
    libc::winsize { ws_col: cols, ws_row: rows, ws_xpixel: 0, ws_ypixel: 0 }
}

/// A pipe that no program started from here inherits.
fn pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0; 2];
    // SAFETY: `fds` has room for the two descriptors, which are ours.
    // Linux closes them on exec from the start, so no program started
    // by another thread in between gets them; macOS has no `pipe2`.
    unsafe {
        #[cfg(target_os = "linux")]
        check(libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC))?;
        #[cfg(not(target_os = "linux"))]
        check(libc::pipe(fds.as_mut_ptr()))?;
        let pair = (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1]));
        #[cfg(not(target_os = "linux"))]
        for fd in fds {
            check(libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC))?;
        }
        Ok(pair)
    }
}

impl Pty {
    pub fn spawn(opts: &SpawnOptions) -> io::Result<Self> {
        let argv = words(&opts.command_line);
        let Some((program, args)) = argv.split_first() else {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "empty command line"));
        };

        let (mut master, mut slave) = (-1, -1);
        // SAFETY: the pointers are to our own variables; the descriptors
        // returned are owned from here on, and the terminal settings are
        // read and written through a descriptor that is open.
        // macOS takes the settings and size as mutable pointers, Linux as const.
        let mut winsize = size(opts.cols, opts.rows);
        let (master, slave) = unsafe {
            check(libc::openpty(&mut master, &mut slave, ptr::null_mut(), ptr::null_mut(), &raw mut winsize))?;
            let pair = (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave));
            // Neither end goes to a program started from here, by this
            // call or any other: the child gets the child side as its
            // standard streams, which are copies made without the flag.
            check(libc::fcntl(master, libc::F_SETFD, libc::FD_CLOEXEC))?;
            check(libc::fcntl(slave, libc::F_SETFD, libc::FD_CLOEXEC))?;
            // Input is UTF-8, so erasing a character erases all its bytes.
            let mut mode: libc::termios = mem::zeroed();
            if libc::tcgetattr(slave, &mut mode) == 0 {
                mode.c_iflag |= libc::IUTF8;
                libc::tcsetattr(slave, libc::TCSANOW, &mode);
            }
            pair
        };

        let mut command = Command::new(program);
        command.args(args).envs(opts.env.iter().map(|(k, v)| (k, v)));
        if let Some(cwd) = &opts.cwd {
            command.current_dir(cwd);
        }
        command.stdin(Stdio::from(slave.try_clone()?)).stdout(Stdio::from(slave.try_clone()?)).stderr(Stdio::from(slave));
        // SAFETY: only system calls that are safe after fork. By the time
        // this runs, standard input is the child side of the terminal.
        unsafe {
            command.pre_exec(|| {
                check(libc::setsid())?;
                check(libc::ioctl(0, libc::TIOCSCTTY as _, 0))?;
                Ok(())
            });
        }
        // Everything that can fail is made before the child is: once it
        // runs, there has to be a `Pty` that owns it.
        let (closed, closing) = pipe()?;
        let reader = Reader { master: File::from(master.try_clone()?), closed };
        let writer = File::from(master.try_clone()?);
        // The exit code is collected here, not by the standard library.
        let pid = command.spawn()?.id() as libc::pid_t;
        drop(command); // with our copies of the child side
        Ok(Pty { master: Some(master), closing: Some(closing), pid, exited: OnceLock::new(), reader: Some(reader), writer: Some(writer) })
    }

    pub fn take_reader(&mut self) -> Option<Box<dyn io::Read + Send>> {
        self.reader.take().map(|f| Box::new(f) as _)
    }

    pub fn take_writer(&mut self) -> Option<Box<dyn io::Write + Send>> {
        self.writer.take().map(|f| Box::new(f) as _)
    }

    pub fn resize(&self, cols: u16, rows: u16) -> io::Result<()> {
        let Some(master) = &self.master else {
            return Err(io::Error::new(io::ErrorKind::NotConnected, "pty closed"));
        };
        // SAFETY: the descriptor is open and the size outlives the call.
        check(unsafe { libc::ioctl(master.as_raw_fd(), libc::TIOCSWINSZ, &size(cols, rows)) }).map(drop)
    }

    fn reap(&self, flags: libc::c_int) -> io::Result<Option<u32>> {
        loop {
            if let Some(code) = self.exited.get() {
                return Ok(Some(*code));
            }
            let mut status = 0;
            // SAFETY: `status` is ours, and the child is ours to wait for.
            match unsafe { libc::waitpid(self.pid, &mut status, flags) } {
                0 => return Ok(None),
                pid if pid == self.pid => {
                    let code = if libc::WIFEXITED(status) { libc::WEXITSTATUS(status) } else { 128 + libc::WTERMSIG(status) };
                    let _ = self.exited.set(code as u32);
                }
                _ => match last_err() {
                    e if e.kind() == io::ErrorKind::Interrupted => {}
                    // Another thread collected it between the two looks.
                    e if e.raw_os_error() == Some(libc::ECHILD) && self.exited.get().is_some() => {}
                    e => return Err(e),
                },
            }
        }
    }

    pub fn wait(&self) -> io::Result<u32> {
        self.reap(0).map(|code| code.unwrap_or_default())
    }

    pub fn try_wait(&self) -> io::Result<Option<u32>> {
        self.reap(libc::WNOHANG)
    }

    fn signal(&self, target: libc::pid_t, signal: libc::c_int) -> io::Result<()> {
        // A child that has been waited for has no process to signal, and
        // its number may be another's by now.
        if self.try_wait()?.is_some() {
            return Ok(());
        }
        // SAFETY: a plain system call.
        check(unsafe { libc::kill(target, signal) }).map(drop)
    }

    pub fn kill(&self) -> io::Result<()> {
        self.signal(self.pid, libc::SIGKILL)
    }

    pub fn close(&mut self) {
        if self.master.take().is_some() {
            // What a terminal going away means to the programs in it.
            let _ = self.signal(-self.pid, libc::SIGHUP);
            self.closing = None;
        }
    }

    /// The terminal, and the child's number.
    pub fn handles(&self) -> io::Result<Vec<u64>> {
        let Some(master) = &self.master else {
            return Err(io::Error::new(io::ErrorKind::NotConnected, "pty closed"));
        };
        Ok(vec![master.as_raw_fd() as u64, self.pid as u64])
    }

    /// # Safety
    /// See [`crate::Pty::from_handles`].
    pub unsafe fn from_handles(handles: &[u64]) -> io::Result<Self> {
        let &[master, pid] = handles else {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "not the handles of a pty"));
        };
        let (fd, pid) = (master as libc::c_int, pid as libc::pid_t);
        // SAFETY: asked of a number that may be no descriptor at all; that
        // it is ours alone is the caller's word.
        let master = unsafe {
            check(libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC))?;
            OwnedFd::from_raw_fd(fd)
        };
        let (closed, closing) = pipe()?;
        let reader = Reader { master: File::from(master.try_clone()?), closed };
        let writer = File::from(master.try_clone()?);
        Ok(Pty { master: Some(master), closing: Some(closing), pid, exited: OnceLock::new(), reader: Some(reader), writer: Some(writer) })
    }

    pub fn inherit(&self, yes: bool) -> io::Result<()> {
        let Some(master) = &self.master else { return Ok(()) };
        // SAFETY: the descriptor is open.
        check(unsafe { libc::fcntl(master.as_raw_fd(), libc::F_SETFD, if yes { 0 } else { libc::FD_CLOEXEC }) }).map(drop)
    }

    /// The reader is told that the terminal closed, which it has not.
    pub fn interrupt<T>(&mut self, _thread: &std::thread::JoinHandle<T>) {
        self.closing = None;
    }

    pub fn read_on(&mut self, _reader: Box<dyn io::Read + Send>) -> io::Result<Box<dyn io::Read + Send>> {
        let Some(master) = &self.master else {
            return Err(io::Error::new(io::ErrorKind::NotConnected, "pty closed"));
        };
        let (closed, closing) = pipe()?;
        let reader = Reader { master: File::from(master.try_clone()?), closed };
        self.closing = Some(closing);
        Ok(Box::new(reader))
    }

    /// Nothing to watch with: here the reader sees the end of the
    /// stream when the child is gone.
    pub fn exit_watch(&self) -> Option<Box<dyn FnOnce() + Send>> {
        None
    }
}

impl Drop for Pty {
    fn drop(&mut self) {
        self.close();
        // A child just told to go has rarely gone yet, and nobody is left
        // to wait for it: without this it stays in the process table,
        // dead, for as long as Beacon runs.
        if !matches!(self.try_wait(), Ok(Some(_))) {
            let pid = self.pid;
            let _ = std::thread::Builder::new().name("pty-reap".into()).stack_size(64 * 1024).spawn(move || {
                let mut status = 0;
                // SAFETY: `status` is ours, and so is the child: only this
                // thread waits for it from here on.
                while unsafe { libc::waitpid(pid, &mut status, 0) } < 0 && last_err().kind() == io::ErrorKind::Interrupted {}
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::words;

    #[test]
    fn command_lines_split_into_words() {
        assert_eq!(words("  bash   -l "), ["bash", "-l"]);
        assert_eq!(words(r#"sh -c "echo 'a b'; echo \"c\"" ''"#), ["sh", "-c", r#"echo 'a b'; echo "c""#, ""]);
        assert_eq!(words(r"/opt/my\ tools/run 'it''s' a\\b"), ["/opt/my tools/run", "its", r"a\b"]);
        assert!(words("   ").is_empty());
    }
}
