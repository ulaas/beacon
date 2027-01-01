//! The session daemon: it owns the shells and their terminal state, so
//! they keep running when no window is open, and any number of clients
//! can look at and type into them.

use crate::client::Launch;
use crate::handover;
use crate::kept;
use crate::os::{self, Listener};
use crate::protocol::{ATTACH_AUTO, ATTACH_NEW, ClientMsg, MAX_FRAME, PaneId, PaneInfo, ServerMsg, SessionInfo, Shown, VERSION, read_frame, write_frame};
use beacon_pty::{Pty, SpawnOptions};
use beacon_vt::{Status, Terminal, status::{Activity, Tracker}};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant, SystemTime};
use tokio::sync::{mpsc, oneshot};

/// How long a daemon nobody has connected to waits before giving up.
const IDLE_START: Duration = Duration::from_secs(30);
/// How many reads of the shells' output, of up to 64 KiB each, may wait
/// to be taken in. With that many waiting the readers wait as well, and
/// so do the programs that write.
const EVENTS_MAX: usize = 64;
/// How much typed input may wait for a pane's program to read it. More
/// than this is dropped.
const INPUT_MAX: usize = 64 << 20;
/// How much of a pane's output may wait to be written to a client that
/// watches it. A client further behind gets no more until it is down to
/// [`LAG_LOW`], and then the pane as it is by then.
const LAG_MAX: usize = 8 << 20;
const LAG_LOW: usize = 64 << 10;
/// How much of anything may wait to be written to a client before it is
/// taken for gone.
const OUTBOX_MAX: usize = 256 << 20;
/// A pane's state is sent in pieces of this size, the text of a pane cut
/// to this much of its end, and a layout, a moved tab or the tabs kept
/// for a session refused beyond these: every message fits a frame.
const REPLAY_PART: usize = 8 << 20;
const TEXT_MAX: usize = 16 << 20;
const LAYOUT_MAX: usize = 8 << 20;
const TAB_MAX: usize = 1 << 20;
const PENDING_MAX: usize = 32;
/// How soon after one another a client that watches is told of changes.
const WATCH_EVERY: Duration = Duration::from_millis(250);
/// How long what a client said before it went may take to be read.
const LAST_WORDS: Duration = Duration::from_secs(5);
/// How often what is to outlast the daemon is looked at, and written
/// down where it changed.
const KEEP_EVERY: Duration = Duration::from_secs(1);
/// How long it is left as it was after a shell ended that nobody asked
/// to end. When the computer goes down the shells may go before the
/// daemon does, and then what is written has to be what there was.
const KEEP_AFTER: Duration = Duration::from_secs(10);
/// The longest name or directory a pane is started with.
const WORDS_MAX: usize = 4096;
/// Empties a terminal that has shown a pane before, scrollback too, so
/// that the pane's state can be written to it afresh.
const RESET: &[u8] = b"\x1bc\x1b[3J";
/// What is wrong with a session name that [`named`] refuses.
const BAD_NAME: &str = "a session's name cannot be empty, start with + or have control characters in it";

type ClientId = u64;
type SessionId = u64;

/// A named set of panes with the arrangement the last window gave them.
struct Session {
    id: SessionId,
    name: String,
    layout: Vec<u8>,
    /// Counts up each time a window leaves a session: the largest is
    /// the session most recently left.
    left: u64,
    /// When the last window left it, or when it began.
    since: SystemTime,
    /// The shells it had under an earlier daemon, until a window has
    /// started new ones in their places.
    lost: Vec<kept::Shell>,
    /// Tabs moved here while no window showed it, for the next that
    /// does: the panes of each, and the tab as its window described it.
    pending: Vec<(Vec<PaneId>, Vec<u8>)>,
}

/// The way to a pane's program: a thread of its own writes what is
/// typed, so a program that does not read holds up nothing else.
struct Input {
    typed: std::sync::mpsc::Sender<Vec<u8>>,
    /// Bytes sent that the thread has yet to write.
    unread: Arc<AtomicUsize>,
}

impl Input {
    fn new(mut writer: Box<dyn Write + Send>) -> Self {
        let (typed, rx) = std::sync::mpsc::channel::<Vec<u8>>();
        let unread = Arc::new(AtomicUsize::new(0));
        let left = unread.clone();
        std::thread::spawn(move || {
            for bytes in rx {
                let written = writer.write_all(&bytes);
                left.fetch_sub(bytes.len(), Relaxed);
                if written.is_err() {
                    break;
                }
            }
        });
        Input { typed, unread }
    }

    /// Whether the bytes were taken: not when too much is unread already.
    fn write(&self, pane: PaneId, bytes: Vec<u8>) -> bool {
        let n = bytes.len();
        if self.unread.load(Relaxed) + n > INPUT_MAX {
            eprintln!("beacon: session daemon: pane {pane} is not reading its input; {n} bytes typed into it were dropped");
            return false;
        }
        self.unread.fetch_add(n, Relaxed);
        if self.typed.send(bytes).is_err() {
            self.unread.fetch_sub(n, Relaxed); // the program closed its input
        }
        true
    }
}

/// The thread that reads a pane's output. Told to stop, it returns what
/// it read from.
struct Reading {
    stop: Arc<AtomicBool>,
    thread: std::thread::JoinHandle<Box<dyn Read + Send>>,
}

impl Reading {
    fn start(id: PaneId, mut reader: Box<dyn Read + Send>, events: mpsc::Sender<Event>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let thread = std::thread::spawn(move || {
            let mut buf = vec![0u8; 64 * 1024];
            // With the daemon behind, this waits, and then so does the
            // program: output is not piled up faster than it is taken in.
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 || events.blocking_send(Event::Output(id, buf[..n].to_vec())).is_err() {
                    break;
                }
                if stopped.load(Relaxed) {
                    return reader;
                }
            }
            if !stopped.load(Relaxed) {
                let _ = events.blocking_send(Event::Closed(id));
            }
            reader
        });
        Reading { stop, thread }
    }
}

/// Another program that is to have the shells, and who asked for it.
struct Leaving {
    client: ClientId,
    req: u32,
    force: bool,
    to: String,
    launch: Launch,
}

struct Pane {
    pty: Pty,
    reading: Option<Reading>,
    input: Input,
    /// The authoritative terminal: present whether or not anyone watches.
    term: Terminal,
    size: (u16, u16),
    watchers: Vec<ClientId>,
    /// Watchers too far behind to be sent output as it comes.
    lagging: Vec<ClientId>,
    tracker: Tracker,
    /// The status clients were last told.
    status: Status,
    /// What they were last told its programs say.
    activity: Activity,
    label: String,
    cwd: String,
    session: SessionId,
    /// When it last wrote anything.
    wrote: Instant,
    /// Something was typed into it, or something other than a window
    /// started it: it is not just there because a window was opened.
    used: bool,
}

impl Pane {
    /// What it runs and where, in a few words.
    fn running(&self) -> String {
        running(&self.label, &self.term.title().unwrap_or_default(), &self.place())
    }

    /// The directory it is in, as far as its shell says, or else the one
    /// it was started in.
    fn place(&self) -> String {
        self.term.pwd().and_then(|pwd| beacon_vt::directory_of(&pwd)).filter(|dir| !dir.is_empty()).unwrap_or_else(|| self.cwd.clone())
    }

