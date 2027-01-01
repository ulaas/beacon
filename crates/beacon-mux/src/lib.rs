//! Sessions that outlive the window: a per-user daemon owns the shells,
//! and windows are clients that attach to them. Closing a window leaves
//! its shells running; the next window finds them, with their screens
//! and scrollback, where they were.
//!
//! The transport is a named pipe on Windows and a Unix socket elsewhere;
//! either way its name is called the pipe. That of another machine is
//! reached over SSH, and called `ssh:<host>`.

pub mod client;
pub mod daemon;
mod handover;
mod kept;
pub mod protocol;
mod ssh;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
use unix as os;
#[cfg(windows)]
use windows as os;

pub use client::{Client, Event, Launch, PaneHandle, hand_over};
pub use handover::FORMAT as HANDOVER_FORMAT;
pub use os::default_pipe;
pub use ssh::{bridge, listening, machine_of, pipe_on};

/// The pipes of daemons of earlier versions of this program that still
/// run. Their shells cannot be shown by this version: the two do not
/// speak the same language.
pub fn older_daemons() -> Vec<String> {
    (1..protocol::VERSION).map(os::pipe_of).filter(|pipe| os::listening(pipe)).collect()
}

/// Those of them that can give their shells to this version's daemon, the
/// latest first: see [`hand_over`].
pub fn willing_daemons() -> Vec<String> {
    (handover::FIRST..protocol::VERSION).rev().map(os::pipe_of).filter(|pipe| os::listening(pipe)).collect()
}

/// End the daemon listening on `pipe`, whatever version it speaks, by
/// ending its process; its shells end with it. Only a process whose
/// program is called beacon is ended.
pub fn end_daemon(pipe: &str) -> std::io::Result<()> {
    os::end_daemon(pipe)
}

/// Forget the sessions that were written down in `dir` to come back
/// (see [`daemon::serve`]). Says how many files of them there were.
pub fn forget_kept(dir: &std::path::Path) -> usize {
    let Ok(files) = std::fs::read_dir(dir) else { return 0 };
    files.flatten().filter(|file| kept::is_file_of(&file.file_name().to_string_lossy()) && std::fs::remove_file(file.path()).is_ok()).count()
}

pub use protocol::{ATTACH_AUTO, ATTACH_NEW, PaneId, PaneInfo, SessionInfo, Shown};
