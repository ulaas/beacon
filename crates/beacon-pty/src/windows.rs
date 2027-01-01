//! ConPTY backend.
//!
//! Uses the inbox `CreatePseudoConsole` for now. Shipping builds will load
//! the bundled `conpty.dll` + `OpenConsole.exe` pair instead (same API).

use crate::SpawnOptions;
use std::{
    ffi::{OsStr, OsString, c_void},
    fs::File,
    io, mem,
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        io::{AsRawHandle, FromRawHandle},
    },
    ptr,
    sync::OnceLock,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, GetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, SetHandleInformation, WAIT_OBJECT_0, WAIT_TIMEOUT},
    Storage::FileSystem::{FILE_TYPE_PIPE, GetFileType},
    Security::{TOKEN_DUPLICATE, TOKEN_IMPERSONATE, TOKEN_QUERY},
    System::{
        Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock},
        Console::{COORD, ClosePseudoConsole, CreatePseudoConsole, HPCON, ResizePseudoConsole},
        IO::CancelSynchronousIo,
        Memory::{GetProcessHeap, HeapAlloc, HeapSize},
        Pipes::CreatePipe,
        Threading::{
            CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DeleteProcThreadAttributeList,
            EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess, GetExitCodeProcess, INFINITE,
            InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
            OpenProcessToken, PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, PROCESS_INFORMATION, QueryFullProcessImageNameW, STARTF_USESTDHANDLES,
            STARTUPINFOEXW,
            TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject,
        },
    },
};

fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(Some(0)).collect()
}

fn last_err() -> io::Error {
    io::Error::last_os_error()
}

struct Handle(HANDLE);
unsafe impl Send for Handle {}
unsafe impl Sync for Handle {}
impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            unsafe { CloseHandle(self.0) };
        }
    }
}

struct Hpc(HPCON);
unsafe impl Send for Hpc {}
unsafe impl Sync for Hpc {}

pub struct Pty {
    hpc: Option<Hpc>,
    process: Handle,
    reader: Option<File>,
    writer: Option<File>,
    born: Instant,
    /// The handles of the reader and the writer, whoever has those.
    ends: (HANDLE, HANDLE),
}
// SAFETY: a handle is a number, good on any thread.
unsafe impl Send for Pty {}
unsafe impl Sync for Pty {}

/// What an `HPCON` points to, on the heap of the process. Windows does
/// not document it, but it has been this in the published source (winconpty)
/// for as long as there are pseudo-consoles; that the handles are
/// of the kinds they should be is looked at before they are used.
#[repr(C)]
struct Console {
    /// The pipe its host is told of a new size on, and by whose end it
    /// learns that the console is closed.
    signal: HANDLE,
    /// Keeps the console there for programs to attach to.
    reference: HANDLE,
    /// Its host: conhost.exe, or OpenConsole.exe.
    host: HANDLE,
}

/// How long a program may take to attach to its console.
const ATTACHING: Duration = Duration::from_secs(3);

fn pipe() -> io::Result<(Handle, Handle)> {
    let (mut r, mut w): (HANDLE, HANDLE) = (ptr::null_mut(), ptr::null_mut());
    if unsafe { CreatePipe(&mut r, &mut w, ptr::null(), 0) } == 0 {
        return Err(last_err());
    }
    Ok((Handle(r), Handle(w)))
}

/// The variables Windows gives a program started now, read from the
/// registry: the system's and the user's, with `PATH` put together from
/// both. None if Windows does not say.
fn system_env() -> Option<Vec<(OsString, OsString)>> {
    let mut token: HANDLE = ptr::null_mut();
    // SAFETY: the token is opened for this process, used for the one
    // call and closed; the block is read up to its double zero, which
    // Windows ends it with, and then given back.
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY | TOKEN_DUPLICATE | TOKEN_IMPERSONATE, &mut token) == 0 {
            return None;
        }
        let token = Handle(token);
        let mut block: *mut c_void = ptr::null_mut();
        if CreateEnvironmentBlock(&mut block, token.0, 0) == 0 || block.is_null() {
            return None;
        }
        let mut vars = Vec::new();
        let mut at = block as *const u16;
        while *at != 0 {
            let mut len = 0;
            while *at.add(len) != 0 {
                len += 1;
            }
            let entry = std::slice::from_raw_parts(at, len);
            // A name may begin with `=`, so the one that ends it comes later.
            if let Some(eq) = entry.iter().skip(1).position(|&c| c == b'=' as u16).map(|i| i + 1) {
                vars.push((OsString::from_wide(&entry[..eq]), OsString::from_wide(&entry[eq + 1..])));
            }
            at = at.add(len + 1);
        }
        DestroyEnvironmentBlock(block);
        Some(vars)
    }
}

