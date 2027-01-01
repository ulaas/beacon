//! `beacon ctl`: drive the session daemon from a command line, for
//! scripts and agents.
//!
//!   beacon ctl list [--json]            the panes: id, size, status, session, agent name, title
//!                                       (status: idle, busy or waiting)
//!   beacon ctl read <pane> [--lines N]  a pane's text (the last N lines)
//!   beacon ctl send <pane> [--enter] <text>
//!                                       type text into a pane, and with --enter press
//!                                       Enter after it. --enter may also come last
//!   beacon ctl spawn [--session name] [command]
//!                                       start a shell; prints its pane id. Without a
//!                                       session it joins the newest window's
//!   beacon ctl sessions [--json]        the sessions: name, shells, windows, status, seconds since left, what runs
//!   beacon ctl rename-session <name> <new name>
//!   beacon ctl end-session <name> [--yes]
//!                                       end a session's shells, and so the session. It
//!                                       asks first; --yes answers for you, and is needed
//!                                       where there is nobody to ask
//!   beacon ctl watch                    how the sessions and panes are, now and each time
//!                                       that changes: a line of JSON for each, with all
//!                                       of them in it. It goes on until it is ended, and
//!                                       waits where no daemon is running
//!   beacon ctl focus <pane>             have the window that shows the pane go to it and
//!                                       come forward; prints the window's process id. It
//!                                       fails if no window shows the pane's session,
//!                                       which `beacon --session <name>` then opens
//!   beacon ctl kill <pane>              end a pane's shell
//!   beacon ctl wait <pane> <text> [--timeout seconds]
//!                                       wait until the pane shows the text, in its
//!                                       last 2000 lines
//!   beacon ctl wait <pane> --idle [--timeout seconds]
//!                                       wait until the pane is not busy
//!
//! In JSON a pane has beside its status what its programs say of their
//! work: `progress` (`state`: normal, unknown, paused or error; and
//! `percent`), `message`, what it asked for attention with, and `exit`,
//! the exit code of the last command where the shell tells it.
//!
//! A shell the daemon started finds its pane's id in `BEACON_PANE`, and
//! in `BEACON_SESSION` the session it was started in.
//!
//! All take `--pipe <name>` to talk to a daemon other than the user's
//! own; in a shell a daemon started, that daemon is the one talked to
//! (`BEACON_PIPE`). With `--host <machine>` it is the one of another
//! machine, over SSH; `watch` then looks for a machine that went away
//! every ten seconds. The exit code is 0 on success, 1 on failure, 2 on bad usage.
//!
//! What `send` types and `spawn` runs is taken as it stands from its
//! first word on, flags and all: `beacon ctl spawn git log --json` runs
//! just that, so the flags of `ctl` itself come before it. Anywhere, a
//! `--` ends the flags: `beacon ctl send 3 -- --enter` types `--enter`.

use crate::mcp::{status_of, tail, wait_for, wait_limit};
use beacon_mux::{Client, Launch};
use beacon_mux::{Event, PaneInfo, Shown};
use std::io::{BufRead, ErrorKind, IsTerminal, Write};
use std::sync::Arc;
use std::time::Duration;

const USAGE: &str = "usage: beacon ctl list [--json] | read <pane> [--lines N] | send <pane> [--enter] <text> | spawn [--session name] [command] | sessions [--json] | rename-session <name> <new> | end-session <name> [--yes] | watch | focus <pane> | kill <pane> | wait <pane> <text>|--idle [--timeout seconds]   (all: [--pipe name | --host machine]; -- ends the flags)";

/// The longest `wait` waits, in seconds, however long it is asked to.
const MAX_WAIT: f64 = 30.0 * 24.0 * 3600.0;

/// Where a shell finds the daemon that started it.
pub const PIPE_ENV: &str = "BEACON_PIPE";

/// The daemon to talk to when none is named: the one whose shell this
/// runs in, else the user's own. That one is also where a shell went
/// whose daemon gave it to a later version.
pub fn pipe_here() -> String {
    let own = beacon_mux::default_pipe();
    std::env::var(PIPE_ENV).ok().filter(|pipe| !pipe.is_empty() && (beacon_mux::listening(pipe) || !beacon_mux::listening(&own))).unwrap_or(own)
}

/// A pane as `list --json`, `watch` and the MCP server tell of it.
pub fn pane_json(p: &PaneInfo) -> serde_json::Value {
    let progress = p.activity.progress.map(|progress| {
        let (state, percent) = progress.parts();
        serde_json::json!({ "state": state, "percent": percent })
    });
    serde_json::json!({
        "id": p.id, "cols": p.cols, "rows": p.rows, "status": p.status.name(), "title": p.title, "agent": p.label, "cwd": p.cwd, "session": p.session,
        "about": p.about, "progress": progress, "message": p.activity.message, "exit": p.activity.exit,
    })
}