    /// The messages that rebuild the pane in a client's terminal of the
    /// pane's size. `again` for a terminal that has shown it before,
    /// which is emptied first.
    fn replay(&self, pane: PaneId, again: bool) -> Vec<ServerMsg> {
        let mut bytes = if again { RESET.to_vec() } else { Vec::new() };
        bytes.extend(self.screen());
        let mut parts: Vec<Vec<u8>> = bytes.chunks(REPLAY_PART).map(<[u8]>::to_vec).collect();
        let last = parts.pop().unwrap_or_default();
        let (cols, rows) = self.size;
        parts.into_iter().map(|bytes| ServerMsg::ReplayPart { pane, bytes }).chain([ServerMsg::Replay { pane, cols, rows, bytes: last }]).collect()
    }

    /// What rebuilds the pane in a fresh terminal of its size.
    fn screen(&self) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend(self.term.format_state().unwrap_or_default());
        // The window title is not part of that state; send it along.
        if let Some(title) = self.term.title() {
            bytes.extend(format!("\x1b]2;{}\x07", title.replace(['\x07', '\x1b'], "")).into_bytes());
        }
        bytes
    }
}

enum Event {
    Output(PaneId, Vec<u8>),
    Closed(PaneId),
    /// A message from a client, or None when it went away.
    Client(ClientId, Option<ClientMsg>),
}

type Frame = (u8, Vec<u8>);

/// How many bytes a client has waiting to be written to it.
#[derive(Default)]
struct Waiting {
    all: AtomicUsize,
    /// Those of them that are output of the panes it watches.
    output: AtomicUsize,
}

/// The way to one client: what is put here, a task writes to it.
struct Outbox {
    frames: mpsc::UnboundedSender<(Frame, bool)>,
    waiting: Arc<Waiting>,
    /// Dropped with the rest, which ends the client's task even while
    /// it is stuck writing.
    _gone: oneshot::Sender<()>,
}

#[derive(Default)]
struct Clients {
    all: HashMap<ClientId, Outbox>,
    /// Clients found to have too much waiting, to be dropped.
    stalled: RefCell<Vec<ClientId>>,
}

impl Clients {
    /// Queue a frame for a client; `live` for a pane's output as it comes.
    /// False for a client that is gone, or is now taken for gone.
    fn push(&self, client: ClientId, frame: Frame, live: bool) -> bool {
        let Some(out) = self.all.get(&client) else { return false };
        let n = frame.1.len();
        if n > MAX_FRAME {
            // The other side would refuse it, and end the connection.
            eprintln!("beacon: session daemon: a message of type {} and {n} bytes is too long to send; it was dropped", frame.0);
            return true;
        }
        if out.waiting.all.load(Relaxed) > OUTBOX_MAX {
            self.stalled.borrow_mut().push(client);
            return false;
        }
        out.waiting.all.fetch_add(n, Relaxed);
        if live {
            out.waiting.output.fetch_add(n, Relaxed);
        }
        out.frames.send((frame, live)).is_ok()
    }

    fn send(&self, client: ClientId, msg: &ServerMsg) {
        self.push(client, msg.encode(), false);
    }

    fn everyone(&self, msg: &ServerMsg) {
        let frame = msg.encode();
        for client in self.all.keys() {
            self.push(*client, frame.clone(), false);
        }
    }

    /// Let go of the clients with too much waiting; their tasks end,
    /// and the rest follows as for any client that goes.
    fn drop_stalled(&mut self) {
        for client in self.stalled.take() {
            if self.all.remove(&client).is_some() {
                eprintln!("beacon: session daemon: client {client} takes nothing of what it is sent; it was let go");
            }
        }
    }
}

/// A session's name as a client gave it, without the space around it.
/// None for one that cannot be kept: empty, with control characters in
/// it, or starting with +, which is for asks such as `+new`.
fn named(name: &str) -> Option<&str> {
    let name = name.trim();
    (!name.is_empty() && !name.starts_with('+') && !name.chars().any(char::is_control)).then_some(name)
}

/// The end of a pane's `text`, without the blank lines after it: its
/// last `lines` lines (all of them for 0), and no more than `most`
/// bytes of those, from the start of a line.
fn text_tail(text: &str, lines: usize, most: usize) -> &str {
    let text = text.trim_end();
    let mut start = match lines {
        0 => 0,
        n => text.rmatch_indices('\n').nth(n - 1).map_or(0, |(at, _)| at + 1),
    };
    if text.len() - start > most {
        start = text.len() - most;
        while !text.is_char_boundary(start) {
            start += 1;
        }
        start += text[start..].find('\n').map_or(0, |at| at + 1);
    }
    &text[start..]
}

struct Daemon {
    panes: HashMap<PaneId, Pane>,
    clients: Clients,
    sessions: Vec<Session>,
    /// The session each window shows. Clients that are not windows are not here.
    windows: HashMap<ClientId, SessionId>,
    /// The processes of the windows, as they told them.
    pids: HashMap<ClientId, u32>,
    /// The clients that watch: when each was last told, and what.
    watching: HashMap<ClientId, Option<(Instant, Vec<u8>)>>,
    /// Whether a client other than those that watch has come and gone.
    /// One that said nothing only looked whether a daemon is there.
    served: bool,
    greeted: HashSet<ClientId>,
    /// Where clients find this daemon, for the shells to know.
    pipe: String,
    next_session: SessionId,
    leaves: u64,
    next_pane: PaneId,
    /// Lines of history a pane keeps; the last window to say so decides.
    scrollback: usize,
    events: mpsc::Sender<Event>,
    /// Where the sessions are written down, if they are to outlast it.
    file: Option<kept::File>,
    /// Panes that were asked to end, and when one last ended unasked.
    asked: HashSet<PaneId>,
    unasked: Option<Instant>,
    leaving: Option<Leaving>,
}

impl Daemon {
    fn send(&self, client: ClientId, msg: ServerMsg) {
        self.clients.send(client, &msg);
    }

    fn session_id(&self, name: &str) -> Option<SessionId> {
        self.sessions.iter().find(|s| s.name == name).map(|s| s.id)
    }

    fn session_name(&self, id: SessionId) -> String {
        self.sessions.iter().find(|s| s.id == id).map(|s| s.name.clone()).unwrap_or_default()
    }

    /// A new session: under `name`, or under the smallest number no session has.
    fn new_session(&mut self, name: Option<&str>) -> SessionId {
        let name = match name {
            Some(name) => name.to_string(),
            None => (1u32..).map(|n| n.to_string()).find(|n| self.session_id(n).is_none()).unwrap_or_default(),
        };
        let id = self.next_session;
        self.next_session += 1;
        self.sessions.push(Session { id, name, layout: Vec::new(), left: 0, since: SystemTime::now(), pending: Vec::new(), lost: Vec::new() });
        id
    }

    /// The session a window asking for `attach` gets.
    fn attach(&mut self, attach: &str) -> SessionId {
        match attach.trim() {
            ATTACH_NEW => self.new_session(None),
            // The one most recently left with no window on it now.
            ATTACH_AUTO => {
                let free = self.sessions.iter().filter(|s| !self.windows.values().any(|w| *w == s.id)).max_by_key(|s| s.left).map(|s| s.id);
                free.unwrap_or_else(|| self.new_session(None))
            }
            name => match named(name) {
                Some(name) => self.session_id(name).unwrap_or_else(|| self.new_session(Some(name))),
                // Names starting with + are kept for asks like the two above.
                None => self.new_session(None),
            },
        }
    }