/// Whether two names are of one variable: Windows tells them apart by
/// letters, not by their case.
fn same_name(a: &OsStr, b: &OsStr) -> bool {
    a.eq_ignore_ascii_case(b) || a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
}

/// What a new shell starts with. `system` is what the registry holds
/// now and `began` the names it held when the first shell was started;
/// `own` is this process's environment, which is as old as the process.
///
/// The registry's values are taken, so that a variable set or changed
/// since Beacon started reaches the next shell. Of Beacon's own only
/// the variables the registry does not have are kept, which are the
/// ones it was started with by hand or by a script; one that was in the
/// registry and is gone from it was removed by the user, and is left
/// out. `extra` wins over both.
fn merge_env(own: Vec<(OsString, OsString)>, system: Option<Vec<(OsString, OsString)>>, began: &[OsString], extra: &[(String, String)]) -> Vec<(OsString, OsString)> {
    let mut vars = match system {
        Some(mut system) => {
            let kept: Vec<_> = own.into_iter().filter(|(k, _)| !system.iter().any(|(s, _)| same_name(s, k)) && !began.iter().any(|b| same_name(b, k))).collect();
            system.extend(kept);
            system
        }
        None => own,
    };
    vars.retain(|(k, _)| !extra.iter().any(|(e, _)| same_name(OsStr::new(e), k)));
    vars.extend(extra.iter().map(|(k, v)| (k.into(), v.into())));
    vars
}

/// Build a UTF-16 environment block for a new shell: see `merge_env`.
fn env_block(extra: &[(String, String)]) -> Vec<u16> {
    static BEGAN: OnceLock<Vec<OsString>> = OnceLock::new();
    let system = system_env();
    let began = BEGAN.get_or_init(|| system.iter().flatten().map(|(k, _)| k.clone()).collect());
    let mut vars = merge_env(std::env::vars_os().collect(), system, began, extra);
    // Windows wants the block in the order of the names.
    vars.sort_by_key(|(k, _)| k.to_string_lossy().to_uppercase());
    let mut block = Vec::new();
    for (k, v) in vars {
        block.extend(k.encode_wide());
        block.push(b'=' as u16);
        block.extend(v.encode_wide());
        block.push(0);
    }
    block.push(0);
    block
}