/// A line of `watch`: all there is.
fn state_line(sessions: &[Shown], panes: &[PaneInfo]) -> String {
    let sessions: Vec<_> = sessions.iter().map(|s| serde_json::json!({ "name": s.name, "pids": s.pids })).collect();
    serde_json::json!({ "sessions": sessions, "panes": panes.iter().map(pane_json).collect::<Vec<_>>() }).to_string()
}

/// `watch`: write a line for each state there is, until nobody reads
/// them any more. A daemon that goes is waited for to come back, and
/// none is started. Returns the exit code.
fn watch(pipe: &str, out: &mut dyn Write) -> i32 {
    let mut last = String::new();
    let mut say = |line: String| {
        if line == last {
            return true;
        }
        let said = writeln!(out, "{line}").and_then(|()| out.flush()).is_ok();
        last = line;
        said
    };
    loop {
        match Client::connect(pipe, None, Arc::new(|| {})) {
            Ok(client) => {
                client.watch();
                loop {
                    match client.wait(Duration::from_secs(3600)) {
                        Some(Event::State { sessions, panes }) => {
                            if !say(state_line(&sessions, &panes)) {
                                return 0;
                            }
                        }
                        Some(Event::Disconnected) => break,
                        _ => {}
                    }
                }
            }
            // Trying again changes nothing about these.
            Err(e) if matches!(e.kind(), ErrorKind::Unsupported | ErrorKind::PermissionDenied) => {
                eprintln!("beacon: session daemon: {e}");
                return 1;
            }
            Err(_) => {
                if !say(state_line(&[], &[])) {
                    return 0;
                }
            }
        }
        std::thread::sleep(Duration::from_secs(if beacon_mux::machine_of(pipe).is_some() { 10 } else { 1 }));
    }
}

/// The words after `ctl`, told apart: the command and what it is given,
/// and the flags with their values (empty for a flag that takes none).
fn parse(args: &[String]) -> (Vec<String>, Vec<(String, String)>) {
    let (mut words, mut flags): (Vec<String>, Vec<(String, String)>) = Default::default();
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        // How many words come before the text that `send` types and the
        // command that `spawn` runs. Past its first word that is taken
        // as it stands: its flags are not ours.
        let before = match words.first().map(String::as_str) {
            Some("send") => 2,
            Some("spawn") => 1,
            _ => usize::MAX,
        };
        if words.len() > before {
            // But for `send <pane> <text> --enter`, as it was always written.
            if words[0] == "send" && arg == "--enter" && i + 1 == args.len() {
                flags.push((arg.to_string(), String::new()));
            } else {
                words.push(arg.to_string());
            }
        } else if arg == "--" {
            words.extend(args[i + 1..].iter().cloned());
            break;
        } else if matches!(arg, "--pipe" | "--host" | "--lines" | "--timeout" | "--session") {
            if let Some(value) = args.get(i + 1) {
                flags.push((arg.to_string(), value.clone()));
            }
            i += 1;
        } else if matches!(arg, "--json" | "--enter" | "--idle" | "--yes") {
            flags.push((arg.to_string(), String::new()));
        } else {
            words.push(arg.to_string());
        }
        i += 1;
    }
    (words, flags)
}

/// What ending a session does, as the question to ask before it.
fn ending(name: &str, shells: usize, windows: usize) -> String {
    let shells = if shells == 1 { "its shell".to_string() } else { format!("its {shells} shells") };
    let closes = match windows {
        0 => "",
        1 => ", and close its window",
        _ => ", and close its windows",
    };
    format!("End session {name} and {shells}{closes}?")
}

