//! End to end: a real daemon, real shells, clients that come and go.

use beacon_mux::{Client, Event, PaneInfo, Shown};
use beacon_vt::{Status, Terminal, status::Progress};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A pipe of the test's own, a shell that prompts, and what to type into
/// it to learn its directory and to ring the bell.
#[cfg(windows)]
mod os {
    pub fn pipe(test: &str) -> String {
        format!(r"\\.\pipe\beacon-mux-test-{test}-{}", std::process::id())
    }
    pub const SHELL: &str = "cmd.exe /d /q /k prompt $G";
    /// A program that runs for a while and reads nothing.
    pub const DEAF: &str = "ping.exe -n 60 127.0.0.1";
    /// What to type to have a file written out.
    pub const SHOW: &str = "type";
    pub const PLACE: &[u8] = b"echo [%BEACON_PANE%:%BEACON_SESSION%]\r";
    pub const WHERE: &[u8] = b"cd\r";
    pub const BELL: &[u8] = b"echo \x07\r";
}
#[cfg(unix)]
mod os {
    pub fn pipe(test: &str) -> String {
        std::env::temp_dir().join(format!("beacon-mux-test-{test}-{}.sock", std::process::id())).display().to_string()
    }
    pub const SHELL: &str = "env PS1=$ sh";
    pub const DEAF: &str = "sleep 60";
    pub const SHOW: &str = "cat";
    pub const PLACE: &[u8] = b"echo \"[$BEACON_PANE:$BEACON_SESSION]\"\r";
    pub const WHERE: &[u8] = b"pwd\r";
    pub const BELL: &[u8] = b"printf '\\a'\r";
}

/// Connect as a script would: not a window, seeing every session.
fn connect(pipe: &str) -> Client {
    window(pipe, "")
}

/// Connect as a window asking for the session `attach`.
fn window(pipe: &str, attach: &str) -> Client {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match Client::connect_as(pipe, None, attach, Arc::new(|| {})) {
            Ok(c) => return c,
            Err(e) if Instant::now() > deadline => panic!("could not connect: {e}"),
            Err(_) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
}

/// Feed a client's events for `pane` into `term` until its text contains `needle`.
fn until(client: &Client, term: &mut Terminal, pane: u64, needle: &str) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let text = term.plain_text().unwrap();
        if text.contains(needle) {
            return;
        }
        assert!(Instant::now() < deadline, "never saw {needle:?}; screen:\n{text}");
        match client.wait(Duration::from_millis(200)) {
            Some(Event::Output { pane: p, bytes }) | Some(Event::Replay { pane: p, bytes, .. }) if p == pane => term.write(&bytes),
            Some(Event::Exited { pane: p }) if p == pane => panic!("the shell exited"),
            _ => {}
        }
    }
}

