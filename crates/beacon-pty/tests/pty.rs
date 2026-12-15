//! End-to-end: real shell → pseudo-terminal → libghostty-vt.

use beacon_pty::{Pty, SpawnOptions};
use beacon_vt::Terminal;
use std::{io::{Read, Write}, sync::mpsc, thread, time::{Duration, Instant}};

fn opts(cmd: &str) -> SpawnOptions {
    SpawnOptions { command_line: cmd.into(), cwd: None, env: vec![("BEACON_TEST".into(), "marker-42".into())], cols: 80, rows: 24 }
}

/// The command lines and input of each test, in the platform's own shell.
#[cfg(windows)]
mod sh {
    pub const ECHO: &str = "cmd.exe /d /c echo hello-from-pty & echo %BEACON_TEST%";
    pub const INTERACTIVE: &str = "cmd.exe /d /q /k prompt $G";
    pub const PROMPT: char = '>';
    pub const TYPED: &[u8] = b"echo typed-%BEACON_TEST%\r";
    pub const SIZE: &[u8] = b"mode con\r";
}
#[cfg(unix)]
mod sh {
    pub const ECHO: &str = "sh -c 'echo hello-from-pty; echo $BEACON_TEST'";
    pub const INTERACTIVE: &str = "env PS1=$ sh";
    pub const PROMPT: char = '$';
    pub const TYPED: &[u8] = b"echo typed-$BEACON_TEST\r";
    pub const SIZE: &[u8] = b"stty size\r";
}

fn pump(mut reader: Box<dyn Read + Send>) -> mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut buf = [0u8; 65536];
        while let Ok(n) = reader.read(&mut buf) {
            if n == 0 || tx.send(buf[..n].to_vec()).is_err() { break; }
        }
    });
    rx
}

/// Feed output into the terminal until `pred` holds or we time out.
fn feed_until(rx: &mpsc::Receiver<Vec<u8>>, term: &mut Terminal, pred: impl Fn(&str) -> bool) -> String {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let text = term.plain_text().unwrap();
        if pred(&text) || Instant::now() > deadline { return text; }
        if let Ok(chunk) = rx.recv_timeout(Duration::from_millis(100)) { term.write(&chunk); }
    }
}

#[test]
fn runs_command_and_captures_output() {
    let mut pty = Pty::spawn(&opts(sh::ECHO)).unwrap();
    let rx = pump(pty.take_reader().unwrap());
    let mut term = Terminal::new(80, 24).unwrap();
    let text = feed_until(&rx, &mut term, |t| t.contains("marker-42"));
    assert!(text.contains("hello-from-pty"), "screen was: {text:?}");
    assert!(text.contains("marker-42"), "screen was: {text:?}");
    assert_eq!(pty.wait().unwrap(), 0);
}

#[test]
fn interactive_input_and_resize() {
    let mut pty = Pty::spawn(&opts(sh::INTERACTIVE)).unwrap();
    let rx = pump(pty.take_reader().unwrap());
    let mut w = pty.take_writer().unwrap();
    let mut term = Terminal::new(80, 24).unwrap();
    feed_until(&rx, &mut term, |t| t.contains(sh::PROMPT));

    w.write_all(sh::TYPED).unwrap();
    // Until the next prompt, not just the output: while it gets a prompt
    // ready, bash reads the terminal's size and writes it back, and a
    // resize that lands between the two is undone.
    let text = feed_until(&rx, &mut term, |t| t.contains("typed-marker-42") && t.trim_end().ends_with(sh::PROMPT));
    assert!(text.contains("typed-marker-42"), "screen was: {text:?}");

    pty.resize(100, 30).unwrap();
    term.resize(100, 30, 0, 0).unwrap();
    w.write_all(sh::SIZE).unwrap();
    let text = feed_until(&rx, &mut term, |t| t.contains("100"));
    assert!(text.contains("100"), "screen was: {text:?}");

    w.write_all(b"exit 7\r").unwrap();
    assert_eq!(pty.wait().unwrap(), 7);
}

#[test]
fn the_exit_watch_returns_when_the_child_has_exited() {
    let mut pty = Pty::spawn(&opts(sh::INTERACTIVE)).unwrap();
    let _rx = pump(pty.take_reader().unwrap());
    // Where the reader sees the exit itself, there is nothing to watch with.
    let Some(watch) = pty.exit_watch() else { return assert_eq!(std::env::consts::FAMILY, "unix") };
    let (tx, done) = mpsc::channel();
    thread::spawn(move || {
        watch();
        let _ = tx.send(());
    });
    assert!(done.recv_timeout(Duration::from_millis(300)).is_err(), "not while the shell runs");
    pty.kill().unwrap();
    drop(pty); // it has a handle of its own
    assert!(done.recv_timeout(Duration::from_secs(15)).is_ok());
}
