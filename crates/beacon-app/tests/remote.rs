//! The sessions of another machine: two Beacons, with a script in the
//! place of `ssh` that runs its command on this one.

use beacon_mux::{ATTACH_NEW, Client};
use std::io::ErrorKind;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

const BEACON: &str = env!("CARGO_BIN_EXE_beacon");

#[cfg(windows)]
mod os {
    pub const SHELL: &str = "cmd.exe /d /q /k prompt $G";
    pub const SAY: &[u8] = b"set /a 6*7+1000\r";
    pub fn pipe() -> String {
        format!(r"\\.\pipe\beacon-remote-{}", std::process::id())
    }
    /// What the far side says before a command runs, then the command: for
    /// `box` at once, for `home` only where the installer puts it, for
    /// `bare` never. `shut` is a machine ssh does not get to.
    pub fn ssh(beacon: &str, pipe: &str, shell_config: &str) -> (&'static str, String) {
        let text = format!(
            "@echo off\r\nset all=%*\r\nset \"all=%all:\"=%\"\r\necho Welcome.\r\nif not \"%all:shut=%\"==\"%all%\" (echo ssh: shut: no route 1>&2& exit 255)\r\nif not \"%all:bare=%\"==\"%all%\" exit 1\r\nif not \"%all:home=%\"==\"%all%\" if \"%all:.local=%\"==\"%all%\" exit 1\r\n\"{beacon}\" --bridge --pipe \"{pipe}\" --config \"{shell_config}\"\r\n"
        );
        ("ssh.cmd", text)
    }
}
#[cfg(unix)]
mod os {
    pub const SHELL: &str = "env PS1=$ sh";
    pub const SAY: &[u8] = b"echo $((6*7+1000))\r";
    pub fn pipe() -> String {
        std::env::temp_dir().join(format!("beacon-remote-{}.sock", std::process::id())).display().to_string()
    }
    pub fn ssh(beacon: &str, pipe: &str, shell_config: &str) -> (&'static str, String) {
        let text = format!(
            "#!/bin/sh\necho Welcome.\ncase \"$*\" in\n*shut*) echo 'ssh: shut: no route' >&2; exit 255;;\n*bare*) exit 127;;\n*home*.local*) ;;\n*home*) exit 127;;\nesac\nexec '{beacon}' --bridge --pipe '{pipe}' --config '{shell_config}'\n"
        );
        ("ssh", text)
    }
}

fn waiting<T>(what: &str, mut look: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(found) = look() {
            return found;
        }
        assert!(Instant::now() < deadline, "waited for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn connect(machine: &str, attach: &str) -> std::io::Result<Client> {
    Client::connect_as(&beacon_mux::pipe_on(machine).unwrap(), None, attach, Arc::new(|| {}))
}

/// Ends what is left on the far side, however the test ends.
struct Tidy(String, std::path::PathBuf);
impl Drop for Tidy {
    fn drop(&mut self) {
        if beacon_mux::listening(&self.0) {
            let _ = Command::new(BEACON).args(["--end-sessions", "--pipe", &self.0]).stdout(Stdio::null()).status();
        }
        let _ = std::fs::remove_dir_all(&self.1);
    }
}

// One test, for what it sets is the whole process's.
#[test]
fn sessions_of_another_machine() {
    let pipe = os::pipe();
    let dir = std::env::temp_dir().join(format!("beacon-remote-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let _tidy = Tidy(pipe.clone(), dir.clone());
    let config = dir.join("config.toml");
    std::fs::write(&config, format!("shell = '{}'\n[terminal]\nshell-integration = false\n", os::SHELL)).unwrap();
    let (name, text) = os::ssh(BEACON, &pipe, &config.display().to_string());
    let ssh = dir.join(name);
    std::fs::write(&ssh, text).unwrap();
    #[cfg(unix)]
    std::fs::set_permissions(&ssh, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
    // SAFETY: the only test of this process, and no thread of it yet.
    unsafe { std::env::set_var("BEACON_SSH", &ssh) };

    // No daemon runs there: it is started, and its shell is that machine's.
    let mut window = connect("box", ATTACH_NEW).unwrap();
    assert_eq!(window.shell.as_deref(), Some(os::SHELL));
    let session = window.session.clone();
    let pane = window.spawn_wait(os::SHELL, 80, 24).unwrap();
    window.attach(pane);
    window.input(pane, os::SAY);
    waiting("what the shell says", || window.read_tail(pane, 2000).unwrap().contains("1042").then_some(()));
    assert!(window.sessions().unwrap().iter().all(|s| s.pids.is_empty()), "a process of this machine is none there");
    // Another window does not get it while this one is there.
    assert_eq!(connect("box", &session).err().map(|e| e.kind()), Some(ErrorKind::AlreadyExists));

    // `ctl` speaks to it as well.
    let listed = Command::new(BEACON).args(["ctl", "--host", "box", "list"]).output().unwrap();
    assert!(listed.status.success() && String::from_utf8_lossy(&listed.stdout).lines().count() == 1, "{listed:?}");
    assert_eq!(Command::new(BEACON).args(["ctl", "--host", "-x", "list"]).output().unwrap().status.code(), Some(2));

    // The window goes and the shell stays; the next finds it, where the
    // installer put Beacon and the path does not lead.
    drop(window);
    let mut again = waiting("the session", || connect("home", &session).ok());
    assert_eq!(again.panes.iter().map(|p| p.id).collect::<Vec<_>>(), [pane]);
    assert!(again.read_tail(pane, 2000).unwrap().contains("1042"));

    // What cannot be had is said as it is.
    let bare = connect("bare", "").err().unwrap();
    assert!(bare.kind() == ErrorKind::Unsupported && bare.to_string().contains("bare"), "{bare}");
    let shut = connect("shut", "").err().unwrap();
    assert_eq!(shut.to_string(), "ssh: shut: no route");

    again.end_session(&session);
    drop(again);
    waiting("the daemon to end", || (!beacon_mux::listening(&pipe)).then_some(()));
}
