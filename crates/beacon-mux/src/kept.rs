//! What outlasts the daemon itself: its sessions, written to a file, so
//! that after a restart of the computer a window finds their tabs and
//! splits again, with new shells where the old ones were.
//!
//! Nothing of what the shells showed or ran is written, only where each
//! was and what it was called.

use serde::{Deserialize, Serialize};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// A shell there was.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Shell {
    /// Its number, by which the session's layout calls it.
    pub id: u64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
    /// The directory it was in, or empty.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub cwd: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Session {
    pub name: String,
    /// As the last window gave it.
    #[serde(default)]
    pub layout: String,
    /// The tabs moved to it while no window showed it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub moved: Vec<String>,
    /// The larger, the later a window left it.
    #[serde(default)]
    pub left: u64,
    /// When that was, in seconds since 1970. 0: a window still showed it.
    #[serde(default)]
    pub since: u64,
    pub shells: Vec<Shell>,
}

#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Kept {
    pub sessions: Vec<Session>,
}

/// The first version of the protocol whose daemon kept such a file.
const FIRST: u32 = 11;

/// The file of a daemon.
pub(crate) struct File {
    path: PathBuf,
    /// What is in it, as far as is known.
    written: Vec<u8>,
    failed: bool,
}

fn name(version: u32) -> String {
    format!("sessions-{version}.json")
}

/// Whether a file of this name is such a daemon's.
pub(crate) fn is_file_of(file: &str) -> bool {
    file.strip_prefix("sessions-").and_then(|rest| rest.strip_suffix(".json")).is_some_and(|n| n.parse::<u32>().is_ok())
}

/// What the file at `path` holds, and when it was written. None where
/// there is none, or nothing that can be read.
fn read(path: &Path) -> Option<(Kept, SystemTime)> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) => {
            if e.kind() != io::ErrorKind::NotFound {
                eprintln!("beacon: session daemon: {} could not be read: {e}", path.display());
            }
            return None;
        }
    };
    let at = std::fs::metadata(path).and_then(|m| m.modified()).unwrap_or_else(|_| SystemTime::now());
    match serde_json::from_slice::<Kept>(&bytes) {
        Ok(mut kept) => {
            kept.sessions.retain(|s| !s.shells.is_empty());
            Some((kept, at))
        }
        Err(e) => {
            eprintln!("beacon: session daemon: {} is not understood, and no session is brought back: {e}", path.display());
            None
        }
    }
}

impl File {
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The file in `dir` of a daemon of protocol version `version`, and
    /// the sessions it is to begin with: its own, or where it has none
    /// those of the latest earlier version that runs no longer.
    pub fn open(dir: &Path, version: u32, running: impl Fn(u32) -> bool) -> (Self, Vec<Session>) {
        let path = dir.join(name(version));
        let mut found = read(&path).filter(|(kept, _)| !kept.sessions.is_empty());
        let mut taken = None;
        if found.is_none() {
            for earlier in (FIRST..version).rev() {
                let path = dir.join(name(earlier));
                if !path.exists() || running(earlier) {
                    continue;
                }
                found = read(&path).filter(|(kept, _)| !kept.sessions.is_empty());
                if found.is_some() {
                    taken = Some(path);
                    break;
                }
            }
        }
        let mut file = File { path, written: Vec::new(), failed: false };
        let Some((kept, at)) = found else { return (file, Vec::new()) };
        file.write(&kept);
        if let Some(earlier) = taken.filter(|_| !file.failed) {
            let _ = std::fs::remove_file(earlier);
        }
        let at = at.duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let sessions = kept.sessions.into_iter().map(|s| Session { since: if s.since == 0 { at } else { s.since }, ..s }).collect();
        (file, sessions)
    }

    /// Put `kept` in the file, where it is not there already: whole, or
    /// not at all.
    pub fn write(&mut self, kept: &Kept) {
        let Ok(bytes) = serde_json::to_vec_pretty(kept) else { return };
        if bytes == self.written {
            return;
        }
        match self.put(&bytes) {
            Ok(()) => (self.written, self.failed) = (bytes, false),
            // Tried again with the next change or the next second; said once.
            Err(e) if !self.failed => {
                eprintln!("beacon: session daemon: {} could not be written, and its sessions are not brought back after a restart: {e}", self.path.display());
                self.failed = true;
            }
            Err(_) => {}
        }
    }

    fn put(&self, bytes: &[u8]) -> io::Result<()> {
        if let Some(dir) = self.path.parent().filter(|dir| !dir.is_dir()) {
            std::fs::create_dir_all(dir)?;
            // This user's alone, whatever the process makes files as.
            #[cfg(unix)]
            std::fs::set_permissions(dir, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
        }
        let fresh = self.path.with_extension(format!("new-{}", std::process::id()));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600); // where the user works is nobody else's business
        }
        let done = options.open(&fresh).and_then(|mut file| file.write_all(bytes).and_then(|()| file.sync_all())).and_then(|()| std::fs::rename(&fresh, &self.path));
        if done.is_err() {
            let _ = std::fs::remove_file(&fresh);
        }
        done
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place(test: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("beacon-kept-{test}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn one(name: &str, since: u64) -> Session {
        Session { name: name.into(), layout: "{\"active\":0}".into(), since, shells: vec![Shell { id: 4, label: "fix-login".into(), cwd: r"C:\work".into() }], ..Default::default() }
    }

    #[test]
    fn what_is_written_is_read_again() {
        let dir = place("again");
        let (mut file, nothing) = File::open(&dir, 11, |_| false);
        assert!(nothing.is_empty());
        let empty = Session { name: "empty".into(), ..Default::default() };
        file.write(&Kept { sessions: vec![one("work", 7), one("shown", 0), empty] });
        let (_, back) = File::open(&dir, 11, |_| false);
        assert_eq!(back.len(), 2, "one without shells is none");
        assert_eq!(back[0], one("work", 7));
        assert!(back[1].since > 1_000_000, "one that was on show was left when the file was written");
        // What is no such file brings nothing back, and is written over.
        std::fs::write(dir.join("sessions-11.json"), b"{ half").unwrap();
        let (mut file, back) = File::open(&dir, 11, |_| false);
        assert!(back.is_empty());
        file.write(&Kept { sessions: vec![one("work", 7)] });
        assert_eq!(File::open(&dir, 11, |_| false).1.len(), 1);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "nothing is left lying about");
        assert_eq!((crate::forget_kept(&dir), crate::forget_kept(&dir)), (1, 0));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_later_version_takes_over_what_an_earlier_one_left() {
        let dir = place("later");
        File::open(&dir, 11, |_| false).0.write(&Kept { sessions: vec![one("old", 7)] });
        // Not while that one still runs: its shells are there.
        assert!(File::open(&dir, 13, |version| version == 11).1.is_empty());
        let (_, back) = File::open(&dir, 13, |_| false);
        assert_eq!(back.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["old"]);
        assert!(!dir.join("sessions-11.json").exists(), "taken once");
        assert_eq!(File::open(&dir, 13, |_| false).1.len(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