#[test]
fn shells_outlive_their_clients() {
    let pipe = os::pipe("shells");
    let daemon = {
        let pipe = pipe.clone();
        std::thread::spawn(move || beacon_mux::daemon::run(&pipe))
    };

    // First client: start a shell and run something in it.
    let mut first = window(&pipe, beacon_mux::ATTACH_AUTO);
    assert!(first.panes.is_empty() && first.layout.is_empty());
    assert_eq!(first.session, "1", "the first window gets a session of its own");
    let req = first.spawn(os::SHELL, 80, 24);
    let pane = loop {
        match first.wait(Duration::from_secs(10)).expect("an answer to spawn") {
            Event::Spawned { req: r, pane } if r == req => break pane,
            Event::SpawnFailed { message, .. } => panic!("spawn failed: {message}"),
            _ => {}
        }
    };
    first.attach(pane);
    first.set_layout(b"one tab");
    let mut term = Terminal::new(80, 24).unwrap();
    first.input(pane, b"echo first-marker\r");
    until(&first, &mut term, pane, "first-marker\n");
    drop(first); // the window closes

    // Second client: the shell is still there, with what it showed.
    // (Once the daemon has seen the first one go.)
    let mut watcher = connect(&pipe);
    let deadline = Instant::now() + Duration::from_secs(10);
    while watcher.sessions().unwrap().iter().any(|s| s.windows > 0) {
        assert!(Instant::now() < deadline, "the daemon never noticed the window closing");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(watcher.sessions().unwrap().iter().map(|s| (s.name.as_str(), s.panes, s.windows)).collect::<Vec<_>>(), vec![("1", 1, 0)]);
    drop(watcher);
    let mut second = window(&pipe, beacon_mux::ATTACH_AUTO);
    assert_eq!(second.session, "1", "the next window comes back to the session that was left");
    assert_eq!(second.panes.iter().map(|p| (p.id, p.cols, p.rows)).collect::<Vec<_>>(), vec![(pane, 80, 24)]);
    assert_eq!(second.layout, b"one tab");
    second.attach(pane);
    let mut term = Terminal::new(80, 24).unwrap();
    until(&second, &mut term, pane, "first-marker\n");
    // And it still takes input.
    second.input(pane, b"echo second-marker\r");
    until(&second, &mut term, pane, "second-marker\n");

    // A third client, as a script would be: it can list and read panes,
    // and the pane it starts is announced to the client already there.
    let mut script = connect(&pipe);
    assert_eq!(script.list().unwrap().iter().map(|p| p.id).collect::<Vec<_>>(), vec![pane]);
    assert!(script.read(pane).unwrap().contains("second-marker"));
    // Asked for the end of it, the daemon sends no more than that.
    let (all, end) = (script.read(pane).unwrap(), script.read_tail(pane, 2).unwrap());
    assert!(end.lines().count() == 2 && all.ends_with(&end) && all.len() > end.len(), "{end:?} of {all:?}");
    assert!(script.read(pane + 100).is_err(), "no such pane");
    let home = std::env::temp_dir().canonicalize().unwrap().display().to_string().trim_start_matches(r"\\?\").to_string();
    let extra = script.spawn_wait_in(os::SHELL, 60, 10, &home, "helper").unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match second.wait(Duration::from_millis(200)) {
            Some(Event::Added { pane: p, cols: 60, rows: 10, label, cwd }) if p == extra && label == "helper" && cwd == home => break,
            _ => assert!(Instant::now() < deadline, "the new pane was not announced"),
        }
    }
    let listed = second.list().unwrap();
    assert_eq!(listed.len(), 2);
    assert_eq!((listed[1].label.as_str(), listed[1].cwd.as_str()), ("helper", home.as_str()));
    assert_eq!((listed[0].label.as_str(), listed[0].cwd.as_str()), ("", ""));
    // The named pane really started in its directory.
    script.input(extra, os::WHERE);
    let deadline = Instant::now() + Duration::from_secs(10);
    while !script.read(extra).unwrap().to_lowercase().contains(&home.to_lowercase()) {
        assert!(Instant::now() < deadline, "the pane is not in {home}: {:?}", script.read(extra));
        std::thread::sleep(Duration::from_millis(100));
    }

    // Sessions. A window opened while another is showing a session gets
    // a new one, with nothing in it and nothing of the first's to see.
    let mut other = window(&pipe, beacon_mux::ATTACH_AUTO);
    assert_eq!((other.session.as_str(), other.panes.len(), other.layout.len()), ("2", 0, 0));
    let theirs = other.spawn_wait(os::SHELL, 70, 20).unwrap();
    other.set_layout(b"their tab");
    assert_eq!(other.list().unwrap().iter().map(|p| p.id).collect::<Vec<_>>(), vec![theirs], "a window sees its own session");
    assert_eq!(second.list().unwrap().iter().map(|p| p.id).collect::<Vec<_>>(), vec![pane, extra]);
    let all = script.list().unwrap();
    assert_eq!(all.iter().map(|p| (p.id, p.session.as_str())).collect::<Vec<_>>(), vec![(pane, "1"), (extra, "1"), (theirs, "2")], "a script sees them all, and where they are");
    // A session is renamed for everyone, and its windows are told.
    assert!(script.rename_session("2", "1").is_err(), "the name is taken");
    assert!(script.rename_session("9", "work").is_err(), "no such session");
    let sessions = script.rename_session("2", "work").unwrap();
    assert_eq!(sessions.iter().map(|s| (s.name.as_str(), s.panes, s.windows)).collect::<Vec<_>>(), vec![("1", 2, 1), ("work", 1, 1)]);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match other.wait(Duration::from_millis(200)) {
            Some(Event::Renamed { name }) if name == "work" => break,
            _ => assert!(Instant::now() < deadline, "the window was not told its session's new name"),
        }
    }
    // A script starts a pane in a session by name; only that session's window hears.
    let sent = script.spawn_wait_to(os::SHELL, 50, 12, "", "", "work").unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match other.wait(Duration::from_millis(200)) {
            Some(Event::Added { pane: p, .. }) if p == sent => break,
            _ => assert!(Instant::now() < deadline, "the session's window did not hear of the new pane"),
        }
    }
    while let Some(event) = second.wait(Duration::from_millis(50)) {
        assert!(!matches!(event, Event::Added { .. }), "the other session's window heard of it: {event:?}");
    }
    // A session is shown by one window: asking by name for one on show is
    // refused, and its window is asked to come forward.
    let refused = Client::connect_as(&pipe, None, "work", Arc::new(|| {})).err().expect("a second window on a session");
    assert_eq!(refused.kind(), std::io::ErrorKind::AlreadyExists, "{refused}");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match other.wait(Duration::from_millis(200)) {
            Some(Event::Raise) => break,
            _ => assert!(Instant::now() < deadline, "the session's window was not asked to come forward"),
        }
    }
    // The list says what each runs, and shows the end of a screen.
    let listed = script.sessions().unwrap();
    assert_eq!(listed.iter().map(|s| s.panes).collect::<Vec<_>>(), vec![2, 2]);
    // cmd sets a title; a plain sh started nowhere in particular says
    // nothing of what it runs or where, and is left out of the words.
    if cfg!(windows) {
        assert_eq!(listed.iter().map(|s| s.shells.len()).collect::<Vec<_>>(), vec![2, 2]);
    }
    assert!(listed.iter().all(|s| !s.screen.is_empty()), "{listed:?}");
    // A pane moves to another session: its window gets it, and the one that sent it lets go.
    second.move_pane(extra, "work");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match other.wait(Duration::from_millis(200)) {
            Some(Event::Added { pane: p, .. }) if p == extra => break,
            _ => assert!(Instant::now() < deadline, "the pane did not arrive in the other session"),
        }
    }
    assert_eq!(second.list().unwrap().iter().map(|p| p.id).collect::<Vec<_>>(), vec![pane]);
    // And back, to a session by name from a script.
    other.move_pane(extra, "1");
    let deadline = Instant::now() + Duration::from_secs(10);
    while second.list().unwrap().len() != 2 {
        assert!(Instant::now() < deadline, "the pane did not come back");
        std::thread::sleep(Duration::from_millis(20));
    }
    second.attach(extra);
    // Ending a session ends its shells; with its window gone it is forgotten.
    script.end_session("work");
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut gone = 0;
    while gone < 2 {
        match other.wait(Duration::from_millis(200)) {
            Some(Event::Exited { pane: p }) if p == theirs || p == sent => gone += 1,
            _ => assert!(Instant::now() < deadline, "the session's shells did not end"),
        }
    }
    drop(other);
    let deadline = Instant::now() + Duration::from_secs(10);
    while script.sessions().unwrap().len() != 1 {
        assert!(Instant::now() < deadline, "the ended session is still listed: {:?}", script.sessions());
        std::thread::sleep(Duration::from_millis(20));
    }

    // Status: a bell makes the pane wait for the user, and everyone is
    // told; input ends the wait, and the pane then goes quiet.
    let status_of = |c: &mut Client, id| c.list().unwrap().into_iter().find(|p| p.id == id).unwrap().status;
    script.input(extra, os::BELL);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match second.wait(Duration::from_millis(200)) {
            Some(Event::Status { pane: p, status: Status::Waiting, .. }) if p == extra => break,
            _ => assert!(Instant::now() < deadline, "the bell was not reported"),
        }
    }
    assert_eq!(status_of(&mut script, extra), Status::Waiting);
    script.input(extra, b"\r");
    let deadline = Instant::now() + Duration::from_secs(10);
    while status_of(&mut script, extra) != Status::Idle {
        assert!(Instant::now() < deadline, "the pane did not go idle");
        std::thread::sleep(Duration::from_millis(100));
    }
    // A bell in a session no window shows: the windows there are hear of it.
    let far = script.spawn_wait_to(os::SHELL, 60, 10, "", "", "quiet").unwrap();
    script.input(far, os::BELL);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match second.wait(Duration::from_millis(200)) {
            Some(Event::Calling { session, .. }) if session == "quiet" => break,
            _ => assert!(Instant::now() < deadline, "the window did not hear of the waiting session"),
        }
    }
    script.kill(far);
    script.kill(extra);
    drop(script);

    // Ending the last shell with no client left ends the daemon.
    second.kill(pane);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match second.wait(Duration::from_millis(200)) {
            Some(Event::Exited { pane: p }) if p == pane => break,
            _ => assert!(Instant::now() < deadline, "the shell did not exit"),
        }
    }
    drop(second);
    daemon.join().unwrap().unwrap();
}