impl Pty {
    pub fn spawn(opts: &SpawnOptions) -> io::Result<Self> {
        // in_*: we write, the console reads. out_*: the console writes, we read.
        let (in_read, in_write) = pipe()?;
        let (out_read, out_write) = pipe()?;

        let size = COORD { X: opts.cols as i16, Y: opts.rows as i16 };
        let mut hpc: HPCON = 0;
        let hr = unsafe { CreatePseudoConsole(size, in_read.0, out_write.0, 0, &mut hpc) };
        if hr != 0 {
            return Err(io::Error::from_raw_os_error(hr));
        }
        let hpc = Hpc(hpc);
        // The console holds its own duplicates of these ends now.
        drop(in_read);
        drop(out_write);

        // Attribute list carrying the pseudo-console handle.
        let mut attr_size = 0usize;
        unsafe { InitializeProcThreadAttributeList(ptr::null_mut(), 1, 0, &mut attr_size) };
        let mut attr_buf = vec![0u8; attr_size];
        let attr_list = attr_buf.as_mut_ptr() as LPPROC_THREAD_ATTRIBUTE_LIST;
        if unsafe { InitializeProcThreadAttributeList(attr_list, 1, 0, &mut attr_size) } == 0 {
            let e = last_err();
            unsafe { ClosePseudoConsole(hpc.0) };
            return Err(e);
        }
        let ok = unsafe {
            UpdateProcThreadAttribute(
                attr_list,
                0,
                PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
                hpc.0 as *const c_void,
                mem::size_of::<HPCON>(),
                ptr::null_mut(),
                ptr::null(),
            )
        };
        if ok == 0 {
            let e = last_err();
            unsafe {
                DeleteProcThreadAttributeList(attr_list);
                ClosePseudoConsole(hpc.0);
            }
            return Err(e);
        }

        let mut si: STARTUPINFOEXW = unsafe { mem::zeroed() };
        si.StartupInfo.cb = mem::size_of::<STARTUPINFOEXW>() as u32;
        si.lpAttributeList = attr_list;
        // If our own standard handles are redirected (service, test runner,
        // GUI launched from a pipe), the child would inherit them and bypass
        // the pseudo-console. Null handles force it onto the console.
        si.StartupInfo.dwFlags |= STARTF_USESTDHANDLES;

        let mut cmd = wide(OsStr::new(&opts.command_line));
        let cwd = opts.cwd.as_ref().map(|p| wide(p.as_os_str()));
        let env = env_block(&opts.env);
        let mut pi: PROCESS_INFORMATION = unsafe { mem::zeroed() };
        let ok = unsafe {
            CreateProcessW(
                ptr::null(),
                cmd.as_mut_ptr(),
                ptr::null(),
                ptr::null(),
                0,
                EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
                env.as_ptr() as *const c_void,
                cwd.as_ref().map_or(ptr::null(), |c| c.as_ptr()),
                &si.StartupInfo,
                &mut pi,
            )
        };
        let spawn_err = if ok == 0 { Some(last_err()) } else { None };
        unsafe { DeleteProcThreadAttributeList(attr_list) };
        if let Some(e) = spawn_err {
            unsafe { ClosePseudoConsole(hpc.0) };
            return Err(e);
        }
        unsafe { CloseHandle(pi.hThread) };

        let ends = (out_read.0, in_write.0);
        let reader = unsafe { File::from_raw_handle(out_read.0 as _) };
        let writer = unsafe { File::from_raw_handle(in_write.0 as _) };
        mem::forget(out_read);
        mem::forget(in_write);

        Ok(Pty { hpc: Some(hpc), process: Handle(pi.hProcess), reader: Some(reader), writer: Some(writer), born: Instant::now(), ends })
    }

    pub fn take_reader(&mut self) -> Option<Box<dyn io::Read + Send>> {
        self.reader.take().map(|f| Box::new(f) as _)
    }

    pub fn take_writer(&mut self) -> Option<Box<dyn io::Write + Send>> {
        self.writer.take().map(|f| Box::new(f) as _)
    }

    pub fn resize(&self, cols: u16, rows: u16) -> io::Result<()> {
        let Some(hpc) = &self.hpc else {
            return Err(io::Error::new(io::ErrorKind::NotConnected, "pty closed"));
        };
        let hr = unsafe { ResizePseudoConsole(hpc.0, COORD { X: cols as i16, Y: rows as i16 }) };
        if hr != 0 { Err(io::Error::from_raw_os_error(hr)) } else { Ok(()) }
    }

    fn exit_code(&self) -> io::Result<u32> {
        let mut code = 0u32;
        if unsafe { GetExitCodeProcess(self.process.0, &mut code) } == 0 {
            return Err(last_err());
        }
        Ok(code)
    }

    pub fn wait(&self) -> io::Result<u32> {
        if unsafe { WaitForSingleObject(self.process.0, INFINITE) } != WAIT_OBJECT_0 {
            return Err(last_err());
        }
        self.exit_code()
    }