    /// Where a pane goes when its client names no session and has none:
    /// the session of the newest window, else the one last left.
    fn default_session(&mut self) -> SessionId {
        let newest = self.windows.iter().max_by_key(|(client, _)| **client).map(|(_, session)| *session);
        newest.or_else(|| self.sessions.iter().max_by_key(|s| s.left).map(|s| s.id)).unwrap_or_else(|| self.new_session(None))
    }

    /// The processes of the windows that show `session`.
    fn pids_on(&self, session: SessionId) -> Vec<u32> {
        let mut pids: Vec<u32> = self.windows.iter().filter(|(_, s)| **s == session).filter_map(|(window, _)| self.pids.get(window).copied()).collect();
        pids.sort_unstable();
        pids
    }

    /// Tell the clients that watch how things are, where that is not
    /// what they were last told. One that has yet to read what it was
    /// sent is told later, and then of how things are by then.
    fn tell_watching(&mut self) {
        let now = Instant::now();
        let due: Vec<ClientId> = self
            .watching
            .iter()
            .filter(|(_, told)| told.as_ref().is_none_or(|(at, _)| now.duration_since(*at) >= WATCH_EVERY))
            .filter(|(client, _)| self.clients.all.get(client).is_some_and(|out| out.waiting.all.load(Relaxed) == 0))
            .map(|(client, _)| *client)
            .collect();
        if due.is_empty() {
            return;
        }
        let mut panes: Vec<PaneInfo> = self.panes.iter().map(|(id, p)| self.info(*id, p)).collect();
        panes.sort_by_key(|p| p.id);
        let sessions = self.sessions.iter().map(|s| Shown { name: s.name.clone(), pids: self.pids_on(s.id) }).collect();
        let frame = ServerMsg::State { sessions, panes }.encode();
        for client in due {
            let told = self.watching.get(&client).and_then(|told| told.as_ref());
            if told.is_none_or(|(_, state)| *state != frame.1) {
                self.clients.push(client, frame.clone(), false);
                self.watching.insert(client, Some((now, frame.1.clone())));
            }
        }
    }

    /// End a session the last window has left, where there is nothing in
    /// it to come back to: it was given no name, and the one shell it
    /// began with was never used.
    fn end_unused(&mut self, id: SessionId) {
        let named = self.sessions.iter().find(|s| s.id == id).is_none_or(|s| s.name.parse::<u32>().is_err() || !s.lost.is_empty() || !s.pending.is_empty());
        if named || self.windows.values().any(|w| *w == id) {
            return;
        }
        let shells: Vec<PaneId> = self.panes.iter().filter(|(_, p)| p.session == id).map(|(pane, _)| *pane).collect();
        if let [only] = shells[..]
            && let Some(p) = self.panes.get(&only).filter(|p| !p.used)
        {
            self.asked.insert(only);
            let _ = p.pty.kill();
        }
    }

    /// Begin with the sessions an earlier daemon had. Their shells keep
    /// their numbers, by which their layouts call them.
    fn bring_back(&mut self, sessions: Vec<kept::Session>) {
        for s in sessions {
            self.next_pane = s.shells.iter().map(|shell| shell.id.saturating_add(1)).max().unwrap_or(1).max(self.next_pane);
            self.leaves = self.leaves.max(s.left);
            let id = self.new_session(Some(&s.name));
            if let Some(new) = self.sessions.iter_mut().find(|new| new.id == id) {
                new.layout = s.layout.into_bytes();
                new.left = s.left;
                new.since = SystemTime::UNIX_EPOCH + Duration::from_secs(s.since.min(u32::MAX.into()));
                new.pending = s.moved.into_iter().map(|tab| (Vec::new(), tab.into_bytes())).collect();
                new.lost = s.shells;
            }
        }
    }

