//! The program itself, twice: the second takes the first one's shells
//! while they run.

use beacon_mux::{Client, Event};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[cfg(windows)]
mod os {
    pub fn pipe(test: &str) -> String {
        format!(r"\\.\pipe\beacon-handover-{test}-{}", std::process::id())
    }
    pub const SHELL: &str = "cmd.exe /d /q /k prompt $G";
    pub const SET: &[u8] = b"set KEPT=of old& echo first-marker\r";
    pub const SHOW: &[u8] = b"echo [%KEPT%] %BEACON_PANE%\r";
    /// Writes a line each moment, so that some comes at any moment.
    pub const BUSY: &str = "cmd.exe /d /q /c for /l %i in (1,1,100000000) do @echo line %i.";
}
#[cfg(unix)]
mod os {
    pub fn pipe(test: &str) -> String {
        std::env::temp_dir().join(format!("beacon-handover-{test}-{}.sock", std::process::id())).display().to_string()
    }
    pub const SHELL: &str = "env PS1=$ sh";
    pub const SET: &[u8] = b"KEPT='of old'; echo first-marker\r";
    pub const SHOW: &[u8] = b"echo \"[$KEPT] $BEACON_PANE\"\r";
    pub const BUSY: &str = "sh -c 'i=0; while :; do i=$((i+1)); echo line $i.; done'";
}

const BEACON: &str = env!("CARGO_BIN_EXE_beacon");

fn waiting<T>(what: &str, mut look: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(found) = look() {
            return found;
        }
        assert!(Instant::now() < deadline, "waited for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A daemon of the program's own, its sessions kept in `dir`.
fn daemon(pipe: &str, dir: &PathBuf) -> Child {
    let child = Command::new(BEACON).args(["--daemon", "--pipe", pipe, "--sessions"]).arg(dir).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    waiting("the daemon", || beacon_mux::listening(pipe).then_some(()));
    child
}

fn connect(pipe: &str, attach: &str) -> Client {
    waiting("a connection", || Client::connect_as(pipe, None, attach, Arc::new(|| {})).ok())
}

fn spawn(client: &mut Client, command: &str) -> u64 {
    let req = client.spawn(command, 80, 24);
    waiting("a shell", || match client.wait(Duration::from_secs(1)) {
        Some(Event::Spawned { req: r, pane }) if r == req => Some(pane),
        Some(Event::SpawnFailed { message, .. }) => panic!("{message}"),
        _ => None,
    })
}

fn text(client: &mut Client, pane: u64) -> String {
    client.read_tail(pane, 2000).unwrap()
}

fn take_over(from: &str, to: &str, dir: &PathBuf) -> bool {
    Command::new(BEACON).args(["--take-over", from, "--pipe", to, "--sessions"]).arg(dir).status().unwrap().success()
}

/// Ends what is left on the pipes when the test does, however it does.
struct Tidy<'a>([&'a str; 2]);

impl Drop for Tidy<'_> {
    fn drop(&mut self) {
        for pipe in self.0.iter().filter(|pipe| beacon_mux::listening(pipe)) {
            let _ = Command::new(BEACON).args(["--end-sessions", "--pipe", pipe]).stdout(Stdio::null()).status();
        }
    }
}

fn end(pipe: &str) {
    let mut client = connect(pipe, "");
    for session in client.sessions().unwrap() {
        client.end_session(&session.name);
    }
    drop(client);
    waiting("the daemon to end", || (!beacon_mux::listening(pipe)).then_some(()));
}

#[test]
fn shells_go_on_under_another_daemon() {
    let (one, two) = (os::pipe("one"), os::pipe("two"));
    let dir = std::env::temp_dir().join(format!("beacon-handover-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let _tidy = Tidy([&one, &two]);
    let mut first = daemon(&one, &dir);

    let mut window = connect(&one, "work");
    let shell = spawn(&mut window, os::SHELL);
    let busy = spawn(&mut window, os::BUSY);
    window.set_layout(b"{\"tabs\":[]}");
    window.input(shell, os::SET);
    waiting("the first marker", || text(&mut window, shell).contains("first-marker\n").then_some(()));
    let line = |text: &str| text.lines().rev().filter_map(|l| l.strip_prefix("line ")?.strip_suffix('.')?.parse::<u64>().ok()).next();
    waiting("the busy one", || line(&text(&mut window, busy)));

    // To the same pipe, and back and forth between two; with a window on
    // it, which is told, and with none.
    for (round, (from, to)) in [(&one, &one), (&one, &two), (&two, &one), (&one, &one)].into_iter().enumerate() {
        let before = waiting("the busy one", || line(&text(&mut window, busy)));
        assert!(take_over(from, to, &dir), "round {round}");
        let told = waiting("the word that the shells move", || match window.wait(Duration::from_secs(1)) {
            Some(Event::Moving { to: told }) => Some(told),
            _ => None,
        });
        assert_eq!(&told, to);
        waiting("the end of the first connection", || matches!(window.wait(Duration::from_secs(1)), Some(Event::Disconnected)).then_some(()));
        window = connect(to, "work");
        assert_eq!(window.session, "work");
        assert_eq!(window.layout, b"{\"tabs\":[]}");
        assert_eq!(window.panes.iter().map(|p| p.id).collect::<Vec<_>>(), [shell, busy]);
        // What was on the screen is there, and the shell is the same one.
        assert!(text(&mut window, shell).contains("first-marker"), "round {round}");
        window.input(shell, os::SHOW);
        let said = format!("[of old] {shell}");
        waiting("the shell's answer", || (text(&mut window, shell).matches(&said).count() == round + 1).then_some(()));
        // No line of the busy one is lost or read twice where it changed hands.
        waiting("more of the busy one", || line(&text(&mut window, busy)).filter(|now| *now > before));
        let all = window.read_tail(busy, 0).unwrap();
        let lines: Vec<u64> = all.lines().filter_map(|l| l.strip_prefix("line ")?.strip_suffix('.')?.parse().ok()).collect();
        if let Some(gap) = lines.windows(2).find(|two| two[1] != two[0] + 1) {
            let at = all.find(&format!("line {}.", gap[0])).unwrap_or(0);
            panic!("round {round}: from {gap:?}: {:?}", &all[at..(at + 80).min(all.len())]);
        }
        // It takes a new size.
        window.attach(shell);
        let handle = window.handle(shell);
        handle.resize(90 + round as u16, 30, 8, 16);
        waiting("the new size", || window.list().unwrap().iter().any(|p| p.id == shell && p.cols == 90 + round as u16).then_some(()));
    }

    // What cannot take them leaves them where they are.
    let nothing = beacon_mux::Launch { program: dir.join("no-such-program"), args: Vec::new() };
    assert!(beacon_mux::hand_over(&one, &nothing, &one, true).is_err());
    let wrong = beacon_mux::Launch { program: BEACON.into(), args: vec!["--can-resume".into(), "0".into()] };
    #[cfg(windows)]
    assert!(beacon_mux::hand_over(&one, &wrong, &one, true).is_err());
    let _ = wrong;
    assert!(beacon_mux::hand_over(&one, &nothing, &one, false).unwrap_err().to_string().contains("windows"));
    window.input(shell, b"echo still-here\r");
    waiting("the shell after all that", || text(&mut window, shell).contains("still-here\n").then_some(()));
    let before = waiting("the busy one", || line(&text(&mut window, busy)));
    waiting("the busy one, read on", || line(&text(&mut window, busy)).filter(|now| *now > before));

    drop(window);
    end(&one);
    let _ = first.wait();
    std::fs::remove_dir_all(&dir).unwrap();
}
