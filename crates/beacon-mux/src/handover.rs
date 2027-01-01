//! One daemon giving its shells to the next, which may be of another
//! version, without any of them ending.
//!
//! The daemon that has the shells starts its successor and gives it, on
//! its standard input, all it knows: a [`State`] and the bytes that
//! rebuild each terminal. The terminals themselves go along as open
//! handles. On Unix the successor takes the place of the process, whose
//! children the shells are and stay. On Windows it is a process of its
//! own, and the daemon ends once it has said that it has everything.
//!
//! Versions talk to each other here: fields are added to the state, and
//! never change what they mean.

use crate::client::Launch;
use crate::kept;
use beacon_vt::status::{Activity, Progress};
use serde::{Deserialize, Serialize};
use std::io::{self, Read};

/// Raised only when what there was before can no longer be read.
pub const FORMAT: u32 = 1;
/// The first version of the protocol whose daemon can do this.
pub(crate) const FIRST: u32 = 11;
/// What a successor says when it has everything (Windows).
pub(crate) const HAVE_IT: &[u8] = b"have it\n";

#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct State {
    pub format: u32,
    /// Where the daemon listened, and the file it kept, if any.
    pub pipe: String,
    pub file: Option<String>,
    pub next_pane: u64,
    pub leaves: u64,
    pub scrollback: usize,
    pub sessions: Vec<Session>,
    pub panes: Vec<Pane>,
}

#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Session {
    pub name: String,
    pub layout: String,
    /// The tabs moved to it with no window on it: their panes, and the tab.
    pub pending: Vec<(Vec<u64>, String)>,
    pub left: u64,
    /// In seconds since 1970.
    pub since: u64,
    pub lost: Vec<kept::Shell>,
}

#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Pane {
    pub id: u64,
    pub session: String,
    pub label: String,
    pub cwd: String,
    pub cols: u16,
    pub rows: u16,
    /// The handles of its terminal: see `beacon_pty::Pty::handles`.
    pub handles: Vec<u64>,
    /// What its output said of its work so far: whether the shell marks
    /// its prompts, a command runs, and it wants the user.
    pub marks: bool,
    pub running: bool,
    pub attention: bool,
    /// The progress as a word and a number of hundredths.
    pub progress: Option<(String, u8)>,
    pub message: String,
    pub exit: Option<i32>,
    /// How many of the bytes after the state are this pane's.
    pub bytes: usize,
}

impl Pane {
    pub fn said(&mut self, activity: &Activity) {
        self.progress = activity.progress.map(|progress| match progress {
            Progress::Percent(n) => ("percent".into(), n),
            Progress::Unknown => ("unknown".into(), 0),
            Progress::Paused(n) => ("paused".into(), n),
            Progress::Failed(n) => ("failed".into(), n),
        });
        (self.message, self.exit) = (activity.message.clone(), activity.exit);
    }

    pub fn activity(&self) -> Activity {
        let progress = self.progress.as_ref().and_then(|(word, n)| match (word.as_str(), (*n).min(100)) {
            ("percent", n) => Some(Progress::Percent(n)),
            ("unknown", _) => Some(Progress::Unknown),
            ("paused", n) => Some(Progress::Paused(n)),
            ("failed", n) => Some(Progress::Failed(n)),
            _ => None,
        });
        Activity { progress, message: self.message.clone(), exit: self.exit }
    }
}

/// The state and the panes' bytes, in the order of its panes, as they
/// are given to a successor.
pub(crate) fn encode(state: &State, screens: &[Vec<u8>]) -> io::Result<Vec<u8>> {
    let head = serde_json::to_vec(state)?;
    let mut all = Vec::with_capacity(8 + head.len() + screens.iter().map(Vec::len).sum::<usize>());
    all.extend((head.len() as u64).to_le_bytes());
    all.extend(head);
    for screen in screens {
        all.extend(screen);
    }
    Ok(all)
}

pub(crate) fn decode(from: &mut dyn Read) -> io::Result<(State, Vec<Vec<u8>>)> {
    let wrong = |what: &str| io::Error::new(io::ErrorKind::InvalidData, format!("what the earlier session daemon gave is not understood: {what}"));
    let mut length = [0; 8];
    from.read_exact(&mut length)?;
    let mut head = Vec::new();
    from.take(u64::from_le_bytes(length)).read_to_end(&mut head)?;
    let state: State = serde_json::from_slice(&head).map_err(|e| wrong(&e.to_string()))?;
    if state.format == 0 || state.format > FORMAT {
        return Err(wrong(&format!("format {}", state.format)));
    }
    let mut screens = Vec::new();
    for pane in &state.panes {
        let mut screen = Vec::new();
        from.take(pane.bytes as u64).read_to_end(&mut screen)?;
        if screen.len() != pane.bytes {
            return Err(wrong("it ends too soon"));
        }
        screens.push(screen);
    }
    Ok((state, screens))
}