    /// The sessions as they are to be found after the daemon is gone.
    fn kept(&self) -> kept::Kept {
        let text = |bytes: &[u8]| String::from_utf8(bytes.to_vec()).unwrap_or_default();
        let sessions = self.sessions.iter().map(|s| {
            let shown = self.windows.values().any(|w| *w == s.id);
            let mut shells: Vec<kept::Shell> = self.panes.iter().filter(|(_, p)| p.session == s.id).map(|(id, p)| kept::Shell { id: *id, label: p.label.clone(), cwd: p.place() }).collect();
            shells.extend(s.lost.iter().cloned());
            shells.sort_by_key(|shell| shell.id);
            kept::Session {
                name: s.name.clone(),
                layout: text(&s.layout),
                moved: s.pending.iter().map(|(_, tab)| text(tab)).collect(),
                // One on show is the first to come back.
                left: if shown { self.leaves + 1 } else { s.left },
                since: if shown { 0 } else { s.since.duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs()) },
                shells,
            }
        });
        kept::Kept { sessions: sessions.filter(|s| !s.shells.is_empty()).collect() }
    }

    /// Write down what is to outlast the daemon. False when it is not
    /// the time yet: shells have just ended that nobody asked to.
    fn keep(&mut self) -> bool {
        if self.file.is_none() {
            return true;
        }
        if self.unasked.is_some_and(|at| at.elapsed() < KEEP_AFTER) {
            return false;
        }
        let kept = self.kept();
        if let Some(file) = &mut self.file {
            file.write(&kept);
        }
        true
    }

    /// Forget sessions with no panes that no window shows.
    fn prune(&mut self) {
        let (panes, windows) = (&self.panes, &self.windows);
        self.sessions.retain(|s| !s.lost.is_empty() || panes.values().any(|p| p.session == s.id) || windows.values().any(|w| *w == s.id));
    }

    fn session_list(&self) -> Vec<SessionInfo> {
        self.sessions
            .iter()
            .map(|s| {
                let panes = self.panes.values().filter(|p| p.session == s.id);
                let mut oldest: Vec<(&PaneId, &Pane)> = self.panes.iter().filter(|(_, p)| p.session == s.id).collect();
                oldest.sort_by_key(|(id, _)| **id);
                let shells: Vec<String> = oldest.iter().map(|(_, p)| p.running()).chain(s.lost.iter().map(|gone| running(&gone.label, "", &gone.cwd))).collect();
                let screen = oldest.iter().max_by_key(|(_, p)| p.wrote).map(|(_, p)| last_lines(&p.term.plain_text().unwrap_or_default(), 8)).unwrap_or_default();
                SessionInfo {
                    name: s.name.clone(),
                    panes: panes.clone().count() as u32,
                    windows: self.windows.values().filter(|w| **w == s.id).count() as u32,
                    status: panes.map(|p| p.status).max_by_key(|status| *status as u8).unwrap_or(Status::Idle),
                    about: about(shells.iter().cloned()),
                    idle: s.since.elapsed().unwrap_or_default().as_secs().min(u32::MAX as u64) as u32,
                    shells: shells.into_iter().filter(|s| !s.is_empty()).take(12).collect(),
                    screen,
                    pids: self.pids_on(s.id),
                    lost: s.lost.len() as u32,
                }
            })
            .collect()
    }

    fn spawn(&mut self, cols: u16, rows: u16, command: &str, cwd: String, label: String, session: SessionId) -> io::Result<PaneId> {
        let (cols, rows) = (cols.max(2), rows.max(1));
        let id = self.next_pane;
        let mut pty = Pty::spawn(&SpawnOptions {
            command_line: command.into(),
            cwd: (!cwd.is_empty()).then(|| cwd.clone().into()),
            env: vec![
                ("TERM".into(), "xterm-256color".into()),
                ("COLORTERM".into(), "truecolor".into()),
                // For a script to say which pane it is in, and to reach
                // the daemon that has it: see `beacon ctl`.
                ("BEACON_PANE".into(), id.to_string()),
                ("BEACON_SESSION".into(), self.session_name(session)),
                ("BEACON_PIPE".into(), self.pipe.clone()),
            ],
            cols,
            rows,
        })?;
        let reader = pty.take_reader().ok_or_else(|| io::Error::other("no pty reader"))?;
        let input = Input::new(pty.take_writer().ok_or_else(|| io::Error::other("no pty writer"))?);
        let mut term = Terminal::new(cols, rows).map_err(io::Error::other)?;
        term.set_scrollback(self.scrollback);
        self.next_pane += 1;
        let reading = Some(Reading::start(id, reader, self.events.clone()));
        self.panes.insert(id, Pane { pty, reading, input, term, size: (cols, rows), watchers: Vec::new(), lagging: Vec::new(), tracker: Tracker::new(), status: Status::Idle, activity: Activity::default(), label, cwd, session, wrote: Instant::now(), used: false });
        Ok(id)
    }

    /// Tell every client about panes whose status changed.
    fn sync_status(&mut self) {
        let now = Instant::now();
        for (id, p) in &mut self.panes {
            let status = p.tracker.status(now);
            let changed = status != p.status;
            if changed || *p.tracker.activity() != p.activity {
                p.status = status;
                p.activity = p.tracker.activity().clone();
                self.clients.everyone(&ServerMsg::Status { pane: *id, status, activity: p.activity.clone() });
                // Nobody is looking at a session no window shows: the
                // windows there are hear that it wants the user.
                if changed && status == Status::Waiting && !self.windows.values().any(|s| *s == p.session) {
                    let session = self.sessions.iter().find(|s| s.id == p.session).map(|s| s.name.clone()).unwrap_or_default();
                    let calling = ServerMsg::Calling { session, what: p.running() };
                    for window in self.windows.keys() {
                        self.clients.send(*window, &calling);
                    }
                }
            }
        }
    }

    /// The panes a client sees: those of its session if it is a window,
    /// all of them otherwise.
    fn list(&self, client: ClientId) -> Vec<PaneInfo> {
        let only = self.windows.get(&client);
        let mut panes: Vec<PaneInfo> = self.panes.iter().filter(|(_, p)| only.is_none_or(|s| *s == p.session)).map(|(id, p)| self.info(*id, p)).collect();
        panes.sort_by_key(|p| p.id);
        panes
    }

    fn info(&self, id: PaneId, p: &Pane) -> PaneInfo {
        PaneInfo { id, cols: p.size.0, rows: p.size.1, title: p.term.title().unwrap_or_default(), status: p.status, label: p.label.clone(), cwd: p.cwd.clone(), session: self.session_name(p.session), activity: p.activity.clone(), about: p.running() }
    }

    /// The windows showing `session`, but for `client`.
    fn others_on(&self, session: SessionId, client: ClientId) -> Vec<ClientId> {
        self.windows.iter().filter(|(window, s)| **window != client && **s == session).map(|(window, _)| *window).collect()
    }

    /// Give the watchers that fell behind and have caught up the panes
    /// as they are now, and their output from here on.
    fn catch_up(&mut self) {
        for (id, p) in self.panes.iter_mut().filter(|(_, p)| !p.lagging.is_empty()) {
            let clients = &self.clients;
            let (ready, behind): (Vec<ClientId>, Vec<ClientId>) = p.lagging.iter().partition(|c| clients.all.get(c).is_none_or(|out| out.waiting.output.load(Relaxed) <= LAG_LOW));
            p.lagging = behind;
            for client in ready.into_iter().filter(|c| clients.all.contains_key(c)) {
                p.watchers.push(client);
                for msg in p.replay(*id, true) {
                    clients.send(client, &msg);
                }
            }
        }
    }

    fn handle(&mut self, client: ClientId, msg: ClientMsg) {
        match msg {
            ClientMsg::Hello { attach, .. } => {
                self.greeted.insert(client);
                let (mut name, mut layout, mut pending_tabs, mut lost) = (String::new(), Vec::new(), Vec::new(), Vec::new());
                if !attach.is_empty() {
                    // A session is shown by one window: asking for one
                    // that is on show brings its window forward instead.
                    if let Some(taken) = self.session_id(attach.trim()).filter(|id| !attach.starts_with('+') && self.windows.values().any(|w| w == id)) {
                        for (window, _) in self.windows.iter().filter(|(_, s)| **s == taken) {
                            self.send(*window, ServerMsg::Raise);
                        }
                        return self.send(client, ServerMsg::Taken { session: attach.trim().to_string() });
                    }
                    let id = self.attach(&attach);
                    self.windows.insert(client, id);
                    let panes = &self.panes;
                    if let Some(s) = self.sessions.iter_mut().find(|s| s.id == id) {
                        (name, layout) = (s.name.clone(), s.layout.clone());
                        lost = s.lost.iter().map(|gone| PaneInfo { id: gone.id, label: gone.label.clone(), cwd: gone.cwd.clone(), session: s.name.clone(), about: running(&gone.label, "", &gone.cwd), ..Default::default() }).collect();
                        // (A tab moved before the daemon was started names shells that are lost, if any.)
                        let gone = !s.lost.is_empty();
                        // The tabs moved here with nobody looking, given once: those with a shell still here.
                        pending_tabs = std::mem::take(&mut s.pending).into_iter().filter(|(of, _)| (gone && of.is_empty()) || of.iter().any(|pane| panes.get(pane).is_some_and(|p| p.session == id))).map(|(_, tab)| tab).collect();
                    }
                }
                self.send(client, ServerMsg::Hello { version: VERSION, session: name, layout, pending_tabs, lost, panes: self.list(client) });
            }
            ClientMsg::List { req } => self.send(client, ServerMsg::Panes { req, panes: self.list(client) }),
            ClientMsg::Sessions { req } => self.send(client, ServerMsg::Sessions { req, sessions: self.session_list() }),
            ClientMsg::RenameSession { req, name, to } => {
                let answer = match (self.session_id(&name), named(&to).map(str::to_string)) {
                    (None, _) => ServerMsg::Error { req, message: format!("there is no session {name}") },
                    (Some(_), None) => ServerMsg::Error { req, message: BAD_NAME.into() },
                    (Some(id), Some(to)) if self.session_id(&to).is_some_and(|other| other != id) => ServerMsg::Error { req, message: format!("there is already a session {to}") },
                    (Some(id), Some(to)) => {
                        if let Some(s) = self.sessions.iter_mut().find(|s| s.id == id) {
                            s.name = to.clone();
                        }
                        // The windows showing it learn their new name.
                        for (window, _) in self.windows.iter().filter(|(_, s)| **s == id) {
                            self.send(*window, ServerMsg::Renamed { name: to.clone() });
                        }
                        ServerMsg::Sessions { req, sessions: self.session_list() }
                    }
                };
                self.send(client, answer);
            }
            ClientMsg::EndSession { name } => {
                if let Some(id) = self.session_id(&name) {
                    for (pane, p) in self.panes.iter().filter(|(_, p)| p.session == id) {
                        self.asked.insert(*pane);
                        let _ = p.pty.kill();
                    }
                    if let Some(s) = self.sessions.iter_mut().find(|s| s.id == id) {
                        s.lost.clear();
                    }
                    self.prune();
                }
            }
            ClientMsg::Window { pid } => {
                if self.windows.contains_key(&client) {
                    self.pids.insert(client, pid);
                }
            }
            ClientMsg::Watch => {
                self.watching.insert(client, None);
            }
            ClientMsg::Focus { req, pane } => {
                let answer = match self.panes.get(&pane).map(|p| p.session) {
                    None => ServerMsg::Error { req, message: format!("there is no pane {pane}") },
                    Some(session) => match self.others_on(session, client) {
                        windows if windows.is_empty() => ServerMsg::Error { req, message: format!("no window shows session {}, which has pane {pane}", self.session_name(session)) },
                        windows => {
                            for window in windows {
                                self.send(window, ServerMsg::Show { pane });
                            }
                            ServerMsg::Focused { req, pids: self.pids_on(session) }
                        }
                    },
                };
                self.send(client, answer);
            }
            ClientMsg::HandOver { req, force, to, program, args } => {
                self.leaving = Some(Leaving { client, req, force, to, launch: Launch { program: program.into(), args } });
            }
            ClientMsg::Scrollback { lines } => {
                self.scrollback = lines as usize;
                for pane in self.panes.values_mut() {
                    pane.term.set_scrollback(lines as usize);
                }
            }
            ClientMsg::Read { req, pane, lines } => {
                let answer = match self.panes.get(&pane) {
                    Some(p) => ServerMsg::Text { req, text: text_tail(&p.term.plain_text().unwrap_or_default(), lines as usize, TEXT_MAX).to_string() },
                    None => ServerMsg::Error { req, message: format!("there is no pane {pane}") },
                };
                self.send(client, answer);
            }
            ClientMsg::Spawn { req, cols, rows, command, cwd, label, session } => {
                if label.len() > WORDS_MAX || cwd.len() > WORDS_MAX {
                    return self.send(client, ServerMsg::Error { req, message: "the name or the directory is too long".into() });
                }
                let session = match (session.as_str(), self.windows.get(&client)) {
                    ("", Some(own)) => *own,
                    ("", None) => self.default_session(),
                    (name, _) => match named(name) {
                        Some(name) => self.session_id(name).unwrap_or_else(|| self.new_session(Some(name))),
                        None => return self.send(client, ServerMsg::Error { req, message: BAD_NAME.into() }),
                    },
                };
                let answer = match self.spawn(cols, rows, &command, cwd.clone(), label.clone(), session) {
                    Ok(pane) => {
                        let window = self.windows.contains_key(&client);
                        if let Some(p) = self.panes.get_mut(&pane) {
                            p.used = !window || !label.is_empty();
                        }
                        // The other windows on its session hear of it, and show it.
                        let size = self.panes[&pane].size;
                        for other in self.others_on(session, client) {
                            self.send(other, ServerMsg::Added { pane, cols: size.0, rows: size.1, label: label.clone(), cwd: cwd.clone() });
                        }
                        ServerMsg::Spawned { req, pane }
                    }
                    Err(e) => {
                        self.prune(); // a session made for it has nothing in it
                        ServerMsg::Error { req, message: e.to_string() }
                    }
                };
                self.send(client, answer);
            }
            ClientMsg::Attach { pane } => {
                let Some(p) = self.panes.get_mut(&pane) else { return self.send(client, ServerMsg::Exited { pane }) };
                p.lagging.retain(|c| *c != client);
                if !p.watchers.contains(&client) {
                    p.watchers.push(client);
                }
                for msg in p.replay(pane, false) {
                    self.clients.send(client, &msg);
                }
            }
            ClientMsg::Input { pane, bytes } => {
                if let Some(p) = self.panes.get_mut(&pane) {
                    p.tracker.input(&bytes, Instant::now());
                    // (What a terminal answers by itself begins with an escape.)
                    p.used |= !bytes.starts_with(b"\x1b");
                    p.input.write(pane, bytes);
                }
            }
            ClientMsg::Resize { pane, cols, rows, cell_w, cell_h } => {
                if let Some(p) = self.panes.get_mut(&pane) {
                    let size = (cols.max(2), rows.max(1));
                    if size != p.size {
                        p.size = size;
                        let _ = p.pty.resize(size.0, size.1);
                    }
                    let _ = p.term.resize(size.0, size.1, cell_w.into(), cell_h.into());
                }
            }
            ClientMsg::Kill { pane } => {
                if let Some(p) = self.panes.get(&pane) {
                    self.asked.insert(pane);
                    let _ = p.pty.kill();
                }
            }
            ClientMsg::Move { pane, session } => {
                let Some(from) = self.panes.get(&pane).map(|p| p.session) else { return };
                let to = match named(&session) {
                    Some(name) => self.session_id(name).unwrap_or_else(|| self.new_session(Some(name))),
                    None if session.trim() == ATTACH_NEW => self.new_session(None),
                    None => return,
                };
                if from == to {
                    return; // it is there already
                }
                // A window that did not ask for this lets go of the pane too.
                let mut left = self.others_on(from, client);
                for window in &left {
                    self.clients.send(*window, &ServerMsg::Left { pane });
                }
                left.push(client);
                let Some(p) = self.panes.get_mut(&pane) else { return };
                p.session = to;
                p.watchers.retain(|c| !left.contains(c));
                p.lagging.retain(|c| !left.contains(c));
                p.watchers.retain(|c| *c != client);
                p.lagging.retain(|c| *c != client);
                let added = ServerMsg::Added { pane, cols: p.size.0, rows: p.size.1, label: p.label.clone(), cwd: p.cwd.clone() };
                // A window showing where it went gets it as a tab.
                for window in self.others_on(to, client) {
                    self.clients.send(window, &added);
                }
                self.prune(); // where it came from may have nothing left
            }
            ClientMsg::MoveTab { panes, session, tab } => {
                let mut moved: Vec<PaneId> = Vec::new();
                for pane in panes {
                    if self.panes.contains_key(&pane) && !moved.contains(&pane) {
                        moved.push(pane);
                    }
                }
                let Some(name) = named(&session).filter(|_| !moved.is_empty()) else { return };
                let to = self.session_id(name).unwrap_or_else(|| self.new_session(Some(name)));
                if self.windows.get(&client) == Some(&to) {
                    return; // it is there already
                }
                // All of them before anyone is told: nobody sees half a tab.
                for pane in &moved {
                    if let Some(p) = self.panes.get_mut(pane) {
                        p.session = to;
                        p.watchers.retain(|c| *c != client);
                        p.lagging.retain(|c| *c != client);
                    }
                }
                // A tab too long to pass on arrives as its panes alone.
                let tab = if tab.len() > TAB_MAX { Vec::new() } else { tab };
                let windows = self.others_on(to, client);
                if windows.is_empty() {
                    // Nobody is looking: the next window on it is given the tab.
                    if let Some(s) = self.sessions.iter_mut().find(|s| s.id == to) {
                        s.pending.push((moved, tab));
                        let extra = s.pending.len().saturating_sub(PENDING_MAX);
                        s.pending.drain(..extra);
                    }
                } else {
                    let added = ServerMsg::AddedTab { panes: moved.iter().filter_map(|pane| self.panes.get(pane).map(|p| self.info(*pane, p))).collect(), tab };
                    for window in windows {
                        self.clients.send(window, &added);
                    }
                }
                self.prune();
            }
            ClientMsg::SetLayout(bytes) => {
                let own = self.windows.get(&client).copied();
                if let Some(s) = self.sessions.iter_mut().find(|s| Some(s.id) == own).filter(|_| bytes.len() <= LAYOUT_MAX) {
                    s.layout = bytes;
                    // The window has put new shells where they were.
                    s.lost.clear();
                }
            }
        }
    }

    fn event(&mut self, event: Event) {
        match event {
            Event::Output(id, bytes) => {
                let Some(p) = self.panes.get_mut(&id) else { return };
                p.term.write(&bytes);
                p.wrote = Instant::now();
                p.tracker.output(&bytes, Instant::now());
                if p.watchers.is_empty() {
                    return;
                }
                let (clients, frame) = (&self.clients, ServerMsg::Output { pane: id, bytes }.encode());
                // A watcher with much unsent is not sent more to pile up:
                // it is given the pane afresh once it has caught up.
                let (keeping_up, behind): (Vec<ClientId>, Vec<ClientId>) = p.watchers.iter().partition(|c| clients.all.get(c).is_none_or(|out| out.waiting.output.load(Relaxed) <= LAG_MAX));
                p.lagging.extend(behind);
                p.watchers = keeping_up.into_iter().filter(|c| clients.push(*c, frame.clone(), true)).collect();
            }
            Event::Closed(id) => {
                if self.panes.remove(&id).is_some() {
                    if !self.asked.remove(&id) {
                        self.unasked = Some(Instant::now());
                    }
                    // Everyone hears about it, so no client keeps a dead pane in its layout.
                    self.clients.everyone(&ServerMsg::Exited { pane: id });
                }
                self.prune();
            }
            Event::Client(id, Some(msg)) => self.handle(id, msg),
            Event::Client(id, None) => {
                self.clients.all.remove(&id);
                self.pids.remove(&id);
                let greeted = self.greeted.remove(&id);
                self.served |= self.watching.remove(&id).is_none() && greeted;
                for p in self.panes.values_mut() {
                    p.watchers.retain(|c| *c != id);
                    p.lagging.retain(|c| *c != id);
                }
                // The session a window leaves is the first to come back.
                if let Some(session) = self.windows.remove(&id) {
                    self.leaves += 1;
                    if let Some(s) = self.sessions.iter_mut().find(|s| s.id == session) {
                        s.left = self.leaves;
                        s.since = SystemTime::now();
                    }
                    self.end_unused(session);
                }
                self.prune();
            }
        }
    }
}