    pub fn try_wait(&self) -> io::Result<Option<u32>> {
        match unsafe { WaitForSingleObject(self.process.0, 0) } {
            WAIT_OBJECT_0 => self.exit_code().map(Some),
            WAIT_TIMEOUT => Ok(None),
            _ => Err(last_err()),
        }
    }

    pub fn kill(&self) -> io::Result<()> {
        if unsafe { TerminateProcess(self.process.0, 1) } == 0 { Err(last_err()) } else { Ok(()) }
    }

    /// Something to run on a thread of its own, which returns when the
    /// child has exited: see [`crate::Pty::exit_watch`]. It has a handle
    /// to the process of its own, so it may outlive this.
    pub fn exit_watch(&self) -> Option<Box<dyn FnOnce() + Send>> {
        let mut copy: HANDLE = ptr::null_mut();
        // SAFETY: the process handle is open, and the copy is owned from here on.
        if unsafe { DuplicateHandle(GetCurrentProcess(), self.process.0, GetCurrentProcess(), &mut copy, 0, 0, DUPLICATE_SAME_ACCESS) } == 0 {
            return None;
        }
        let copy = Handle(copy);
        Some(Box::new(move || {
            let copy = copy; // the whole of it, which closes the handle after
            unsafe { WaitForSingleObject(copy.0, INFINITE) };
        }))
    }

    pub fn handles(&self) -> io::Result<Vec<u64>> {
        let unknown = || io::Error::new(io::ErrorKind::Unsupported, "this Windows keeps its pseudo-consoles in a way that is not known here");
        let console = self.hpc.as_ref().ok_or_else(|| io::Error::new(io::ErrorKind::NotConnected, "pty closed"))?.0 as *const Console;
        if console.is_null() || !console.is_aligned() {
            return Err(unknown());
        }
        // SAFETY: an open console's is memory of the heap, which is asked
        // for its size before it is read.
        let Console { signal, reference, host } = unsafe {
            if HeapSize(GetProcessHeap(), 0, console.cast()) < mem::size_of::<Console>() || HeapSize(GetProcessHeap(), 0, console.cast()) == usize::MAX {
                return Err(unknown());
            }
            console.read()
        };
        // SAFETY: each call fails for a handle of another kind.
        let right = unsafe {
            let mut name = [0u16; 1024];
            let mut len = name.len() as u32;
            let mut flags = 0;
            QueryFullProcessImageNameW(host, 0, name.as_mut_ptr(), &mut len) != 0
                && ["conhost.exe", "openconsole.exe"].iter().any(|program| String::from_utf16_lossy(&name[..len as usize]).to_lowercase().ends_with(program))
                && GetFileType(signal) == FILE_TYPE_PIPE
                && GetHandleInformation(reference, &mut flags) != 0
        };
        if !right {
            return Err(unknown());
        }
        Ok([signal, reference, host, self.process.0, self.ends.0, self.ends.1].map(|handle| handle as usize as u64).to_vec())
    }