/// Ask `question` of whoever is at the terminal, and return whether the
/// answer read from `input` is yes. Where there is no terminal there is
/// nobody to ask, and that is an error: not asking has to be said.
fn agreed(question: &str, terminal: bool, input: &mut dyn BufRead) -> std::io::Result<bool> {
    if !terminal {
        return Err(std::io::Error::other("there is nobody to ask here; say --yes to end the session without being asked"));
    }
    eprint!("{question} [y/N] ");
    let mut answer = String::new();
    input.read_line(&mut answer)?;
    Ok(matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes"))
}

/// Run a `ctl` command; `args` are the words after `ctl`. `shell` is the
/// command `spawn` runs when none is given. Returns the exit code.
pub fn run(args: &[String], shell: &str) -> i32 {
    let (words, flags) = parse(args);
    let flag = |name: &str| flags.iter().find(|(flag, _)| flag == name).map(|(_, value)| value.clone());
    let has = |name: &str| flags.iter().any(|(flag, _)| flag == name);
    let Some(command) = words.first().cloned() else {
        eprintln!("{USAGE}");
        return 2;
    };
    let pane = || words.get(1).and_then(|w| w.parse::<u64>().ok());
    let pipe = match flag("--host") {
        None => flag("--pipe").unwrap_or_else(pipe_here),
        Some(host) => match beacon_mux::pipe_on(&host) {
            Some(pipe) => pipe,
            None => {
                eprintln!("beacon: {host:?} is not the name of a machine");
                return 2;
            }
        },
    };
    if command == "watch" {
        return watch(&pipe, &mut std::io::stdout());
    }

    // Only `spawn` starts a daemon; everything else needs one running.
    let launch = (command == "spawn").then(|| std::env::current_exe().ok()).flatten().map(|program| Launch { program, args: vec!["--daemon".into(), "--pipe".into(), pipe.clone()] });
    let mut client = match Client::connect(&pipe, launch, Arc::new(|| {})) {
        Ok(client) => client,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            eprintln!("beacon: no session daemon is running (start Beacon with session.persist, or use `beacon ctl spawn`)");
            return 1;
        }
        Err(e) => {
            eprintln!("beacon: session daemon: {e}");
            return 1;
        }
    };

    let result: std::io::Result<()> = (|| {
        match (command.as_str(), pane()) {
            ("list", _) => {
                let panes = client.list()?;
                if has("--json") {
                    let items: Vec<serde_json::Value> = panes.iter().map(pane_json).collect();
                    println!("{}", serde_json::Value::Array(items));
                } else {
                    for p in panes {
                        println!("{}\t{}x{}\t{}\t{}\t{}\t{}", p.id, p.cols, p.rows, p.status.name(), p.session, if p.label.is_empty() { "-" } else { &p.label }, p.title);
                    }
                }
            }
            ("read", Some(pane)) => {
                // All of it for no number; the daemon cuts it either way.
                let lines: u32 = flag("--lines").and_then(|n| n.parse().ok()).unwrap_or(0);
                let text = client.read_tail(pane, lines)?;
                println!("{}", tail(&text, if lines == 0 { usize::MAX } else { lines as usize }));
            }
            ("send", Some(pane)) if words.len() >= 3 => {
                let mut text = words[2..].join(" ");
                if has("--enter") {
                    text.push('\r');
                }
                status_of(&mut client, pane)?; // fails if there is no such pane
                client.input(pane, text.as_bytes());
                client.list()?; // an answer after the input proves it was taken
            }
            ("spawn", _) => {
                let line = if words.len() > 1 { words[1..].join(" ") } else { shell.to_string() };
                println!("{}", client.spawn_wait_to(&line, 120, 30, "", "", &flag("--session").unwrap_or_default())?);
            }
            ("sessions", _) => {
                let sessions = client.sessions()?;
                if has("--json") {
                    let items: Vec<serde_json::Value> = sessions.iter().map(|s| serde_json::json!({ "name": s.name, "panes": s.panes, "windows": s.windows, "status": s.status.name(), "about": s.about, "idle": s.idle, "pids": s.pids, "lost": s.lost })).collect();
                    println!("{}", serde_json::Value::Array(items));
                } else {
                    for s in sessions {
                        println!("{}\t{}\t{}\t{}\t{}\t{}", s.name, s.panes, s.windows, s.status.name(), s.idle, s.about);
                    }
                }
            }
            ("rename-session", _) if words.len() == 3 => {
                client.rename_session(&words[1], &words[2])?;
            }
            ("end-session", _) if words.len() == 2 => {
                let Some(session) = client.sessions()?.into_iter().find(|s| s.name == words[1]) else {
                    return Err(std::io::Error::other(format!("there is no session {}", words[1])));
                };
                let stdin = std::io::stdin();
                if !has("--yes") && !agreed(&ending(&session.name, (session.panes + session.lost) as usize, session.windows as usize), stdin.is_terminal(), &mut stdin.lock())? {
                    return Err(std::io::Error::other(format!("session {} was kept", session.name)));
                }
                client.end_session(&words[1]);
                client.sessions()?; // an answer after the request proves it was taken
            }
            ("focus", Some(pane)) => {
                // Said by whoever is in front, or it does nothing.
                crate::shell::allow_foreground();
                for pid in client.focus(pane)? {
                    println!("{pid}");
                }
            }
            ("kill", Some(pane)) => {
                status_of(&mut client, pane)?;
                client.kill(pane);
                client.list()?;
            }
            ("wait", Some(pane)) if has("--idle") || words.len() >= 3 => {
                let needle = (!has("--idle")).then(|| words[2..].join(" "));
                let limit = wait_limit(flag("--timeout").and_then(|s| s.parse().ok()), MAX_WAIT);
                let waited = wait_for(&mut client, pane, needle.as_deref(), limit, 0)?;
                match (waited.done, &needle) {
                    // Prints what it ended as: idle, or waiting for the user.
                    (true, None) => println!("{}", waited.status.name()),
                    (true, Some(_)) => {}
                    (false, None) => return Err(std::io::Error::new(ErrorKind::TimedOut, format!("pane {pane} was still busy"))),
                    (false, Some(needle)) => return Err(std::io::Error::new(ErrorKind::TimedOut, format!("pane {pane} did not show {needle:?} in time"))),
                }
            }
            _ => return Err(std::io::Error::new(ErrorKind::InvalidInput, USAGE)),
        }
        Ok(())
    })();
    match result {
        Ok(()) => 0,
        Err(e) if e.kind() == ErrorKind::InvalidInput => {
            eprintln!("{e}");
            2
        }
        Err(e) => {
            eprintln!("beacon: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ending_a_session_takes_a_yes() {
        let answer = |text: &str, terminal: bool| agreed("End it?", terminal, &mut text.as_bytes()).ok();
        assert_eq!(answer("y\n", true), Some(true));
        assert_eq!(answer(" YES \r\n", true), Some(true));
        for no in ["n\n", "\n", "", "yeah\n", "no\n"] {
            assert_eq!(answer(no, true), Some(false), "{no:?}");
        }
        // With nobody to ask, the answer is not taken from what is piped in.
        assert_eq!(answer("y\n", false), None);
    }

    #[test]
    fn flags_end_where_what_is_typed_or_run_begins() {
        let parsed = |line: &str| {
            let (words, flags) = parse(&line.split(' ').map(String::from).collect::<Vec<_>>());
            (words.join(" "), flags.iter().map(|(flag, value)| format!("{flag}={value}")).collect::<Vec<_>>().join(" "))
        };
        let is = |words: &str, flags: &str| (words.to_string(), flags.to_string());
        // What is run or typed keeps its own flags.
        assert_eq!(parsed("spawn git log --json"), is("spawn git log --json", ""));
        assert_eq!(parsed("spawn --session work --pipe p git log --session x"), is("spawn git log --session x", "--session=work --pipe=p"));
        assert_eq!(parsed("send 1 ls --lines 5"), is("send 1 ls --lines 5", ""));
        assert_eq!(parsed("send 1 git log -- a.rs"), is("send 1 git log -- a.rs", ""));
        // Enter may be asked for before the text, or as it always was, after it.
        assert_eq!(parsed("send --enter 1 ls -la"), is("send 1 ls -la", "--enter="));
        assert_eq!(parsed("send 1 --enter ls --enter x"), is("send 1 ls --enter x", "--enter="));
        assert_eq!(parsed("send 1 ls -la --enter"), is("send 1 ls -la", "--enter="));
        // After --, nothing is a flag.
        assert_eq!(parsed("send 1 -- --enter"), is("send 1 --enter", ""));
        assert_eq!(parsed("send 1 --enter -- ls --enter"), is("send 1 ls --enter", "--enter="));
        assert_eq!(parsed("spawn -- --json"), is("spawn --json", ""));
        assert_eq!(parsed("wait 3 -- --idle"), is("wait 3 --idle", ""));
        // The other commands take their flags anywhere.
        assert_eq!(parsed("wait 3 --idle --timeout -1"), is("wait 3", "--idle= --timeout=-1"));
        assert_eq!(parsed("--pipe p wait 3 two words --timeout 5"), is("wait 3 two words", "--pipe=p --timeout=5"));
        assert_eq!(parsed("read 2 --lines 5 --json"), is("read 2", "--lines=5 --json="));
        assert_eq!(parsed("list --pipe"), is("list", ""), "a flag with its value missing says nothing");
    }

    #[test]
    fn a_line_of_watch_has_all_there_is() {
        use beacon_vt::status::{Activity, Progress};
        let pane = PaneInfo { id: 3, session: "work".into(), activity: Activity { progress: Some(Progress::Percent(37)), message: "Which\u{11f}?".into(), exit: Some(2) }, ..Default::default() };
        let line = state_line(&[Shown { name: "work".into(), pids: vec![7] }], &[pane, PaneInfo::default()]);
        assert!(!line.contains('\n'));
        let state: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(state["sessions"][0], serde_json::json!({ "name": "work", "pids": [7] }));
        assert_eq!(state["panes"][0]["progress"], serde_json::json!({ "state": "normal", "percent": 37 }));
        assert_eq!((&state["panes"][0]["message"], &state["panes"][0]["exit"]), (&"Which\u{11f}?".into(), &2.into()));
        assert!(state["panes"][1]["progress"].is_null() && state["panes"][1]["exit"].is_null());
    }

    #[test]
    fn the_question_says_what_ends() {
        assert_eq!(ending("work", 1, 0), "End session work and its shell?");
        assert_eq!(ending("work", 3, 1), "End session work and its 3 shells, and close its window?");
        assert_eq!(ending("work", 2, 2), "End session work and its 2 shells, and close its windows?");
    }
}
