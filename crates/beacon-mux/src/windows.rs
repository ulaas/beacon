//! The Windows transport: a named pipe, and a daemon started with no
//! console.

use crate::client::Launch;
use std::io;
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions};

/// One connection, as the daemon and as the client hold it.
pub type ServerStream = NamedPipeServer;
pub type ClientStream = NamedPipeClient;

/// The pipe the current user's daemon listens on.
pub fn default_pipe() -> String {
    pipe_of(crate::protocol::VERSION)
}

/// The pipe of the current user's daemon of protocol version `version`.
pub fn pipe_of(version: u32) -> String {
    let user: String = std::env::var("USERNAME").unwrap_or_default().chars().filter(|c| c.is_alphanumeric()).collect();
    format!(r"\\.\pipe\beacon-mux-v{version}-{user}")
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// The identifier of the user this process runs as, in memory aligned
/// as the system wants it.
fn user_sid() -> io::Result<Vec<u32>> {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::Security::{GetLengthSid, GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    // SAFETY: the buffer is aligned for and larger than any TOKEN_USER
    // with its identifier, which is read only after the call filled it
    // in and copied out before the buffer goes; the token is closed once.
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut user = [0u64; 32];
        let mut len = 0u32;
        let got = GetTokenInformation(token, TokenUser, user.as_mut_ptr().cast(), std::mem::size_of_val(&user) as u32, &mut len);
        let failed = io::Error::last_os_error();
        CloseHandle(token);
        if got == 0 {
            return Err(failed);
        }
        let sid = (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid;
        let mut copy = vec![0u32; (GetLengthSid(sid) as usize).div_ceil(4)];
        std::ptr::copy_nonoverlapping(sid.cast::<u8>(), copy.as_mut_ptr().cast::<u8>(), GetLengthSid(sid) as usize);
        Ok(copy)
    }
}

/// One more instance of the pipe, the first of them if `first`, that
/// belongs to this user and that nobody else may open: the pipe's name
/// can be guessed, and what is said over it runs commands.
fn create(pipe: &str, first: bool) -> io::Result<NamedPipeServer> {
    use windows_sys::Win32::Security::{ACCESS_ALLOWED_ACE, ACL, ACL_REVISION, AddAccessAllowedAce, InitializeAcl, InitializeSecurityDescriptor, PSECURITY_DESCRIPTOR, SE_DACL_PROTECTED, SECURITY_ATTRIBUTES, SECURITY_DESCRIPTOR, SetSecurityDescriptorControl, SetSecurityDescriptorDacl, SetSecurityDescriptorOwner};
    const SECURITY_DESCRIPTOR_REVISION: u32 = 1;
    const FILE_ALL_ACCESS: u32 = 0x001F_01FF;
    let mut sid = user_sid()?;
    // Room for the list's header and its one entry, which ends in the identifier.
    let mut acl = vec![0u32; (std::mem::size_of::<ACL>() + std::mem::size_of::<ACCESS_ALLOWED_ACE>()).div_ceil(4) + sid.len()];
    // SAFETY: the list, the identifier and the descriptor that points at
    // both live until the pipe is made, which copies what it needs; each
    // is as large and as aligned as the call filling it in expects.
    unsafe {
        let mut descriptor: SECURITY_DESCRIPTOR = std::mem::zeroed();
        let sd: PSECURITY_DESCRIPTOR = (&raw mut descriptor).cast();
        if InitializeAcl(acl.as_mut_ptr().cast(), (acl.len() * 4) as u32, ACL_REVISION) == 0
            || AddAccessAllowedAce(acl.as_mut_ptr().cast(), ACL_REVISION, FILE_ALL_ACCESS, sid.as_mut_ptr().cast()) == 0
            || InitializeSecurityDescriptor(sd, SECURITY_DESCRIPTOR_REVISION) == 0
            || SetSecurityDescriptorDacl(sd, 1, acl.as_ptr().cast(), 0) == 0
            || SetSecurityDescriptorControl(sd, SE_DACL_PROTECTED, SE_DACL_PROTECTED) == 0
            // Said outright: an elevated process would otherwise make it the administrators'.
            || SetSecurityDescriptorOwner(sd, sid.as_mut_ptr().cast(), 0) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let mut attributes = SECURITY_ATTRIBUTES { nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: sd, bInheritHandle: 0 };
        ServerOptions::new().first_pipe_instance(first).create_with_security_attributes_raw(pipe, (&raw mut attributes).cast())
    }
}

/// Fails unless the pipe behind `handle` belongs to the user this
/// process runs as: anyone can make a pipe by the daemon's name before
/// the daemon does, and wait to be typed into.
fn owned_by_us(handle: windows_sys::Win32::Foundation::HANDLE) -> io::Result<()> {
    use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, GetLastError};
    use windows_sys::Win32::Security::{EqualSid, GetKernelObjectSecurity, GetSecurityDescriptorOwner, OWNER_SECURITY_INFORMATION, PSID};
    let mut us = user_sid()?;
    let mut descriptor = vec![0u64; 32];
    // SAFETY: the buffer is as long as the call is told, and holds the
    // owner the later calls read for as long as they read it.
    unsafe {
        let mut needed = 0u32;
        while GetKernelObjectSecurity(handle, OWNER_SECURITY_INFORMATION, descriptor.as_mut_ptr().cast(), (descriptor.len() * 8) as u32, &mut needed) == 0 {
            if GetLastError() != ERROR_INSUFFICIENT_BUFFER || needed as usize <= descriptor.len() * 8 {
                return Err(io::Error::last_os_error());
            }
            descriptor = vec![0u64; (needed as usize).div_ceil(8)];
        }
        let (mut owner, mut defaulted): (PSID, i32) = (std::ptr::null_mut(), 0);
        if GetSecurityDescriptorOwner(descriptor.as_mut_ptr().cast(), &mut owner, &mut defaulted) == 0 {
            return Err(io::Error::last_os_error());
        }
        if owner.is_null() || EqualSid(owner, us.as_mut_ptr().cast()) == 0 {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "the session daemon's pipe belongs to another user; nothing was said to it"));
        }
    }
    Ok(())
}

