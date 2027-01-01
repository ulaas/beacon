//! Sessions that outlive the window: a per-user daemon owns the shells,
//! and windows are clients that attach to them. Closing a window leaves
//! its shells running; the next window finds them, with their screens
//! and scrollback, where they were.
//!
//! The transport is a named pipe on Windows and a Unix socket elsewhere;
//! either way its name is called the pipe.

pub mod client;
pub mod daemon;
pub mod protocol;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
use unix as os;
#[cfg(windows)]
use windows as os;

pub use client::{Client, Event, Launch, PaneHandle};
pub use os::{default_pipe, listening};

/// The pipes of daemons of earlier versions of this program that still
/// run. Their shells cannot be shown by this version: the two do not
/// speak the same language.
pub fn older_daemons() -> Vec<String> {
    (1..protocol::VERSION).map(os::pipe_of).filter(|pipe| os::listening(pipe)).collect()
}

/// End the daemon listening on `pipe`, whatever version it speaks, by
/// ending its process; its shells end with it. Only a process whose
/// program is called beacon is ended.
pub fn end_daemon(pipe: &str) -> std::io::Result<()> {
    os::end_daemon(pipe)
}
pub use protocol::{ATTACH_AUTO, ATTACH_NEW, PaneId, PaneInfo, SessionInfo, Shown};
