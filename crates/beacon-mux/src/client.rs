//! The client side: a connection to the daemon that a window (or a test,
//! or a script) drives with plain calls and reads events from.

use crate::os;
use crate::protocol::{ClientMsg, MAX_FRAME, PaneId, PaneInfo, ServerMsg, SessionInfo, Shown, VERSION, read_frame, write_frame};
use crate::ssh;
use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, mpsc};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc as async_mpsc;

/// How many events may wait to be taken with [`Client::poll`] and the
/// like. With that many waiting, a window's connection reads no more
/// until some are taken, and the daemon sees that it is behind.
const EVENTS_MAX: usize = 256;
/// How long the daemon has to answer a greeting.
const GREETING: Duration = Duration::from_secs(10);
/// How long what a [`Client`] said before it was dropped may take to go out.
const LAST_WORDS: Duration = Duration::from_secs(5);
/// Input is sent in pieces of this size, so a long paste is no one
/// message too long to send.
const INPUT_PART: usize = 1 << 20;

/// How to start the daemon when none is running.
#[derive(Clone, Debug)]
pub struct Launch {
    pub program: PathBuf,
    pub args: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Spawned { req: u32, pane: PaneId },
    SpawnFailed { req: u32, message: String },
    Replay { pane: PaneId, cols: u16, rows: u16, bytes: Vec<u8> },
    Output { pane: PaneId, bytes: Vec<u8> },
    Exited { pane: PaneId },
    /// An answer to a request made with [`Client::read`] or the like.
    Text { req: u32, text: String },
    Panes { req: u32, panes: Vec<PaneInfo> },
    /// Another client started a pane, or moved one here. `cwd` is the
    /// directory it was started in, or empty.
    Added { pane: PaneId, cols: u16, rows: u16, label: String, cwd: String },
    /// Another client moved a whole tab here with [`Client::move_tab`]:
    /// its panes, those that are still running, and the tab as that
    /// client described it. An empty `tab` describes nothing: each pane
    /// is then a tab of its own.
    AddedTab { panes: Vec<PaneInfo>, tab: Vec<u8> },
    /// A pane became idle, busy or waiting, or its programs say
    /// something else of their work.
    Status { pane: PaneId, status: beacon_vt::Status, activity: beacon_vt::status::Activity },
    /// An answer to [`Client::sessions`] or [`Client::rename_session`].
    Sessions { req: u32, sessions: Vec<SessionInfo> },
    /// The session this window shows was given a new name.
    Renamed { name: String },
    /// Another window asked for the session this one shows: come forward.
    Raise,
    /// A shell wants the user in a session no window shows.
    Calling { session: String, what: String },
    /// After [`Client::watch`]: every session and pane as they are now.
    State { sessions: Vec<Shown>, panes: Vec<PaneInfo> },
    /// Go to this pane of this window, and come forward.
    Show { pane: PaneId },
    /// Another client moved this pane of this window to another session,
    /// where its shell runs on.
    Left { pane: PaneId },
    /// An answer to [`Client::focus`].
    Focused { req: u32, pids: Vec<u32> },
    /// The daemon is about to go away, and another to have its shells,
    /// on the pipe `to`.
    Moving { to: String },
    /// The daemon went away; nothing more will arrive.
    Disconnected,
}

/// A way to reach one pane that can be handed around and kept after
/// the [`Client`] it came from is borrowed elsewhere. Writing to it
/// sends input to the pane's shell.
#[derive(Clone)]
pub struct PaneHandle {
    pub pane: PaneId,
    out: async_mpsc::UnboundedSender<ClientMsg>,
}

impl PaneHandle {
    pub fn resize(&self, cols: u16, rows: u16, cell_w: u16, cell_h: u16) {
        let _ = self.out.send(ClientMsg::Resize { pane: self.pane, cols, rows, cell_w, cell_h });
    }

    pub fn kill(&self) {
        let _ = self.out.send(ClientMsg::Kill { pane: self.pane });
    }
}