/// Stop reading what the shells write, with all that was read taken in.
/// False if that could not be done; some are then still read.
async fn stop_reading(d: &mut Daemon, inbox: &mut mpsc::Receiver<Event>) -> bool {
    let began = Instant::now();
    loop {
        while let Ok(event) = inbox.try_recv() {
            d.event(event);
        }
        let mut going = false;
        for p in d.panes.values_mut() {
            if let Some(reading) = p.reading.as_ref().filter(|reading| !reading.thread.is_finished()) {
                reading.stop.store(true, Relaxed);
                p.pty.interrupt(&reading.thread);
                going = true;
            }
        }
        if !going {
            break;
        }
        if began.elapsed() > Duration::from_secs(5) {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    while let Ok(event) = inbox.try_recv() {
        d.event(event);
    }
    true
}

/// Read on where [`stop_reading`] stopped.
fn read_on(d: &mut Daemon) {
    for (id, p) in &mut d.panes {
        // One that is still at it only has to forget that it was to stop.
        if let Some(reading) = p.reading.take_if(|reading| reading.thread.is_finished()) {
            match reading.thread.join().map_err(|_| io::Error::other("its reader failed")).and_then(|reader| p.pty.read_on(reader)) {
                Ok(reader) => p.reading = Some(Reading::start(*id, reader, d.events.clone())),
                Err(e) => eprintln!("beacon: session daemon: pane {id} can no longer be read: {e}"),
            }
        } else if let Some(reading) = &p.reading {
            reading.stop.store(false, Relaxed);
        }
    }
}

/// Give every shell to another program: see [`crate::handover`]. Returns
/// only when that failed, with everything as it was.
async fn hand_over(d: &mut Daemon, inbox: &mut mpsc::Receiver<Event>, to: &Leaving) -> io::Error {
    if !to.force && !d.windows.is_empty() {
        return io::Error::other("windows show its sessions");
    }
    if to.to != d.pipe && os::listening(&to.to) {
        return io::Error::other("another session daemon is there already");
    }
    // Every terminal has to be one that can be given away, before any is.
    if let Err(e) = d.panes.values().try_for_each(|p| p.pty.handles().map(drop)).and_then(|()| handover::able(&to.launch)) {
        return e;
    }
    let moving = ServerMsg::Moving { to: to.to.clone() };
    for window in d.windows.keys() {
        d.clients.send(*window, &moving);
    }
    // (For that to be written, and for what was typed to get where it goes.)
    tokio::time::sleep(Duration::from_millis(50)).await;
    let typed = Instant::now();
    while d.panes.values().any(|p| p.input.unread.load(Relaxed) > 0) && typed.elapsed() < Duration::from_secs(1) {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let passed = if stop_reading(d, inbox).await { d.pass(&to.launch) } else { Err(io::Error::other("the shells' output could not be held")) };
    match passed {
        // The handles are not closed one by one, which would end the
        // shells, but with the process.
        Ok(()) => std::process::exit(0),
        Err(e) => {
            for p in d.panes.values() {
                let _ = p.pty.inherit(false);
            }
            read_on(d);
            e
        }
    }
}

impl Daemon {
    /// Start the program of `launch` with all there is here.
    fn pass(&mut self, launch: &Launch) -> io::Result<()> {
        let text = |bytes: &[u8]| String::from_utf8(bytes.to_vec()).unwrap_or_default();
        let kept = self.kept();
        // (For what a session shown by a window counts as having been left.)
        let left = |s: &Session| kept.sessions.iter().find(|k| k.name == s.name).map_or(s.left, |k| k.left);
        let mut state = handover::State { format: handover::FORMAT, pipe: self.pipe.clone(), file: self.file.as_ref().map(|file| file.path().to_string_lossy().into_owned()), next_pane: self.next_pane, leaves: self.leaves, scrollback: self.scrollback, ..Default::default() };
        state.sessions = self
            .sessions
            .iter()
            .map(|s| handover::Session { name: s.name.clone(), layout: text(&s.layout), pending: s.pending.iter().map(|(panes, tab)| (panes.clone(), text(tab))).collect(), left: left(s), since: s.since.duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs()), lost: s.lost.clone() })
            .collect();
        let mut screens = Vec::new();
        for (id, p) in &self.panes {
            let (screen, (marks, running, attention)) = (p.screen(), p.tracker.found());
            let mut pane = handover::Pane { id: *id, session: self.session_name(p.session), label: p.label.clone(), cwd: p.cwd.clone(), cols: p.size.0, rows: p.size.1, handles: p.pty.handles()?, marks, running, attention, bytes: screen.len(), ..Default::default() };
            pane.said(p.tracker.activity());
            state.panes.push(pane);
            screens.push(screen);
        }
        let bytes = handover::encode(&state, &screens)?;
        self.panes.values().try_for_each(|p| p.pty.inherit(true))?;
        handover::pass(launch, &bytes)
    }

    /// Begin with what an earlier daemon gave.
    fn take_over(&mut self, state: handover::State, screens: Vec<Vec<u8>>) -> io::Result<()> {
        (self.next_pane, self.leaves, self.scrollback, self.served) = (state.next_pane.max(1), state.leaves, state.scrollback, true);
        for s in state.sessions {
            let id = self.new_session(Some(&s.name));
            if let Some(new) = self.sessions.iter_mut().find(|new| new.id == id) {
                new.layout = s.layout.into_bytes();
                (new.left, new.lost) = (s.left, s.lost);
                new.since = SystemTime::UNIX_EPOCH + Duration::from_secs(s.since.min(u32::MAX.into()));
                new.pending = s.pending.into_iter().map(|(panes, tab)| (panes, tab.into_bytes())).collect();
            }
        }
        for (p, screen) in state.panes.into_iter().zip(screens) {
            let activity = p.activity();
            // SAFETY: they are what the earlier daemon had of this terminal,
            // and this process was started by it to have them.
            let mut pty = unsafe { Pty::from_handles(&p.handles)? };
            let (reader, writer) = (pty.take_reader().ok_or_else(|| io::Error::other("no pty reader"))?, pty.take_writer().ok_or_else(|| io::Error::other("no pty writer"))?);
            let (cols, rows) = (p.cols.max(2), p.rows.max(1));
            let mut term = Terminal::new(cols, rows).map_err(io::Error::other)?;
            term.set_scrollback(self.scrollback);
            term.write(&screen);
            let session = self.session_id(&p.session).unwrap_or_else(|| self.new_session(Some(&p.session)));
            let reading = Some(Reading::start(p.id, reader, self.events.clone()));
            let tracker = Tracker::going_on((p.marks, p.running, p.attention), activity.clone());
            self.next_pane = self.next_pane.max(p.id + 1);
            self.panes.insert(p.id, Pane { pty, reading, input: Input::new(writer), term, size: (cols, rows), watchers: Vec::new(), lagging: Vec::new(), tracker, status: Status::Idle, activity, label: p.label, cwd: p.cwd, session, wrote: Instant::now(), used: true });
        }
        Ok(())
    }
}

/// What a shell is running and where, in a few words: an agent's name
/// or else the program's title, and the last part of its directory.
fn running(label: &str, title: &str, dir: &str) -> String {
    let last = |path: &str| path.trim_end_matches(['\\', '/']).rsplit(['\\', '/']).next().unwrap_or_default().to_string();
    // Titles such as C:\WINDOWS\system32\cmd.exe, and ones that are the directory itself.
    let what = if !label.is_empty() { label.to_string() } else { last(title) };
    let place = last(dir);
    match (what.is_empty() || what == place, place.is_empty()) {
        (true, true) => String::new(),
        (true, false) => place,
        (false, true) => what,
        (false, false) => format!("{what} in {place}"),
    }
}

/// The last `most` lines of `text` that have anything on them, each cut
/// to what a small preview can show.
fn last_lines(text: &str, most: usize) -> String {
    let mut lines: Vec<String> = text.lines().rev().map(str::trim_end).filter(|l| !l.is_empty()).take(most).map(|l| l.chars().take(160).collect()).collect();
    lines.reverse();
    lines.join("\n")
}

/// A session's shells in a line: the first three that differ, and how
/// many more there are.
fn about(shells: impl Iterator<Item = String>) -> String {
    let mut all: Vec<String> = Vec::new();
    for shell in shells.filter(|s| !s.is_empty()) {
        if !all.contains(&shell) {
            all.push(shell);
        }
    }
    let more = all.len().saturating_sub(3);
    all.truncate(3);
    let mut line = all.join(", ");
    if more > 0 {
        line.push_str(&format!(" and {more} more"));
    }
    line
}

/// Serve clients on the pipe `pipe` until there is nothing left to
/// serve: no shells, and no clients but those that only watch. Fails at once if another daemon
/// already owns the pipe. With `keep`, a directory, the sessions are
/// written down there, and those an earlier daemon wrote come back.
pub async fn serve(pipe: &str, keep: Option<&Path>) -> io::Result<()> {
    serve_from(pipe, keep, None).await
}

type Given = (handover::State, Vec<Vec<u8>>);

async fn serve_from(pipe: &str, keep: Option<&Path>, given: Option<Given>) -> io::Result<()> {
    let bound = if given.is_none() { Some(Listener::bind(pipe)?) } else { None };
    let (events, mut inbox) = mpsc::channel(EVENTS_MAX);
    let mut d = Daemon { panes: HashMap::new(), clients: Clients::default(), sessions: Vec::new(), windows: HashMap::new(), pids: HashMap::new(), watching: HashMap::new(), served: false, greeted: HashSet::new(), pipe: pipe.to_string(), next_session: 1, leaves: 0, next_pane: 1, scrollback: 10_000, events: events.clone(), file: None, asked: HashSet::new(), unasked: None, leaving: None };
    let resumed = given.is_some();
    let was = given.as_ref().and_then(|(state, _)| state.file.clone());
    let heard_at = given.as_ref().map(|(state, _)| state.pipe.clone()).filter(|there| there != pipe);
    let mut server = match (bound, given) {
        (Some(server), _) => server,
        (None, Some((state, screens))) => {
            // From here on an error must not close the terminals, which
            // are still the earlier daemon's too: the process ends at once.
            let gave_up = |e: io::Error| -> ! {
                eprintln!("beacon: session daemon: {e}");
                std::process::exit(1)
            };
            if let Err(e) = d.take_over(state, screens) {
                gave_up(e);
            }
            let mut out = io::stdout();
            let _ = out.write_all(handover::HAVE_IT).and_then(|()| out.flush());
            // The pipe is free when that one has gone.
            let began = Instant::now();
            loop {
                match Listener::bind(pipe) {
                    Ok(server) => break server,
                    Err(e) if began.elapsed() > Duration::from_secs(15) => gave_up(e),
                    Err(_) => tokio::time::sleep(Duration::from_millis(10)).await,
                }
            }
        }
        (None, None) => unreachable!("there is a pipe or there are shells"),
    };
    // Nobody is at the earlier one's socket any more.
    if cfg!(unix)
        && let Some(there) = heard_at.filter(|there| !os::listening(there))
    {
        let _ = std::fs::remove_file(there);
    }
    // (Only once the pipe is this daemon's: another's file is not to be read.)
    if let Some(dir) = keep {
        let (file, sessions) = kept::File::open(dir, VERSION, |version| os::listening(&os::pipe_of(version)));
        // What the earlier daemon wrote down is here as it is.
        if let Some(was) = was.filter(|was| Path::new(was) != file.path()) {
            let _ = std::fs::remove_file(was);
        }
        d.file = Some(file);
        if !resumed {
            d.bring_back(sessions);
        }
    }
    let mut kept_at = Instant::now();
    let mut next_client = 1u64;
    let (started, mut accept_from) = (Instant::now(), Instant::now());
    // A pseudo-terminal does not always close its output when the shell
    // exits (ConPTY never does; elsewhere a program left running keeps it
    // open), so watch the children and close theirs; the readers then finish.
    let mut tick = tokio::time::interval(Duration::from_millis(100));

    loop {
        tokio::select! {
            _ = tick.tick() => {
                for p in d.panes.values_mut() {
                    if matches!(p.pty.try_wait(), Ok(Some(_))) {
                        p.pty.close();
                    }
                }
                d.sync_status(); // busy panes go idle as time passes
                d.catch_up();
                d.tell_watching();
                if kept_at.elapsed() >= KEEP_EVERY {
                    kept_at = Instant::now();
                    d.keep();
                }
            }
            // After a connection that failed, the next is taken a moment later.
            connected = server.accept(), if Instant::now() >= accept_from => {
                let stream = match connected {
                    Ok(stream) => stream,
                    // One that could not be taken is not the end of the shells.
                    Err(e) => {
                        eprintln!("beacon: session daemon: a connection could not be taken: {e}");
                        accept_from = Instant::now() + Duration::from_millis(50);
                        continue;
                    }
                };
                let (mut r, mut w) = tokio::io::split(stream);
                let id = next_client;
                next_client += 1;
                let (frames, mut outbox) = mpsc::unbounded_channel::<(Frame, bool)>();
                let (gone, let_go) = oneshot::channel::<()>();
                let waiting = Arc::new(Waiting::default());
                d.clients.all.insert(id, Outbox { frames, waiting: waiting.clone(), _gone: gone });
                let events = events.clone();
                tokio::spawn(async move {
                    let writer = async {
                        while let Some((frame, live)) = outbox.recv().await {
                            let n = frame.1.len();
                            let written = write_frame(&mut w, frame).await;
                            waiting.all.fetch_sub(n, Relaxed);
                            if live {
                                waiting.output.fetch_sub(n, Relaxed);
                            }
                            if written.is_err() {
                                break;
                            }
                        }
                    };
                    let reader = async {
                        while let Ok((ty, payload)) = read_frame(&mut r).await {
                            let Ok(msg) = ClientMsg::decode(ty, &payload) else { break };
                            if events.send(Event::Client(id, Some(msg))).await.is_err() {
                                break;
                            }
                        }
                    };
                    // The client going or being let go of ends the
                    // connection. One that takes nothing more has gone, but
                    // may have said something first, which is still read.
                    let mut reader = std::pin::pin!(reader);
                    let both = async {
                        tokio::select! {
                            _ = writer => { let _ = tokio::time::timeout(LAST_WORDS, reader).await; }
                            _ = &mut reader => {}
                        }
                    };
                    tokio::select! {
                        _ = both => {}
                        _ = let_go => {}
                    }
                    let _ = events.send(Event::Client(id, None)).await;
                });
            }
            Some(event) = inbox.recv() => {
                d.event(event);
                d.sync_status();
                if let Some(to) = d.leaving.take() {
                    let e = hand_over(&mut d, &mut inbox, &to).await;
                    eprintln!("beacon: session daemon: the shells were not given to {}: {e}", to.launch.program.display());
                    d.send(to.client, ServerMsg::Error { req: to.req, message: e.to_string() });
                }
            }
        }
        d.clients.drop_stalled();
        if d.panes.is_empty() && d.clients.all.keys().all(|c| d.watching.contains_key(c)) && (d.served || started.elapsed() > IDLE_START) && d.keep() {
            return Ok(());
        }
    }
}

/// Run the daemon on this thread until it has nothing left to serve.
pub fn run(pipe: &str) -> io::Result<()> {
    run_keeping(pipe, None)
}

/// As [`run`], with the sessions written down in the directory `keep`
/// for the daemon that comes after this one: see [`serve`].
pub fn run_keeping(pipe: &str, keep: Option<&Path>) -> io::Result<()> {
    tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(serve(pipe, keep))
}

/// Be the daemon after another one, which started this process and gives
/// it its shells on `from`, the standard input: see [`crate::handover`].
pub fn resume(pipe: &str, keep: Option<&Path>, from: &mut dyn Read) -> io::Result<()> {
    let given = handover::decode(from)?;
    tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(serve_from(pipe, keep, Some(given)))
}

#[cfg(test)]
mod tests {
    use super::{RESET, about, last_lines, named, running, text_tail};
    use beacon_vt::Terminal;

    #[test]
    fn a_session_says_what_its_shells_run_and_where() {
        assert_eq!(running("", r"C:\WINDOWS\system32\cmd.exe", r"C:\work\app"), "cmd.exe in app");
        assert_eq!(running("fix-login", "claude", "/work/app.worktrees/fix-login/"), "fix-login", "said once");
        assert_eq!(running("", "nvim", ""), "nvim");
        assert_eq!(running("", "", "/home/me/notes"), "notes");
        assert_eq!(running("", "/home/me/notes", "/home/me/notes"), "notes", "a title that is the directory");
        assert_eq!(running("", "", ""), "");
        let shells = ["a in x", "", "a in x", "b", "c", "d", "e"].map(String::from);
        assert_eq!(about(shells.into_iter()), "a in x, b, c and 2 more");
        assert_eq!(about(std::iter::empty()), "");
        assert_eq!(last_lines("one\n\ntwo  \nthree\n\n\n", 2), "two\nthree");
        assert_eq!(last_lines("", 8), "");
    }

    #[test]
    fn session_names_are_checked_the_same_everywhere() {
        assert_eq!(named("  work \u{11f} "), Some("work \u{11f}"));
        for bad in ["", "  ", "+", "+new", " +work", "a\nb", "a\x1b[0m", "tab\there"] {
            assert_eq!(named(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn the_text_sent_is_the_end_and_fits() {
        assert_eq!(text_tail("a\nb\nc\n\n\n", 2, 100), "b\nc");
        assert_eq!(text_tail("a\nb\nc", 0, 100), "a\nb\nc");
        assert_eq!(text_tail("a\nb", 10, 100), "a\nb");
        assert_eq!(text_tail("", 3, 100), "");
        assert_eq!(text_tail("a\n\nb\n", 2, 100), "\nb");
        // Too much of it is cut at the front, to whole lines of whole characters.
        assert_eq!(text_tail("first\nsecond\nthird", 0, 9), "third");
        assert_eq!(text_tail("one\n\u{11f}\u{11f}\u{11f}\nend", 0, 9), "end");
        assert_eq!(text_tail("no line ends here", 0, 4), "here");
    }

    #[test]
    fn a_terminal_that_fell_behind_is_rebuilt_as_the_pane_is() {
        let mut pane = Terminal::new(20, 5).unwrap();
        pane.set_scrollback(1000);
        let mut window = Terminal::new(20, 5).unwrap();
        window.set_scrollback(1000);
        for n in 0..40 {
            pane.write(format!("line {n}\r\n").as_bytes());
        }
        window.write(&pane.format_state().unwrap());
        assert_eq!(window.plain_text().unwrap(), pane.plain_text().unwrap());
        // The pane goes on while the window gets none of it; what the
        // window is then given leaves nothing of the old there twice.
        for n in 40..90 {
            pane.write(format!("\x1b[31mlater {n}\x1b[0m\r\n").as_bytes());
        }
        window.write(RESET);
        window.write(&pane.format_state().unwrap());
        assert_eq!(window.plain_text().unwrap(), pane.plain_text().unwrap());
    }
}