/// Whether the program of `launch` can be given the shells. To be asked
/// where there is no way back once it has been started.
#[cfg(unix)]
pub(crate) fn able(launch: &Launch) -> io::Result<()> {
    use std::process::{Command, Stdio};
    let status = Command::new(&launch.program).args(["--can-resume", &FORMAT.to_string()]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status()?;
    if status.success() { Ok(()) } else { Err(io::Error::other(format!("{} cannot take over the shells", launch.program.display()))) }
}

#[cfg(windows)]
pub(crate) fn able(_launch: &Launch) -> io::Result<()> {
    Ok(())
}

/// Start the successor with `state`. It takes the place of this process,
/// so this only returns when that failed.
#[cfg(unix)]
pub(crate) fn pass(launch: &Launch, state: &[u8]) -> io::Result<()> {
    use std::io::{Seek, Write};
    use std::os::unix::{fs::OpenOptionsExt, process::CommandExt};
    // In a file that has no name by the time anything is in it: a pipe
    // does not hold as much with nobody reading yet.
    let path = std::env::temp_dir().join(format!("beacon-handover-{}-{:x}", std::process::id(), state.as_ptr() as usize));
    let mut file = std::fs::OpenOptions::new().read(true).write(true).create_new(true).mode(0o600).open(&path)?;
    std::fs::remove_file(&path)?;
    file.write_all(state)?;
    file.rewind()?;
    Err(std::process::Command::new(&launch.program).args(&launch.args).stdin(file).exec())
}

/// Start the successor with `state`, and wait for it to say that it has
/// everything. On an error it has been ended.
#[cfg(windows)]
pub(crate) fn pass(launch: &Launch, state: &[u8]) -> io::Result<()> {
    use std::io::Write;
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    use windows_sys::Win32::System::Threading::{CREATE_NEW_PROCESS_GROUP, DETACHED_PROCESS};
    // (Given its streams, it is given the other handles that may be
    // inherited too, which are the terminals' alone.)
    let mut child = Command::new(&launch.program).args(&launch.args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP).spawn()?;
    let (stdin, stdout) = (child.stdin.take(), child.stdout.take());
    let state = state.to_vec();
    std::thread::spawn(move || stdin.map(|mut stdin| stdin.write_all(&state)));
    let (tell, told) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut said = vec![0; HAVE_IT.len()];
        let _ = tell.send(stdout.is_some_and(|mut stdout| stdout.read_exact(&mut said).is_ok() && said == HAVE_IT));
    });
    if told.recv_timeout(std::time::Duration::from_secs(20)) == Ok(true) {
        return Ok(());
    }
    let _ = child.kill();
    let _ = child.wait();
    Err(io::Error::other(format!("{} did not take over the shells", launch.program.display())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_given_is_what_is_had() {
        let mut pane = Pane { id: 3, session: "work".into(), cols: 80, rows: 24, handles: vec![1, u64::MAX], marks: true, bytes: 4, ..Default::default() };
        pane.said(&Activity { progress: Some(Progress::Paused(40)), message: "Which?".into(), exit: Some(-1) });
        let session = Session { name: "work".into(), pending: vec![(vec![3], "{}".into())], lost: vec![kept::Shell { id: 1, ..Default::default() }], ..Default::default() };
        let state = State { format: FORMAT, next_pane: 5, sessions: vec![session], panes: vec![pane, Pane { id: 4, ..Default::default() }], ..Default::default() };
        let screens = vec![b"\x1b[1mab"[..4].to_vec(), Vec::new()];
        let bytes = encode(&state, &screens).unwrap();
        let (back, shown) = decode(&mut bytes.as_slice()).unwrap();
        assert_eq!((&back, &shown), (&state, &screens));
        assert_eq!(back.panes[0].activity(), Activity { progress: Some(Progress::Paused(40)), message: "Which?".into(), exit: Some(-1) });
        // Cut short, or from a time to come.
        assert!(decode(&mut &bytes[..bytes.len() - 1]).is_err());
        assert!(decode(&mut &bytes[..5]).is_err());
        let later = encode(&State { format: FORMAT + 1, ..Default::default() }, &[]).unwrap();
        assert!(decode(&mut later.as_slice()).is_err());
        // What an earlier version does not say is as if it said nothing.
        let least = br#"{"format":1,"panes":[{"id":7}],"a field to come":1}"#;
        let mut bytes = (least.len() as u64).to_le_bytes().to_vec();
        bytes.extend(least);
        assert_eq!(decode(&mut bytes.as_slice()).unwrap().0.panes[0].id, 7);
    }
}