/// Whether a daemon listens on `pipe`. Does not connect to it.
pub fn listening(pipe: &str) -> bool {
    use windows_sys::Win32::Foundation::{ERROR_SEM_TIMEOUT, GetLastError};
    use windows_sys::Win32::System::Pipes::WaitNamedPipeW;
    // SAFETY: the name is a nul-terminated buffer that outlives the call.
    // A pipe that is there but busy times out; one that is not is not found.
    unsafe { WaitNamedPipeW(wide(pipe).as_ptr(), 1) != 0 || GetLastError() == ERROR_SEM_TIMEOUT }
}

/// End the process serving `pipe`, if its program is called beacon,
/// and wait for it to be gone.
pub fn end_daemon(pipe: &str) -> io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Pipes::GetNamedPipeServerProcessId;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, QueryFullProcessImageNameW, TerminateProcess, WaitForSingleObject};
    // Every instance of the pipe may be taken for a moment.
    let mut tries = 0;
    let ours = loop {
        match std::fs::OpenOptions::new().read(true).write(true).open(pipe) {
            Ok(file) => break file,
            Err(e) if e.kind() == io::ErrorKind::NotFound || tries >= 40 => return Err(e),
            Err(_) => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
        }
    };
    // SAFETY: the handles are open across the calls that use them, the
    // buffers outlive theirs, and the process handle is closed once.
    unsafe {
        let mut pid = 0u32;
        if GetNamedPipeServerProcessId(ours.as_raw_handle() as _, &mut pid) == 0 {
            return Err(io::Error::last_os_error());
        }
        let process = OpenProcess(PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE, 0, pid);
        if process.is_null() {
            return Err(io::Error::last_os_error());
        }
        let mut name = [0u16; 1024];
        let mut len = name.len() as u32;
        let known = QueryFullProcessImageNameW(process, 0, name.as_mut_ptr(), &mut len) != 0;
        let program = String::from_utf16_lossy(&name[..len as usize]);
        let file = program.rsplit(['\\', '/']).next().unwrap_or_default().to_lowercase();
        let done = if !known || !file.starts_with("beacon") {
            Err(io::Error::other(format!("the pipe is served by {program}, which is not Beacon; it was left alone")))
        } else if TerminateProcess(process, 0) == 0 {
            Err(io::Error::last_os_error())
        } else if WaitForSingleObject(process, 5000) != WAIT_OBJECT_0 {
            Err(io::Error::new(io::ErrorKind::TimedOut, "the daemon did not end"))
        } else {
            Ok(())
        };
        CloseHandle(process);
        done
    }
}