/// Wait for the windows that have left to be seen to have left.
fn until_left(script: &mut Client, session: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while script.sessions().unwrap().iter().any(|s| s.name == session && s.windows > 0) {
        assert!(Instant::now() < deadline, "the daemon never noticed the window closing");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_tab_moves_whole() {
    let pipe = os::pipe("tabs");
    let daemon = {
        let pipe = pipe.clone();
        std::thread::spawn(move || beacon_mux::daemon::run(&pipe))
    };
    let mut from = window(&pipe, beacon_mux::ATTACH_AUTO);
    assert!(from.pending_tabs.is_empty());
    let home = std::env::temp_dir().canonicalize().unwrap().display().to_string().trim_start_matches(r"\\?\").to_string();
    let a = from.spawn_wait_in(os::SHELL, 80, 24, &home, "left").unwrap();
    let b = from.spawn_wait(os::SHELL, 40, 24).unwrap();
    let mut to = window(&pipe, "work");

    // To a session a window shows: that window gets the tab in one piece,
    // with its panes as they are and what the sender said of it. A pane
    // that is not there is left out.
    from.move_tab(&[a, b, b + 100, a], "work", b"split, named, blue");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match to.wait(Duration::from_millis(200)) {
            Some(Event::AddedTab { panes, tab }) => {
                assert_eq!(panes.iter().map(|p| (p.id, p.cols, p.session.as_str(), p.label.as_str(), p.cwd.as_str())).collect::<Vec<_>>(), vec![(a, 80, "work", "left", home.as_str()), (b, 40, "work", "", "")]);
                assert_eq!(tab, b"split, named, blue");
                break;
            }
            Some(Event::Added { .. }) => panic!("the tab came a pane at a time"),
            _ => assert!(Instant::now() < deadline, "the tab did not arrive"),
        }
    }
    assert!(from.list().unwrap().is_empty(), "the sender lets go of all of it");
    assert_eq!(to.list().unwrap().iter().map(|p| p.id).collect::<Vec<_>>(), vec![a, b]);
    while let Some(event) = to.wait(Duration::from_millis(50)) {
        assert!(!matches!(event, Event::Added { .. } | Event::AddedTab { .. }), "told twice: {event:?}");
    }

    // A session's name is checked wherever one is given.
    for bad in ["+new", "+", " ", "two\nlines"] {
        let refused = from.spawn_wait_to(os::SHELL, 80, 24, "", "", bad).expect_err(bad);
        assert!(refused.to_string().contains("name"), "{bad:?}: {refused}");
        to.move_tab(&[a, b], bad, b"nowhere");
        if bad != beacon_mux::ATTACH_NEW {
            to.move_pane(a, bad); // (a pane may go to a new session)
        }
    }
    assert_eq!(to.list().unwrap().iter().map(|p| p.id).collect::<Vec<_>>(), vec![a, b], "nothing moved to a session that cannot be");
    let c = from.spawn_wait_to(os::SHELL, 80, 24, "", "", "  later ").unwrap();
    assert_eq!(to.sessions().unwrap().iter().map(|s| (s.name.as_str(), s.panes)).collect::<Vec<_>>(), vec![("1", 0), ("work", 2), ("later", 1)], "a name is kept without the space around it");

    // To a session no window shows: the tabs are kept for the window that
    // next shows it, and given to it once. One whose shells have all
    // ended by then is not.
    let d = to.spawn_wait(os::SHELL, 80, 24).unwrap();
    to.move_tab(&[d], "later", b"gone by then");
    to.move_tab(&[a, b], "later", b"kept for later");
    to.kill(d);
    let deadline = Instant::now() + Duration::from_secs(10);
    while to.sessions().unwrap().iter().find(|s| s.name == "later").map(|s| s.panes) != Some(3) {
        assert!(Instant::now() < deadline, "the shell did not end: {:?}", to.sessions());
        std::thread::sleep(Duration::from_millis(20));
    }
    let later = window(&pipe, "later");
    assert_eq!(later.pending_tabs, vec![b"kept for later".to_vec()]);
    assert_eq!(later.panes.iter().map(|p| p.id).collect::<Vec<_>>(), vec![a, b, c]);
    assert!(later.layout.is_empty(), "the tabs are not put into the layout");
    drop(later);
    until_left(&mut to, "later");
    let mut later = window(&pipe, "later");
    assert!(later.pending_tabs.is_empty(), "given once");
    assert_eq!(later.panes.len(), 3);

    // A program that reads nothing of what is typed at it holds up
    // nobody: the daemon goes on answering.
    let deaf = later.spawn_wait(os::DEAF, 80, 24).unwrap();
    for _ in 0..8 {
        later.input(deaf, &vec![b'x'; 1 << 20]);
    }
    assert_eq!(later.list().unwrap().len(), 4);
    later.input(a, b"echo still-typing\r");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !later.read_tail(a, 4).unwrap().contains("\nstill-typing") {
        assert!(Instant::now() < deadline, "the other panes are not being typed into");
        std::thread::sleep(Duration::from_millis(50));
    }

    for pane in [a, b, c, deaf] {
        later.kill(pane);
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    while !later.list().unwrap().is_empty() {
        assert!(Instant::now() < deadline, "the shells did not end");
        std::thread::sleep(Duration::from_millis(20));
    }
    drop((from, to, later));
    daemon.join().unwrap().unwrap();
}

/// Wait until a client that watches is told of a state that `fits`.
fn told(client: &Client, what: &str, fits: impl Fn(&[Shown], &[PaneInfo]) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut last = None;
    loop {
        match client.wait(Duration::from_millis(200)) {
            Some(Event::State { sessions, panes }) if fits(&sessions, &panes) => return,
            Some(event @ Event::State { .. }) => last = Some(event),
            _ => {}
        }
        assert!(Instant::now() < deadline, "never told of {what}; last: {last:?}");
    }
}

#[test]
fn a_client_that_watches_is_told_and_keeps_no_daemon_running() {
    let pipe = os::pipe("watch");
    let daemon = {
        let pipe = pipe.clone();
        std::thread::spawn(move || beacon_mux::daemon::run(&pipe))
    };
    // It comes first, and the daemon still waits for the window.
    let watcher = connect(&pipe);
    watcher.watch();
    told(&watcher, "nothing", |sessions, panes| sessions.is_empty() && panes.is_empty());

    let mut first = window(&pipe, "work");
    let pane = first.spawn_wait(os::SHELL, 60, 10).unwrap();
    let here = std::process::id();
    told(&watcher, "the window and its pane", |sessions, panes| sessions == [Shown { name: "work".into(), pids: vec![here] }] && panes.len() == 1 && panes[0].id == pane);

    // The shell knows where it is.
    first.input(pane, os::PLACE);
    let mut term = Terminal::new(60, 10).unwrap();
    first.attach(pane);
    until(&first, &mut term, pane, &format!("[{pane}:work]"));

    // What asks for attention does so with its words.
    let notes = std::env::temp_dir().join(format!("beacon-mux-watch-{}.txt", std::process::id()));
    std::fs::write(&notes, "\x1b]9;4;1;37\x07\x1b]9;Which one?\x07").unwrap();
    first.input(pane, format!("{} \"{}\"\r", os::SHOW, notes.display()).as_bytes());
    told(&watcher, "the question", |_, panes| panes.iter().any(|p| p.status == Status::Waiting && p.activity.message == "Which one?" && p.activity.progress == Some(Progress::Percent(37))));
    let _ = std::fs::remove_file(&notes);

    // Asked to, the window that shows a pane goes to it.
    let mut script = connect(&pipe);
    assert_eq!(script.focus(pane).unwrap(), [here]);
    let deadline = Instant::now() + Duration::from_secs(10);
    while first.wait(Duration::from_millis(200)) != Some(Event::Show { pane }) {
        assert!(Instant::now() < deadline, "the window was not asked");
    }
    assert!(script.focus(pane + 1).unwrap_err().to_string().contains("no pane"));

    drop(first);
    told(&watcher, "no window", |sessions, panes| sessions == [Shown { name: "work".into(), pids: vec![] }] && panes.len() == 1);
    assert!(script.focus(pane).unwrap_err().to_string().contains("no window shows session work"));

    // The last shell ends, and the daemon with it, watched or not.
    script.kill(pane);
    drop(script);
    daemon.join().unwrap().unwrap();
    drop(watcher);
}

#[test]
fn a_window_that_falls_behind_is_caught_up() {
    let pipe = os::pipe("behind");
    let daemon = {
        let pipe = pipe.clone();
        std::thread::spawn(move || beacon_mux::daemon::run(&pipe))
    };
    // More output than is kept for a window that takes none of it.
    let file = std::env::temp_dir().join(format!("beacon-mux-test-behind-{}.txt", std::process::id()));
    let mut much = String::new();
    while much.len() < 28 << 20 {
        much.push_str(&format!("{:07} the quick brown fox jumps over the lazy dog, again and again and again\n", much.len()));
    }
    much.push_str("the-end-of-it\n");
    std::fs::write(&file, much).unwrap();

    let mut watcher = window(&pipe, beacon_mux::ATTACH_AUTO);
    let pane = watcher.spawn_wait(os::SHELL, 80, 24).unwrap();
    watcher.attach(pane);
    // The window looks away, and the shell writes all of that.
    let mut script = connect(&pipe);
    script.input(pane, format!("{} \"{}\"\r", os::SHOW, file.display()).as_bytes());
    let deadline = Instant::now() + Duration::from_secs(300);
    while !script.read_tail(pane, 4).unwrap().contains("the-end-of-it\n") {
        assert!(Instant::now() < deadline, "the shell never got through it: the daemon waited for the window");
        std::thread::sleep(Duration::from_millis(100));
    }
    script.input(pane, b"echo caught-up\r");
    // Looking again, the window is given the pane as it is now, in
    // place of all it missed, and what comes after.
    let mut term = Terminal::new(80, 24).unwrap();
    let (mut replays, deadline) = (0, Instant::now() + Duration::from_secs(120));
    while !term.plain_text().unwrap().contains("\ncaught-up\n") {
        assert!(Instant::now() < deadline, "never caught up; screen:\n{}", term.plain_text().unwrap());
        match watcher.wait(Duration::from_millis(200)) {
            Some(Event::Replay { bytes, .. }) => {
                replays += 1;
                term.write(&bytes);
            }
            Some(Event::Output { bytes, .. }) => term.write(&bytes),
            Some(Event::Disconnected) => panic!("the window was let go of"),
            _ => {}
        }
    }
    assert!(replays >= 2, "the window was sent everything it missed");
    assert!(term.plain_text().unwrap().contains("the-end-of-it\n"));
    let _ = std::fs::remove_file(&file);
    script.kill(pane);
    drop(script);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match watcher.wait(Duration::from_millis(200)) {
            Some(Event::Exited { pane: p }) if p == pane => break,
            _ => assert!(Instant::now() < deadline, "the shell did not exit"),
        }
    }
    drop(watcher);
    daemon.join().unwrap().unwrap();
}

/// When the computer goes down, the shells may end before the daemon
/// does: what it had then is what comes back.
#[test]
fn shells_that_end_unasked_are_kept_for_a_while() {
    let pipe = os::pipe("unasked");
    let dir = std::env::temp_dir().join(format!("beacon-unasked-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let daemon = {
        let (pipe, dir) = (pipe.clone(), dir.clone());
        std::thread::spawn(move || beacon_mux::daemon::run_keeping(&pipe, Some(&dir)))
    };
    let kept = || std::fs::read_dir(&dir).ok().and_then(|mut all| all.next()).and_then(|file| std::fs::read_to_string(file.unwrap().path()).ok()).unwrap_or_default();
    let mut first = window(&pipe, "work");
    let req = first.spawn(os::SHELL, 80, 24);
    let pane = loop {
        match first.wait(Duration::from_secs(10)).expect("an answer to spawn") {
            Event::Spawned { req: r, pane } if r == req => break pane,
            _ => {}
        }
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    while !kept().contains("work") {
        assert!(Instant::now() < deadline, "the session was not written down");
        std::thread::sleep(Duration::from_millis(50));
    }
    first.input(pane, b"exit\r");
    while !matches!(first.wait(Duration::from_secs(10)).expect("the shell ends"), Event::Exited { .. }) {}
    let ended = Instant::now();
    drop(first);
    std::thread::sleep(Duration::from_secs(3));
    assert!(kept().contains("work"), "still there");
    // Meanwhile the daemon serves as ever.
    assert!(connect(&pipe).sessions().unwrap().is_empty());
    daemon.join().unwrap().unwrap();
    assert!(ended.elapsed() >= Duration::from_secs(9));
    assert!(!kept().contains("work"), "it was the user who ended it after all");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A client that says something and goes is heard, also while the daemon
/// has much to tell it.
#[test]
fn the_last_words_of_a_client_are_heard() {
    let pipe = os::pipe("last-words");
    let daemon = {
        let pipe = pipe.clone();
        std::thread::spawn(move || beacon_mux::daemon::run(&pipe))
    };
    let mut first = window(&pipe, "stays");
    first.spawn(os::SHELL, 80, 24);
    for n in 0..30 {
        let name = format!("s{n}");
        let mut other = window(&pipe, &name);
        other.spawn(os::SHELL, 80, 24);
        while !matches!(other.wait(Duration::from_secs(10)).expect("an answer"), Event::Spawned { .. }) {}
        drop(other);
        let script = connect(&pipe);
        script.end_session(&name);
        drop(script);
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    while first.sessions().unwrap().len() > 1 {
        assert!(Instant::now() < deadline, "left over: {:?}", first.sessions().unwrap().iter().map(|s| s.name.clone()).collect::<Vec<_>>());
        std::thread::sleep(Duration::from_millis(50));
    }
    first.end_session("stays");
    drop(first);
    daemon.join().unwrap().unwrap();
}

/// A window opened and closed again leaves nothing behind; one that was
/// used, or has a name, does.
#[test]
fn a_session_nobody_used_ends_with_its_window() {
    let pipe = os::pipe("unused");
    let daemon = {
        let pipe = pipe.clone();
        std::thread::spawn(move || beacon_mux::daemon::run(&pipe))
    };
    let mut stays = window(&pipe, "stays");
    let opened = |attach: &str, shells: usize, type_into: &[u8]| {
        let mut client = window(&pipe, attach);
        let mut last = 0;
        for _ in 0..shells {
            client.spawn(os::SHELL, 80, 24);
            last = loop {
                if let Event::Spawned { pane, .. } = client.wait(Duration::from_secs(10)).expect("an answer") {
                    break pane;
                }
            };
        }
        if !type_into.is_empty() {
            client.input(last, type_into);
        }
        client.session.clone()
    };
    let used = opened(beacon_mux::ATTACH_NEW, 1, b"a");
    let split = opened(beacon_mux::ATTACH_NEW, 2, b"");
    let unused = opened(beacon_mux::ATTACH_NEW, 1, b"");
    let answered = opened(beacon_mux::ATTACH_NEW, 1, b"\x1b[1;1R");
    opened("named", 1, b"");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let have: Vec<String> = stays.sessions().unwrap().into_iter().map(|s| s.name).collect();
        if have == ["stays", &used, &split, "named"] {
            break;
        }
        assert!(Instant::now() < deadline, "{have:?}, of which {unused} and {answered} were to go");
        std::thread::sleep(Duration::from_millis(50));
    }
    for name in [&used, &split, "named", "stays"] {
        stays.end_session(name);
    }
    drop(stays);
    daemon.join().unwrap().unwrap();
}
