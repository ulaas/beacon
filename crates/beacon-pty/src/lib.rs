//! Pseudo-terminal abstraction.
//!
//! A [`Pty`] is a child process attached to a pseudo-terminal, with a
//! blocking reader (child output) and writer (child input). The session
//! layer runs one reader thread per pane.

use std::io;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as imp;

#[cfg(unix)]
mod unix;
#[cfg(unix)]
use unix as imp;

/// What to run and how big the terminal is.
#[derive(Debug, Clone, Default)]
pub struct SpawnOptions {
    /// Full command line, e.g. `pwsh.exe -NoLogo` or `bash -l`.
    pub command_line: String,
    /// Working directory; `None` inherits ours.
    pub cwd: Option<std::path::PathBuf>,
    /// Extra environment variables (added to our environment).
    pub env: Vec<(String, String)>,
    pub cols: u16,
    pub rows: u16,
}

/// A child process attached to a pseudo-terminal.
pub struct Pty {
    inner: imp::Pty,
}

impl Pty {
    pub fn spawn(opts: &SpawnOptions) -> io::Result<Self> {
        Ok(Pty { inner: imp::Pty::spawn(opts)? })
    }

    /// Take the output stream (child → us). Can be taken once.
    pub fn take_reader(&mut self) -> Option<Box<dyn io::Read + Send>> {
        self.inner.take_reader()
    }

    /// Take the input stream (us → child). Can be taken once.
    pub fn take_writer(&mut self) -> Option<Box<dyn io::Write + Send>> {
        self.inner.take_writer()
    }

    pub fn resize(&self, cols: u16, rows: u16) -> io::Result<()> {
        self.inner.resize(cols, rows)
    }

    /// Block until the child exits; returns its exit code.
    pub fn wait(&self) -> io::Result<u32> {
        self.inner.wait()
    }

    /// Exit code if the child has already exited.
    pub fn try_wait(&self) -> io::Result<Option<u32>> {
        self.inner.try_wait()
    }

    pub fn kill(&self) -> io::Result<()> {
        self.inner.kill()
    }

    /// Where the reader does not see the child exit (Windows: the
    /// pseudo-console keeps the stream open), something that does: run
    /// it on a thread, and it returns once the child has exited, however
    /// long that takes and whether or not this `Pty` is still there.
    /// None where the reader's end of stream says as much (Unix), or
    /// when the system gives nothing to watch with.
    pub fn exit_watch(&self) -> Option<Box<dyn FnOnce() + Send>> {
        self.inner.exit_watch()
    }

    /// The open handles this terminal is made of, for a process that is
    /// to have it after this one: what it makes of them with
    /// [`Pty::from_handles`] is the same terminal, with the same program
    /// in it. Only while its reader and its writer are there. An error
    /// where the system's are not as they are known to be.
    pub fn handles(&self) -> io::Result<Vec<u64>> {
        self.inner.handles()
    }

    /// The terminal another process had, from its [`Pty::handles`].
    ///
    /// # Safety
    /// They have to be open in this process, inherited from that one, and
    /// nothing else here may use them. On Unix this has to be that very
    /// process, running another program.
    pub unsafe fn from_handles(handles: &[u64]) -> io::Result<Self> {
        Ok(Pty { inner: unsafe { imp::Pty::from_handles(handles)? } })
    }

    /// Whether a program this process starts is given the handles.
    pub fn inherit(&self, yes: bool) -> io::Result<()> {
        self.inner.inherit(yes)
    }

    /// Have a read of the output that waits on `thread` return, with an
    /// error or with nothing. One that begins right after is not ended.
    pub fn interrupt<T>(&mut self, thread: &std::thread::JoinHandle<T>) {
        self.inner.interrupt(thread)
    }

    /// The output stream to go on with after [`Pty::interrupt`], from the
    /// one there was.
    pub fn read_on(&mut self, reader: Box<dyn io::Read + Send>) -> io::Result<Box<dyn io::Read + Send>> {
        self.inner.read_on(reader)
    }

    /// Close the pseudo-terminal. The reader then sees end of stream once
    /// remaining output is drained. Called automatically on drop.
    pub fn close(&mut self) {
        self.inner.close()
    }
}