/// Where the daemon takes connections.
pub struct Listener {
    pipe: String,
    server: NamedPipeServer,
}

impl Listener {
    /// Fails at once if another daemon already owns the pipe.
    pub fn bind(pipe: &str) -> io::Result<Self> {
        Ok(Listener { pipe: pipe.to_string(), server: create(pipe, true)? })
    }

    /// The next client to connect.
    pub async fn accept(&mut self) -> io::Result<ServerStream> {
        self.server.connect().await?;
        Ok(std::mem::replace(&mut self.server, create(&self.pipe, false)?))
    }
}

/// Connect to the daemon on `pipe`: `NotFound` if none is listening,
/// `PermissionDenied` if what listens there is another user's.
pub async fn connect(pipe: &str) -> io::Result<ClientStream> {
    use std::os::windows::io::AsRawHandle;
    let client = ClientOptions::new().open(pipe)?;
    owned_by_us(client.as_raw_handle() as _)?;
    Ok(client)
}

/// Quote one argument the way the Windows command-line rules expect.
fn quote(arg: &str) -> String {
    let mut out = String::from("\"");
    let mut backslashes = 0;
    for c in arg.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                out.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                backslashes = 0;
                out.push('"');
                continue;
            }
            _ => {
                out.extend(std::iter::repeat_n('\\', backslashes));
                backslashes = 0;
            }
        }
        if c != '\\' {
            out.push(c);
        }
    }
    out.extend(std::iter::repeat_n('\\', backslashes * 2));
    out.push('"');
    out
}

/// Start the daemon as a process of its own: no console, and none of
/// our handles, so it does not keep the terminal or pipes of whoever
/// started this program open after we are gone.
pub fn start_detached(launch: &Launch) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{CREATE_NEW_PROCESS_GROUP, CreateProcessW, DETACHED_PROCESS, PROCESS_INFORMATION, STARTUPINFOW};
    let program: Vec<u16> = launch.program.as_os_str().encode_wide().chain([0]).collect();
    let line = std::iter::once(quote(&launch.program.to_string_lossy())).chain(launch.args.iter().map(|a| quote(a))).collect::<Vec<_>>().join(" ");
    let mut line: Vec<u16> = line.encode_utf16().chain([0]).collect();
    // SAFETY: every pointer is to a buffer that lives across the call,
    // and the two handles we are given back are closed exactly once.
    unsafe {
        let startup = STARTUPINFOW { cb: std::mem::size_of::<STARTUPINFOW>() as u32, ..std::mem::zeroed() };
        let mut info: PROCESS_INFORMATION = std::mem::zeroed();
        if CreateProcessW(program.as_ptr(), line.as_mut_ptr(), std::ptr::null(), std::ptr::null(), 0, DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP, std::ptr::null(), std::ptr::null(), &startup, &mut info) == 0 {
            return Err(io::Error::last_os_error());
        }
        CloseHandle(info.hThread);
        CloseHandle(info.hProcess);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::quote;

    #[test]
    fn arguments_are_quoted_for_windows() {
        assert_eq!(quote("--daemon"), r#""--daemon""#);
        assert_eq!(quote(r"\\.\pipe\beacon mux"), r#""\\.\pipe\beacon mux""#);
        assert_eq!(quote(r"C:\dir\"), r#""C:\dir\\""#, "a trailing backslash must not escape the quote");
        assert_eq!(quote(r#"say "hi""#), r#""say \"hi\"""#);
    }
}
