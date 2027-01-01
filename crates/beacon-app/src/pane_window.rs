//! A window for one pane: `beacon --pane <id>`, and the action that opens
//! one. The pane leaves the window that shows it and gets a session to
//! itself, which the new window shows without bars, for a window manager
//! to place beside others. Its shell runs on through all of that.

use beacon_mux::{ATTACH_NEW, Client, PaneId};
use std::io::{Error, ErrorKind, Result};
use std::sync::Arc;

/// What of a window's own arguments does not go for another's: where it
/// is and what it shows. Each has a value after it.
const ITS_OWN: [&str; 6] = ["--pane", "--session", "--persist", "--pos", "--pipe", "--settings"];

/// `args` without the flags in `names` and their values.
fn without(args: &[String], names: &[&str]) -> Vec<String> {
    let mut kept = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if names.contains(&arg.as_str()) {
            args.next();
        } else {
            kept.push(arg.clone());
        }
    }
    kept
}

/// The arguments of a window that shows `pane` alone, for one started
/// with `--pane` and `args`. None where the pane has such a window: that
/// one has been asked to come forward.
pub fn open(pane: &str, args: Vec<String>) -> Result<Option<Vec<String>>> {
    let pane: PaneId = pane.parse().map_err(|_| Error::new(ErrorKind::InvalidInput, format!("{pane} is not a pane's number (see `beacon ctl list`)")))?;
    let pipe = crate::flag(&args, "--pipe").unwrap_or_else(crate::ctl::pipe_here);
    let mut client = Client::connect(&pipe, None, Arc::new(|| {})).map_err(|e| match e.kind() {
        ErrorKind::NotFound => Error::new(ErrorKind::NotFound, "no session daemon is running"),
        _ => e,
    })?;
    let Some(session) = alone(&mut client, pane)? else { return Ok(None) };
    let mut args = without(&args, &["--pane", "--session", "--persist", "--pipe"]);
    args.retain(|arg| arg != "--focus-mode");
    args.extend(["--session".into(), session, "--focus-mode".into()]);
    if pipe != beacon_mux::default_pipe() {
        args.extend(["--pipe".into(), pipe]);
    }
    Ok(Some(args))
}

/// Have `pane` be alone in its session, and say which that is. None where
/// it was and a window shows it: that one comes forward.
fn alone(client: &mut Client, pane: PaneId) -> Result<Option<String>> {
    let session_of = |client: &mut Client| -> Result<(String, usize)> {
        let panes = client.list()?;
        let session = panes.iter().find(|p| p.id == pane).map(|p| p.session.clone()).ok_or_else(|| Error::new(ErrorKind::NotFound, format!("there is no pane {pane}")))?;
        let many = panes.iter().filter(|p| p.session == session).count();
        Ok((session, many))
    };
    let (session, many) = session_of(client)?;
    let shown = client.sessions()?.iter().any(|s| s.name == session && s.windows > 0);
    if many > 1 {
        client.move_pane(pane, ATTACH_NEW);
        return Ok(Some(session_of(client)?.0));
    }
    if shown {
        crate::shell::allow_foreground();
        client.focus(pane)?;
        return Ok(None);
    }
    Ok(Some(session))
}

/// Start a window for `pane`, from one that was started with `args`.
pub fn start(pane: PaneId, args: &[String]) -> Result<()> {
    let mut command = std::process::Command::new(std::env::current_exe()?);
    command.args(without(args, &ITS_OWN)).arg("--pane").arg(pane.to_string());
    if let Some(pipe) = crate::flag(args, "--pipe") {
        command.args(["--pipe", &pipe]);
    }
    wait_apart(command)
}

fn wait_apart(mut command: std::process::Command) -> Result<()> {
    let mut window = command.stdin(std::process::Stdio::null()).spawn()?;
    // (Waited for, so that nothing of it stays behind on Linux.)
    std::thread::spawn(move || window.wait());
    Ok(())
}

/// Start a window for the sessions of the machine on `pipe`, from one
/// that was started with `args`.
pub fn start_on(pipe: &str, args: &[String]) -> Result<()> {
    let mut command = std::process::Command::new(std::env::current_exe()?);
    command.args(without(args, &ITS_OWN)).args(["--pipe", pipe]);
    wait_apart(command)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn words(all: &[&str]) -> Vec<String> {
        all.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_windows_look_goes_with_the_pane_and_its_place_does_not() {
        let args = words(&["--opacity", "0.5", "--session", "work", "--vertical-tabs", "--pos", "10,20"]);
        assert_eq!(without(&args, &ITS_OWN), ["--opacity", "0.5", "--vertical-tabs"]);
        assert!(open("three", Vec::new()).is_err());
    }

    #[test]
    fn a_pane_gets_a_session_to_itself_once() {
        let pipe = crate::testing::pipe("pane-window");
        let daemon = {
            let pipe = pipe.clone();
            std::thread::spawn(move || beacon_mux::daemon::run(&pipe))
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        while !beacon_mux::listening(&pipe) {
            assert!(Instant::now() < deadline, "no daemon");
            std::thread::sleep(Duration::from_millis(20));
        }
        let mut script = Client::connect(&pipe, None, Arc::new(|| {})).unwrap();
        let first = script.spawn_wait_to(crate::testing::SHELL, 80, 24, "", "", "work").unwrap();
        let second = script.spawn_wait_to(crate::testing::SHELL, 80, 24, "", "", "work").unwrap();
        let ask = |pane: PaneId| open(&pane.to_string(), words(&["--pane", "9", "--opacity", "0.5", "--pipe", &pipe]));
        let args = ask(second).unwrap().unwrap();
        assert_eq!(args, words(&["--opacity", "0.5", "--session", "1", "--focus-mode", "--pipe", &pipe]));
        // It has one now; and the other is alone by that, under its name.
        assert_eq!(ask(second).unwrap(), Some(args));
        assert_eq!(crate::flag(&ask(first).unwrap().unwrap(), "--session").as_deref(), Some("work"));
        assert_eq!(script.list().unwrap().len(), 2, "both shells run on");
        // With a window on it, that one is asked to come forward.
        let window = Client::connect_as(&pipe, None, "1", Arc::new(|| {})).unwrap();
        assert_eq!(ask(second).unwrap(), None);
        let deadline = Instant::now() + Duration::from_secs(10);
        while !matches!(window.wait(Duration::from_millis(200)), Some(beacon_mux::Event::Show { pane }) if pane == second) {
            assert!(Instant::now() < deadline, "its window was not asked to come forward");
        }
        assert_eq!(ask(99).unwrap_err().kind(), ErrorKind::NotFound);
        drop(window);
        script.end_session("1");
        script.end_session("work");
        drop(script);
        daemon.join().unwrap().unwrap();
    }
}