/// Send input to a pane. False when the connection has ended.
fn type_into(out: &async_mpsc::UnboundedSender<ClientMsg>, pane: PaneId, bytes: &[u8]) -> bool {
    bytes.chunks(INPUT_PART).all(|part| out.send(ClientMsg::Input { pane, bytes: part.to_vec() }).is_ok())
}

impl io::Write for PaneHandle {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if !type_into(&self.out, self.pane, bytes) {
            return Err(io::Error::from(io::ErrorKind::BrokenPipe));
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub struct Client {
    out: async_mpsc::UnboundedSender<ClientMsg>,
    events: mpsc::Receiver<Event>,
    /// Events that arrived while waiting for a particular answer.
    backlog: std::cell::RefCell<std::collections::VecDeque<Event>>,
    next_req: u32,
    /// Whether this connection is a window: one that takes every event.
    window: bool,
    /// What the daemon had when we connected.
    pub panes: Vec<PaneInfo>,
    pub layout: Vec<u8>,
    /// The tabs moved to this window's session with [`Client::move_tab`]
    /// while no window showed it, oldest first, each as it was given
    /// there. They are not in `layout`, their panes are in `panes`, and
    /// the daemon gives them this once only.
    pub pending_tabs: Vec<Vec<u8>>,
    /// The panes of this window's session whose shells ended with an
    /// earlier daemon, when the computer went down for one: for the
    /// window to start anew. `layout` has them where they were.
    pub lost: Vec<PaneInfo>,
    /// The session this connection shows as a window, or empty.
    pub session: String,
    /// The command line of the shell of the machine the daemon is on,
    /// when that is another one.
    pub shell: Option<String>,
    /// Whether this connection had to start the daemon.
    pub started_daemon: bool,
}

/// What a connection begins with.
struct Greeting {
    panes: Vec<PaneInfo>,
    layout: Vec<u8>,
    pending_tabs: Vec<Vec<u8>>,
    lost: Vec<PaneInfo>,
    session: String,
    shell: Option<String>,
    started: bool,
}

/// Hand an event to the [`Client`]. With no room for it, wait until
/// there is some, or with `spare` drop it. False once the Client is gone.
async fn deliver(events: &mpsc::SyncSender<Event>, mut event: Event, spare: bool) -> bool {
    let mut pause = Duration::from_millis(1);
    loop {
        match events.try_send(event) {
            Ok(()) => return true,
            Err(mpsc::TrySendError::Disconnected(_)) => return false,
            Err(mpsc::TrySendError::Full(_)) if spare => return true,
            Err(mpsc::TrySendError::Full(back)) => event = back,
        }
        tokio::time::sleep(pause).await;
        pause = (pause * 2).min(Duration::from_millis(20));
    }
}

/// What a connection runs over: a pipe, a socket, or an `ssh`.
pub(crate) trait Line: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Line for T {}

/// The daemon on `pipe`, on this machine.
pub(crate) async fn open_here(pipe: &str, launch: Option<&Launch>) -> io::Result<(os::ClientStream, bool)> {
    let mut started = false;
    let mut missing = 0;
    let mut last = None;
    for _ in 0..200 {
        match os::connect(pipe).await {
            Ok(c) => return Ok((c, started)),
            // What answers there is not ours to talk to, now or in a moment.
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => return Err(e),
            // A running daemon has no pipe to offer for a moment each time
            // it takes a connection, so one miss does not mean it is gone.
            Err(e) if e.kind() == io::ErrorKind::NotFound && !started => {
                missing += 1;
                match launch {
                    Some(launch) if missing >= 3 => {
                        os::start_detached(launch)?;
                        started = true;
                    }
                    Some(_) => {}
                    None => return Err(e),
                }
            }
            // Not up yet, which says nothing; or every pipe instance is
            // busy, or something is wrong that the caller should hear of.
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => last = Some(e),
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    Err(match last {
        Some(e) => io::Error::new(e.kind(), format!("the session daemon could not be reached: {e}")),
        None => io::Error::new(io::ErrorKind::TimedOut, "the session daemon did not come up"),
    })
}

/// Have the daemon on `pipe` start `launch` and give it all its shells,
/// to be the daemon on the pipe `to`, which may be the same: see
/// [`crate::protocol::ClientMsg::HandOver`]. Returns once that one
/// listens. On an error the shells are where they were.
pub fn hand_over(pipe: &str, launch: &Launch, to: &str, force: bool) -> io::Result<()> {
    let msg = ClientMsg::HandOver { req: 1, force, to: to.into(), program: launch.program.to_string_lossy().into_owned(), args: launch.args.clone() };
    tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(async {
        let mut tries = 0;
        let stream = loop {
            match os::connect(pipe).await {
                Ok(stream) => break stream,
                // (With no instance of the pipe free for a moment.)
                Err(e) if tries >= 40 || e.kind() == io::ErrorKind::PermissionDenied => return Err(e),
                Err(_) => tries += 1,
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        };
        let (mut r, mut w) = tokio::io::split(stream);
        write_frame(&mut w, msg.encode()).await?;
        let answer = tokio::time::timeout(Duration::from_secs(60), async {
            while let Ok((ty, payload)) = read_frame(&mut r).await {
                // News for everyone comes here too, in whatever version.
                if let Ok(ServerMsg::Error { req: 1, message }) = ServerMsg::decode(ty, &payload) {
                    return Err(io::Error::other(message));
                }
            }
            Ok(())
        });
        answer.await.map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "the session daemon did not answer"))??;
        // It is gone, or its shells are another program's now, or it is
        // one that does not know how to do this and hung up.
        for n in 0..400 {
            if os::listening(to) && (to != pipe || n > 2) {
                return Ok(());
            }
            if to != pipe && n > 20 && os::listening(pipe) {
                return Err(io::Error::new(io::ErrorKind::Unsupported, "the session daemon kept its shells"));
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        Err(io::Error::new(io::ErrorKind::TimedOut, "the new session daemon did not come up"))
    })
}

impl Client {
    /// Connect to the daemon on `pipe`, starting it with `launch` if it
    /// is not running. `wake` is called, from another thread, whenever
    /// events are waiting.
    pub fn connect(pipe: &str, launch: Option<Launch>, wake: Arc<dyn Fn() + Send + Sync>) -> io::Result<Client> {
        Self::connect_as(pipe, launch, "", wake)
    }

    /// Connect as a window showing a session: one by name (made if there
    /// is none), [`crate::ATTACH_AUTO`] for the one most recently left
    /// without a window, or [`crate::ATTACH_NEW`]. An empty `attach` is
    /// a client that is not a window, which sees every session's panes.
    pub fn connect_as(pipe: &str, launch: Option<Launch>, attach: &str, wake: Arc<dyn Fn() + Send + Sync>) -> io::Result<Client> {
        let (attach, window) = (attach.to_string(), !attach.is_empty());
        let (out, mut outbox) = async_mpsc::unbounded_channel::<ClientMsg>();
        let (event_tx, events) = mpsc::sync_channel(EVENTS_MAX);
        let (hello_tx, hello_rx) = mpsc::channel::<io::Result<Greeting>>();
        let (pipe, at) = (pipe.to_string(), pipe.to_string());
        std::thread::spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
            rt.block_on(async move {
                let machine = ssh::machine_of(&pipe);
                // The ssh it goes over, if it does: to be waited for.
                let mut over = None;
                let hello = async {
                    let (stream, started, shell): (Box<dyn Line>, _, _) = match machine {
                        Some(machine) => {
                            let ssh = ssh::connect(machine).await?;
                            over = Some(ssh.child);
                            (ssh.stream, false, Some(ssh.shell))
                        }
                        None => {
                            let (stream, started) = open_here(&pipe, launch.as_ref()).await?;
                            (Box::new(stream), started, None)
                        }
                    };
                    let (mut r, mut w) = tokio::io::split(stream);
                    // Something that took the connection and says nothing
                    // is not waited for without end.
                    let greeting = tokio::time::timeout(GREETING, async {
                        write_frame(&mut w, ClientMsg::Hello { version: VERSION, attach }.encode()).await?;
                        // The daemon tells every client when a pane's status
                        // changes or a pane ends, one it has yet to greet too.
                        // The greeting lists the panes as they are after that.
                        loop {
                            let (ty, payload) = read_frame(&mut r).await?;
                            match ServerMsg::decode(ty, &payload)? {
                                ServerMsg::Status { .. } | ServerMsg::Exited { .. } => continue,
                                other => break io::Result::Ok(other),
                            }
                        }
                    });
                    let greeting = greeting.await.map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "the session daemon did not answer the greeting"))??;
                    match greeting {
                        ServerMsg::Hello { version, session, layout, pending_tabs, lost, panes } if version == VERSION => Ok((r, w, Greeting { panes, layout, pending_tabs, lost, session, shell, started })),
                        ServerMsg::Hello { version, .. } if let Some(machine) = machine => Err(io::Error::new(io::ErrorKind::Unsupported, format!("the sessions on {machine} are of another version of Beacon ({version}, and here {VERSION}); the two have to be the same"))),
                        ServerMsg::Hello { version, .. } => Err(io::Error::new(io::ErrorKind::Unsupported, format!("the running session daemon speaks version {version}, this program version {VERSION}; `beacon --end-sessions` ends it and its shells"))),
                        ServerMsg::Taken { session } => Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("session {session} is open in another window"))),
                        _ => Err(io::Error::new(io::ErrorKind::InvalidData, "unexpected answer from the session daemon")),
                    }
                };
                let (mut r, mut w) = match hello.await {
                    Ok((r, w, greeting)) => {
                        let _ = hello_tx.send(Ok(greeting));
                        (r, w)
                    }
                    Err(e) => {
                        let _ = hello_tx.send(Err(e));
                        return;
                    }
                };
                let reader = async {
                    // The starts of replays that come in more than one message.
                    let mut parts: HashMap<PaneId, Vec<u8>> = HashMap::new();
                    while let Ok(msg) = read_frame(&mut r).await.and_then(|(ty, p)| ServerMsg::decode(ty, &p)) {
                        let event = match msg {
                            ServerMsg::Spawned { req, pane } => Event::Spawned { req, pane },
                            ServerMsg::Error { req, message } => Event::SpawnFailed { req, message },
                            ServerMsg::ReplayPart { pane, bytes } => {
                                parts.entry(pane).or_default().extend(bytes);
                                continue;
                            }
                            ServerMsg::Replay { pane, cols, rows, bytes } => {
                                let mut all = parts.remove(&pane).unwrap_or_default();
                                all.extend(bytes);
                                Event::Replay { pane, cols, rows, bytes: all }
                            }
                            ServerMsg::Output { pane, bytes } => Event::Output { pane, bytes },
                            ServerMsg::Exited { pane } => {
                                parts.remove(&pane);
                                Event::Exited { pane }
                            }
                            ServerMsg::Text { req, text } => Event::Text { req, text },
                            ServerMsg::Panes { req, panes } => Event::Panes { req, panes },
                            ServerMsg::Added { pane, cols, rows, label, cwd } => Event::Added { pane, cols, rows, label, cwd },
                            ServerMsg::AddedTab { panes, tab } => Event::AddedTab { panes, tab },
                            ServerMsg::Status { pane, status, activity } => Event::Status { pane, status, activity },
                            ServerMsg::Sessions { req, sessions } => Event::Sessions { req, sessions },
                            ServerMsg::Renamed { name } => Event::Renamed { name },
                            ServerMsg::Raise => Event::Raise,
                            ServerMsg::State { sessions, panes } => Event::State { sessions, panes },
                            ServerMsg::Show { pane } => Event::Show { pane },
                            ServerMsg::Left { pane } => Event::Left { pane },
                            ServerMsg::Focused { req, pids } => Event::Focused { req, pids },
                            ServerMsg::Moving { to } => Event::Moving { to },
                            ServerMsg::Calling { session, what } => Event::Calling { session, what },
                            ServerMsg::Hello { .. } | ServerMsg::Taken { .. } => continue,
                        };
                        // A window takes its events as they come, and is waited
                        // for. Another client may never look: news it did not
                        // ask for is dropped when it has no room, an answer is not.
                        let asked = matches!(event, Event::Spawned { .. } | Event::SpawnFailed { .. } | Event::Text { .. } | Event::Panes { .. } | Event::Sessions { .. } | Event::State { .. } | Event::Focused { .. });
                        if !deliver(&event_tx, event, !window && !asked).await {
                            return true; // the Client was dropped
                        }
                        wake();
                    }
                    false
                };
                let writer = async {
                    let mut beat = tokio::time::interval(ssh::BEAT_EVERY);
                    loop {
                        let msg = tokio::select! {
                            msg = outbox.recv() => msg,
                            _ = beat.tick(), if machine.is_some() => {
                                if write_frame(&mut w, (ssh::BEAT, Vec::new())).await.is_err() {
                                    break;
                                }
                                continue;
                            }
                        };
                        let Some(msg) = msg else { break };
                        let frame = msg.encode();
                        // The daemon would refuse it, and end the connection.
                        if frame.1.len() > MAX_FRAME {
                            eprintln!("beacon: a message of {} bytes is too long for the session daemon; it was not sent", frame.1.len());
                            continue;
                        }
                        if write_frame(&mut w, frame).await.is_err() {
                            break;
                        }
                    }
                };
                // Either side ending ends the connection: the daemon going
                // away, or the Client being dropped. What that one said
                // last still goes out, whichever way its end is noticed.
                {
                    let mut writer = std::pin::pin!(writer);
                    tokio::select! {
                        dropped = reader => {
                            if dropped {
                                let _ = tokio::time::timeout(LAST_WORDS, writer).await;
                            }
                        }
                        _ = &mut writer => {}
                    }
                }
                drop((r, w));
                // Whichever it was, a Client still there is told.
                if deliver(&event_tx, Event::Disconnected, false).await {
                    wake();
                }
                // It ends with its input; one that does not is ended.
                if let Some(mut ssh) = over {
                    let _ = tokio::time::timeout(LAST_WORDS, ssh.wait()).await;
                }
            });
        });
        let elsewhere = ssh::machine_of(&at).is_some();
        let Greeting { panes, layout, pending_tabs, lost, session, shell, started } = hello_rx.recv().map_err(|_| io::Error::other("the connection thread ended early"))??;
        // (A process of this machine is none of another's.)
        if window && !elsewhere {
            let _ = out.send(ClientMsg::Window { pid: std::process::id() });
        }
        Ok(Client { out, events, backlog: Default::default(), next_req: 1, window, panes, layout, pending_tabs, lost, session, shell, started_daemon: started })
    }

    fn send(&self, msg: ClientMsg) {
        let _ = self.out.send(msg);
    }

    /// Ask for a new shell; the answer is an event carrying the returned number.
    pub fn spawn(&mut self, command: &str, cols: u16, rows: u16) -> u32 {
        self.spawn_in(command, cols, rows, "", "")
    }

    /// Start a shell in the directory `cwd` under the name `label`;
    /// either may be empty. The answer arrives as an event.
    pub fn spawn_in(&mut self, command: &str, cols: u16, rows: u16, cwd: &str, label: &str) -> u32 {
        self.spawn_to(command, cols, rows, cwd, label, "")
    }

    /// As [`Client::spawn_in`], into the session `session` (made if
    /// there is none by that name); empty for this client's own.
    pub fn spawn_to(&mut self, command: &str, cols: u16, rows: u16, cwd: &str, label: &str, session: &str) -> u32 {
        let req = self.request();
        self.send(ClientMsg::Spawn { req, cols, rows, command: command.into(), cwd: cwd.into(), label: label.into(), session: session.into() });
        req
    }

    /// Wait for the answer to request `req`, keeping other events for later.
    fn answer<T>(&self, req: u32, mut pick: impl FnMut(Event) -> Result<io::Result<T>, Event>) -> io::Result<T> {
        loop {
            match self.events.recv_timeout(Duration::from_secs(10)) {
                Ok(Event::SpawnFailed { req: r, message }) if r == req => return Err(io::Error::other(message)),
                Ok(Event::Disconnected) | Err(mpsc::RecvTimeoutError::Disconnected) => return Err(io::Error::new(io::ErrorKind::BrokenPipe, "the session daemon went away")),
                Ok(event) => match pick(event) {
                    Ok(result) => return result,
                    Err(other) => {
                        let mut backlog = self.backlog.borrow_mut();
                        // Only a window is sure to take what is kept for
                        // later: for the rest the oldest news makes room.
                        if !self.window && backlog.len() >= EVENTS_MAX {
                            backlog.pop_front();
                        }
                        backlog.push_back(other);
                    }
                },
                Err(mpsc::RecvTimeoutError::Timeout) => return Err(io::Error::new(io::ErrorKind::TimedOut, "the session daemon did not answer")),
            }
        }
    }

    fn request(&mut self) -> u32 {
        self.next_req += 1;
        self.next_req - 1
    }

    /// Start a new shell and wait for the daemon to say it is running.
    pub fn spawn_wait(&mut self, command: &str, cols: u16, rows: u16) -> io::Result<PaneId> {
        self.spawn_wait_in(command, cols, rows, "", "")
    }

    /// As [`Client::spawn_in`], waiting for the daemon's answer.
    pub fn spawn_wait_in(&mut self, command: &str, cols: u16, rows: u16, cwd: &str, label: &str) -> io::Result<PaneId> {
        self.spawn_wait_to(command, cols, rows, cwd, label, "")
    }

    /// As [`Client::spawn_to`], waiting for the daemon's answer.
    pub fn spawn_wait_to(&mut self, command: &str, cols: u16, rows: u16, cwd: &str, label: &str, session: &str) -> io::Result<PaneId> {
        let req = self.spawn_to(command, cols, rows, cwd, label, session);
        self.answer(req, |event| match event {
            Event::Spawned { req: r, pane } if r == req => Ok(Ok(pane)),
            other => Err(other),
        })
    }

    /// The text of a pane, scrollback included. Of more text than a
    /// message holds (16 MiB), the end.
    pub fn read(&mut self, pane: PaneId) -> io::Result<String> {
        self.read_tail(pane, 0)
    }

    /// The last `lines` lines of a pane's text, not counting the blank
    /// lines after it; all of it for 0. The daemon cuts it, so asking
    /// for little costs little.
    pub fn read_tail(&mut self, pane: PaneId, lines: u32) -> io::Result<String> {
        let req = self.request();
        self.send(ClientMsg::Read { req, pane, lines });
        self.answer(req, |event| match event {
            Event::Text { req: r, text } if r == req => Ok(Ok(text)),
            other => Err(other),
        })
    }

    /// The sessions the daemon has now.
    pub fn sessions(&mut self) -> io::Result<Vec<SessionInfo>> {
        let req = self.request();
        self.send(ClientMsg::Sessions { req });
        self.sessions_answer(req)
    }

    /// Give the session `name` the name `to`; the sessions afterwards.
    pub fn rename_session(&mut self, name: &str, to: &str) -> io::Result<Vec<SessionInfo>> {
        let req = self.request();
        self.send(ClientMsg::RenameSession { req, name: name.into(), to: to.into() });
        self.sessions_answer(req)
    }

    fn sessions_answer(&self, req: u32) -> io::Result<Vec<SessionInfo>> {
        self.answer(req, |event| match event {
            Event::Sessions { req: r, sessions } if r == req => Ok(Ok(sessions)),
            other => Err(other),
        })
    }

    /// End every shell of a session, and with them the session.
    pub fn end_session(&self, name: &str) {
        self.send(ClientMsg::EndSession { name: name.into() });
    }

    /// Put a pane into the session `session`, made if there is none by
    /// that name, or into a new one for [`crate::ATTACH_NEW`]. This client
    /// hears no more of the pane; another window that shows it gets an
    /// [`Event::Left`].
    pub fn move_pane(&self, pane: PaneId, session: &str) {
        self.send(ClientMsg::Move { pane, session: session.into() });
    }

    /// Put the panes of one tab into the session `session`, made if
    /// there is none by that name, all at once. This client hears no
    /// more of them. `tab` is this client's own account of the tab (its
    /// arrangement, name, colour), which the daemon passes on unread: a
    /// window showing that session gets one [`Event::AddedTab`] with it;
    /// with no window there, the next one to show it finds it in
    /// [`Client::pending_tabs`]. Nothing happens for a name no session
    /// may have, or for this window's own session.
    pub fn move_tab(&self, panes: &[PaneId], session: &str, tab: &[u8]) {
        self.send(ClientMsg::MoveTab { panes: panes.to_vec(), session: session.into(), tab: tab.to_vec() });
    }

    /// Have every pane keep this many lines of history, from now on.
    pub fn set_scrollback(&self, lines: u32) {
        self.send(ClientMsg::Scrollback { lines });
    }

    /// The panes the daemon has now.
    pub fn list(&mut self) -> io::Result<Vec<PaneInfo>> {
        let req = self.request();
        self.send(ClientMsg::List { req });
        self.answer(req, |event| match event {
            Event::Panes { req: r, panes } if r == req => Ok(Ok(panes)),
            other => Err(other),
        })
    }

    /// Be told how the sessions and panes are, now and when that
    /// changes, each time whole: see [`Event::State`].
    pub fn watch(&self) {
        self.send(ClientMsg::Watch);
    }

    /// Have the window that shows `pane` go to it and come forward; the
    /// processes of the windows asked. Fails if no window shows it.
    pub fn focus(&mut self, pane: PaneId) -> io::Result<Vec<u32>> {
        let req = self.request();
        self.send(ClientMsg::Focus { req, pane });
        self.answer(req, |event| match event {
            Event::Focused { req: r, pids } if r == req => Ok(Ok(pids)),
            other => Err(other),
        })
    }

    pub fn handle(&self, pane: PaneId) -> PaneHandle {
        PaneHandle { pane, out: self.out.clone() }
    }

    pub fn attach(&self, pane: PaneId) {
        self.send(ClientMsg::Attach { pane });
    }

    pub fn input(&self, pane: PaneId, bytes: &[u8]) {
        type_into(&self.out, pane, bytes);
    }

    pub fn resize(&self, pane: PaneId, cols: u16, rows: u16, cell_w: u16, cell_h: u16) {
        self.send(ClientMsg::Resize { pane, cols, rows, cell_w, cell_h });
    }

    pub fn kill(&self, pane: PaneId) {
        self.send(ClientMsg::Kill { pane });
    }

    pub fn set_layout(&self, layout: &[u8]) {
        self.send(ClientMsg::SetLayout(layout.to_vec()));
    }

    /// The next waiting event, if any.
    pub fn poll(&self) -> Option<Event> {
        let waiting = self.backlog.borrow_mut().pop_front();
        waiting.or_else(|| self.events.try_recv().ok())
    }

    /// Wait up to `timeout` for the next event.
    pub fn wait(&self, timeout: Duration) -> Option<Event> {
        let waiting = self.backlog.borrow_mut().pop_front();
        waiting.or_else(|| self.events.recv_timeout(timeout).ok())
    }
}