    /// # Safety
    /// See [`crate::Pty::from_handles`].
    pub unsafe fn from_handles(handles: &[u64]) -> io::Result<Self> {
        let &[signal, reference, host, process, read, write] = handles else {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "not the handles of a pty"));
        };
        let of = |handle: u64| handle as usize as HANDLE;
        // SAFETY: the calls look whether the handles are open; that they are
        // ours alone is the caller's word. The console is put where
        // ClosePseudoConsole expects it, which also frees it.
        unsafe {
            for handle in handles {
                let mut flags = 0;
                if GetHandleInformation(of(*handle), &mut flags) == 0 {
                    return Err(last_err());
                }
            }
            let console = HeapAlloc(GetProcessHeap(), 0, mem::size_of::<Console>()).cast::<Console>();
            if console.is_null() {
                return Err(io::Error::from(io::ErrorKind::OutOfMemory));
            }
            console.write(Console { signal: of(signal), reference: of(reference), host: of(host) });
            // (Started long ago, for all that is known.)
            let born = Instant::now().checked_sub(ATTACHING).unwrap_or_else(Instant::now);
            let pty = Pty { hpc: Some(Hpc(console as HPCON)), process: Handle(of(process)), reader: Some(File::from_raw_handle(of(read) as _)), writer: Some(File::from_raw_handle(of(write) as _)), born, ends: (of(read), of(write)) };
            pty.inherit(false)?;
            Ok(pty)
        }
    }

    pub fn inherit(&self, yes: bool) -> io::Result<()> {
        for handle in self.handles()? {
            // SAFETY: the handles are open.
            if unsafe { SetHandleInformation(handle as usize as HANDLE, HANDLE_FLAG_INHERIT, if yes { HANDLE_FLAG_INHERIT } else { 0 }) } == 0 {
                return Err(last_err());
            }
        }
        Ok(())
    }

    pub fn interrupt<T>(&mut self, thread: &std::thread::JoinHandle<T>) {
        // SAFETY: the thread's handle is open for as long as it is borrowed.
        unsafe { CancelSynchronousIo(thread.as_raw_handle() as HANDLE) };
    }

    pub fn read_on(&mut self, reader: Box<dyn io::Read + Send>) -> io::Result<Box<dyn io::Read + Send>> {
        Ok(reader)
    }

    pub fn close(&mut self) {
        if let Some(hpc) = self.hpc.take() {
            // Older Windows blocks here until the output pipe is drained, so
            // the reader must keep reading on its own thread.
            unsafe { ClosePseudoConsole(hpc.0) };
        }
    }
}

impl Drop for Pty {
    fn drop(&mut self) {
        self.close();
        // A program is told when its console goes, and ends; but not one
        // that has only just been started and has yet to attach to it.
        // That one would run on with nobody to see it.
        if self.born.elapsed() < ATTACHING && matches!(self.try_wait(), Ok(None)) {
            let _ = self.kill();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars(pairs: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
        pairs.iter().map(|(k, v)| (k.into(), v.into())).collect()
    }

    #[test]
    fn a_new_shell_gets_the_variables_as_the_registry_has_them_now() {
        let own = vars(&[("Path", "C:\\old"), ("GONE", "1"), ("BY_HAND", "kept"), ("TERM", "dumb")]);
        let system = vars(&[("PATH", "C:\\old;C:\\new"), ("ADDED", "yes")]);
        let began: Vec<OsString> = vec!["Path".into(), "GONE".into()];
        let extra = [("TERM".to_string(), "xterm-256color".to_string())];
        let mut got = merge_env(own.clone(), Some(system), &began, &extra);
        got.sort();
        // Changed and added since the start: as they are now. Removed
        // since: gone. Given to Beacon alone: still there.
        assert_eq!(got, vars(&[("ADDED", "yes"), ("BY_HAND", "kept"), ("PATH", "C:\\old;C:\\new"), ("TERM", "xterm-256color")]));

        // When Windows does not say, the shell gets what Beacon has.
        let mut got = merge_env(own, None, &began, &extra);
        got.sort();
        assert_eq!(got, vars(&[("BY_HAND", "kept"), ("GONE", "1"), ("Path", "C:\\old"), ("TERM", "xterm-256color")]));
    }

    #[test]
    fn a_shell_closed_as_soon_as_it_is_started_does_not_run_on() {
        for pause in [0, 5, 20, 60] {
            let pty = Pty::spawn(&SpawnOptions { command_line: "cmd.exe /d /q /k prompt $G".into(), cols: 80, rows: 24, ..Default::default() }).unwrap();
            let ended = pty.exit_watch().unwrap();
            std::thread::sleep(Duration::from_millis(pause));
            drop(pty);
            let (tell, told) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                ended();
                let _ = tell.send(());
            });
            assert!(told.recv_timeout(Duration::from_secs(5)).is_ok(), "still there when closed after {pause} ms");
        }
    }

    #[test]
    fn the_registry_is_read() {
        let system = system_env().expect("the environment of a new program");
        assert!(system.iter().any(|(k, v)| same_name(k, OsStr::new("PATH")) && !v.is_empty()));
        assert!(system.iter().any(|(k, _)| same_name(k, OsStr::new("SystemRoot"))));
    }
}
