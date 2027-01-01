//! What the daemon and its clients say to each other.
//!
//! A frame on the wire is `[type: u8][length: u32 LE][payload]`. Numbers
//! in payloads are little-endian; a variable-length field in the middle
//! of a payload is preceded by its `u32` length, and one at the end
//! simply takes the rest.

use beacon_vt::{Status, status::{Activity, Progress}};
use std::io;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// Bumped whenever the messages change incompatibly.
pub const VERSION: u32 = 12;

/// Largest payload either side accepts, and so the largest either sends.
pub const MAX_FRAME: usize = 64 << 20;

pub type PaneId = u64;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PaneInfo {
    pub id: PaneId,
    pub cols: u16,
    pub rows: u16,
    /// The title the program in the pane set, or empty.
    pub title: String,
    /// Whether the pane is idle, busy or waiting for the user.
    pub status: Status,
    /// The name the pane was started under (an agent's name), or empty.
    pub label: String,
    /// The directory the pane was started in, or empty for the daemon's own.
    pub cwd: String,
    /// The session the pane belongs to.
    pub session: String,
    /// What its programs say of their work.
    pub activity: Activity,
    /// What it runs and where, for a person to read.
    pub about: String,
}

/// A session: a named set of shells with their arrangement, which a
/// window shows. It lives on when no window does.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionInfo {
    pub name: String,
    pub panes: u32,
    /// How many windows are showing it.
    pub windows: u32,
    /// The most pressing status among its panes.
    pub status: Status,
    /// What its shells are running and where, for a person to read.
    pub about: String,
    /// Seconds since the last window left it, or since it began if none
    /// has shown it.
    pub idle: u32,
    /// Each of its shells, oldest first: what it runs and where.
    pub shells: Vec<String>,
    /// The last lines on the screen of the shell that wrote most recently.
    pub screen: String,
    /// The processes of the windows showing it, by the system's numbers.
    pub pids: Vec<u32>,
    /// How many shells it had before the daemon was started, which the
    /// next window on it starts anew. They are not among its `panes`.
    pub lost: u32,
}

/// A session and the processes of the windows that show it, as a
/// [`ServerMsg::State`] tells of it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Shown {
    pub name: String,
    pub pids: Vec<u32>,
}

/// For [`ClientMsg::Hello`]: attach to the session most recently left
/// without a window, or to a new one when there is none.
pub const ATTACH_AUTO: &str = "+";
/// For [`ClientMsg::Hello`]: attach to a new session.
pub const ATTACH_NEW: &str = "+new";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClientMsg {
    /// `attach` says which session a window shows: a name (made if there
    /// is none by it), [`ATTACH_AUTO`] or [`ATTACH_NEW`]. Empty for a
    /// client that is not a window: it sees every session's panes.
    Hello { version: u32, attach: String },
    /// Start a shell. `req` comes back in the answer.
    /// `cwd` and `label` may be empty: the daemon's directory, no name.
    /// An empty `session` is the client's own, or for a client without
    /// one the session a window was last opened on.
    Spawn { req: u32, cols: u16, rows: u16, command: String, cwd: String, label: String, session: String },
    /// Ask for a pane's current state and, from then on, its output.
    Attach { pane: PaneId },
    Input { pane: PaneId, bytes: Vec<u8> },
    Resize { pane: PaneId, cols: u16, rows: u16, cell_w: u16, cell_h: u16 },
    Kill { pane: PaneId },
    /// Store the client's arrangement of panes, to give to the next client.
    SetLayout(Vec<u8>),
    /// Ask for a pane's text, scrollback included: its last `lines` lines,
    /// or with 0 as much of it as a message holds. `req` comes back in the answer.
    Read { req: u32, pane: PaneId, lines: u32 },
    /// How many lines of history every pane keeps, now and from now on.
    Scrollback { lines: u32 },
    /// Ask for the current list of panes.
    List { req: u32 },
    /// Ask for the sessions there are.
    Sessions { req: u32 },
    /// Give the session `name` the name `to`. Answered as Sessions is.
    RenameSession { req: u32, name: String, to: String },
    /// Put a pane into the session of this name, made if there is none,
    /// or with [`ATTACH_NEW`] into a new one. The window sending this lets
    /// go of the pane; another that shows it is told with
    /// [`ServerMsg::Left`].
    Move { pane: PaneId, session: String },
    /// Put the panes of one tab into the session of this name, made if
    /// there is none, all at once. `tab` is the window's own account of
    /// the tab, which the daemon passes on unread: to the window showing
    /// that session, or to the next one that does.
    MoveTab { panes: Vec<PaneId>, session: String, tab: Vec<u8> },
    /// End every shell of a session, and so the session.
    EndSession { name: String },
    /// From a window: the process it is of.
    Window { pid: u32 },
    /// Be told how the sessions and panes are, now and when that changes.
    /// A client that asked for this does not keep the daemon running.
    Watch,
    /// Have the window that shows a pane go to it and come forward.
    Focus { req: u32, pane: PaneId },
    /// Start `program` with `args` and give it every shell, to be the
    /// daemon on the pipe `to` in this one's place: see `handover`. Not
    /// while windows show sessions, unless with `force`; those are told
    /// with [`ServerMsg::Moving`]. Answered with an Error, or with the
    /// end of the connection. Needs no Hello before it. Other versions
    /// send this, so neither it nor those two answers ever change.
    HandOver { req: u32, force: bool, to: String, program: String, args: Vec<String> },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServerMsg {
    /// `session` is the one the client was attached to, or empty.
    /// `pending_tabs` are the tabs moved to it while no window showed
    /// it, oldest first, each as [`ClientMsg::MoveTab`] gave it; they
    /// are not in `layout`, and are given once. `lost` are the panes of
    /// the session whose shells ended with an earlier daemon: the window
    /// starts new ones in their places, and then says how all is arranged.
    Hello { version: u32, session: String, layout: Vec<u8>, pending_tabs: Vec<Vec<u8>>, lost: Vec<PaneInfo>, panes: Vec<PaneInfo> },
    Spawned { req: u32, pane: PaneId },
    Error { req: u32, message: String },
    /// Terminal output that rebuilds the pane's state in a fresh terminal
    /// of the given size.
    Replay { pane: PaneId, cols: u16, rows: u16, bytes: Vec<u8> },
    /// The start of a Replay too long for one message: any number of
    /// these come before it, and their bytes before its own.
    ReplayPart { pane: PaneId, bytes: Vec<u8> },
    Output { pane: PaneId, bytes: Vec<u8> },
    Exited { pane: PaneId },
    /// The answer to Read.
    Text { req: u32, text: String },
    /// The answer to List.
    Panes { req: u32, panes: Vec<PaneInfo> },
    /// Another client started a pane, or moved one here. `cwd` is the
    /// directory it was started in, or empty.
    Added { pane: PaneId, cols: u16, rows: u16, label: String, cwd: String },
    /// Another client moved a whole tab here: its panes, and the tab as
    /// [`ClientMsg::MoveTab`] gave it.
    AddedTab { panes: Vec<PaneInfo>, tab: Vec<u8> },
    /// A pane became idle, busy or waiting, or its programs say
    /// something else of their work.
    Status { pane: PaneId, status: Status, activity: Activity },
    /// The answer to Sessions and RenameSession.
    Sessions { req: u32, sessions: Vec<SessionInfo> },
    /// The session this window shows was given a new name.
    Renamed { name: String },
    /// In place of a greeting: the session asked for by name is shown
    /// by another window, which has been asked to come forward.
    Taken { session: String },
    /// To a window: come to the front; another asked for your session.
    Raise,
    /// To windows: a shell is waiting for the user in a session that no
    /// window shows. `what` is what it runs and where.
    Calling { session: String, what: String },
    /// To a client that watches: every session and pane, whole.
    State { sessions: Vec<Shown>, panes: Vec<PaneInfo> },
    /// To a window: go to this pane of yours, and come to the front.
    Show { pane: PaneId },
    /// The answer to Focus: the processes of the windows that were asked.
    Focused { req: u32, pids: Vec<u32> },
    /// To windows: another daemon is about to have the shells, on the
    /// pipe `to`. When this one goes, look there.
    Moving { to: String },
    /// To a window: another client moved this pane of yours to another
    /// session. Its shell runs on there.
    Left { pane: PaneId },
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> io::Result<&'a [u8]> {
        if self.0.len() < n {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "message too short"));
        }
        let (head, rest) = self.0.split_at(n);
        self.0 = rest;
        Ok(head)
    }
    fn u16(&mut self) -> io::Result<u16> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }
    fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> io::Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn sized(&mut self) -> io::Result<&'a [u8]> {
        let n = self.u32()? as usize;
        self.take(n)
    }
    fn rest(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.0).to_vec()
    }
    fn string(&mut self) -> io::Result<String> {
        String::from_utf8(self.sized()?.to_vec()).map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "text is not UTF-8"))
    }
    fn activity(&mut self) -> io::Result<Activity> {
        let (kind, percent) = (self.take(1)?[0], self.take(1)?[0].min(100));
        let progress = match kind {
            1 => Some(Progress::Percent(percent)),
            2 => Some(Progress::Failed(percent)),
            3 => Some(Progress::Unknown),
            4 => Some(Progress::Paused(percent)),
            _ => None,
        };
        let (told, code) = (self.take(1)?[0] != 0, self.u32()? as i32);
        Ok(Activity { progress, exit: told.then_some(code), message: self.string()? })
    }
    /// A count, then that many numbers.
    fn numbers(&mut self) -> io::Result<Vec<u32>> {
        (0..self.u32()?).map(|_| self.u32()).collect()
    }
    fn panes(&mut self) -> io::Result<Vec<PaneInfo>> {
        let mut panes = Vec::new();
        while !self.0.is_empty() {
            let (id, cols, rows, status) = (self.u64()?, self.u16()?, self.u16()?, Status::from_u8(self.take(1)?[0]));
            let (title, label, cwd, session) = (self.string()?, self.string()?, self.string()?, self.string()?);
            let (about, activity) = (self.string()?, self.activity()?);
            panes.push(PaneInfo { id, cols, rows, title, status, label, cwd, session, activity, about });
        }
        Ok(panes)
    }
    fn sessions(&mut self) -> io::Result<Vec<SessionInfo>> {
        let mut sessions = Vec::new();
        while !self.0.is_empty() {
            sessions.push(SessionInfo { name: self.string()?, panes: self.u32()?, windows: self.u32()?, status: Status::from_u8(self.take(1)?[0]), about: self.string()?, idle: self.u32()?, shells: self.strings()?, screen: self.string()?, pids: self.numbers()?, lost: self.u32()? });
        }
        Ok(sessions)
    }
    /// A count, then that many strings.
    fn strings(&mut self) -> io::Result<Vec<String>> {
        (0..self.u32()?).map(|_| self.string()).collect()
    }
    fn text(&mut self) -> io::Result<String> {
        String::from_utf8(self.rest()).map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "text is not UTF-8"))
    }
}

fn put_panes(p: &mut Vec<u8>, panes: &[PaneInfo]) {
    for pane in panes {
        p.extend(pane.id.to_le_bytes());
        p.extend(pane.cols.to_le_bytes());
        p.extend(pane.rows.to_le_bytes());
        p.push(pane.status as u8);
        for text in [&pane.title, &pane.label, &pane.cwd, &pane.session, &pane.about] {
            put_string(p, text);
        }
        put_activity(p, &pane.activity);
    }
}

fn put_activity(p: &mut Vec<u8>, activity: &Activity) {
    p.extend(match activity.progress {
        None => [0, 0],
        Some(Progress::Percent(n)) => [1, n],
        Some(Progress::Failed(n)) => [2, n],
        Some(Progress::Unknown) => [3, 0],
        Some(Progress::Paused(n)) => [4, n],
    });
    p.push(activity.exit.is_some() as u8);
    p.extend((activity.exit.unwrap_or(0) as u32).to_le_bytes());
    put_string(p, &activity.message);
}

fn put_numbers(p: &mut Vec<u8>, numbers: &[u32]) {
    p.extend((numbers.len() as u32).to_le_bytes());
    for n in numbers {
        p.extend(n.to_le_bytes());
    }
}

fn put_string(p: &mut Vec<u8>, text: &str) {
    put_bytes(p, text.as_bytes());
}

fn put_bytes(p: &mut Vec<u8>, bytes: &[u8]) {
    p.extend((bytes.len() as u32).to_le_bytes());
    p.extend(bytes);
}

fn unknown(ty: u8) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("unknown message type {ty}"))
}

impl ClientMsg {
    pub fn encode(&self) -> (u8, Vec<u8>) {
        let mut p = Vec::new();
        let ty = match self {
            ClientMsg::Hello { version, attach } => {
                p.extend(version.to_le_bytes());
                p.extend(attach.as_bytes());
                0
            }
            ClientMsg::Sessions { req } => {
                p.extend(req.to_le_bytes());
                20
            }
            ClientMsg::RenameSession { req, name, to } => {
                p.extend(req.to_le_bytes());
                put_string(&mut p, name);
                put_string(&mut p, to);
                21
            }
            ClientMsg::EndSession { name } => {
                p.extend(name.as_bytes());
                22
            }
            ClientMsg::Window { pid } => {
                p.extend(pid.to_le_bytes());
                25
            }
            ClientMsg::Watch => 26,
            ClientMsg::Focus { req, pane } => {
                p.extend(req.to_le_bytes());
                p.extend(pane.to_le_bytes());
                27
            }
            ClientMsg::HandOver { req, force, to, program, args } => {
                p.extend(req.to_le_bytes());
                p.push(*force as u8);
                put_string(&mut p, to);
                put_string(&mut p, program);
                p.extend((args.len() as u32).to_le_bytes());
                for arg in args {
                    put_string(&mut p, arg);
                }
                28
            }
            ClientMsg::Spawn { req, cols, rows, command, cwd, label, session } => {
                p.extend(req.to_le_bytes());
                p.extend(cols.to_le_bytes());
                p.extend(rows.to_le_bytes());
                for text in [command, cwd, label, session] {
                    put_string(&mut p, text);
                }
                1
            }
            ClientMsg::Attach { pane } => {
                p.extend(pane.to_le_bytes());
                2
            }
            ClientMsg::Input { pane, bytes } => {
                p.extend(pane.to_le_bytes());
                p.extend(bytes);
                3
            }
            ClientMsg::Resize { pane, cols, rows, cell_w, cell_h } => {
                p.extend(pane.to_le_bytes());
                for v in [cols, rows, cell_w, cell_h] {
                    p.extend(v.to_le_bytes());
                }
                4
            }
            ClientMsg::Kill { pane } => {
                p.extend(pane.to_le_bytes());
                5
            }
            ClientMsg::SetLayout(bytes) => {
                p.extend(bytes);
                6
            }
            ClientMsg::Read { req, pane, lines } => {
                p.extend(req.to_le_bytes());
                p.extend(pane.to_le_bytes());
                p.extend(lines.to_le_bytes());
                7
            }
            ClientMsg::List { req } => {
                p.extend(req.to_le_bytes());
                8
            }
            ClientMsg::Scrollback { lines } => {
                p.extend(lines.to_le_bytes());
                9
            }
            ClientMsg::Move { pane, session } => {
                p.extend(pane.to_le_bytes());
                p.extend(session.as_bytes());
                23
            }
            ClientMsg::MoveTab { panes, session, tab } => {
                p.extend((panes.len() as u32).to_le_bytes());
                for pane in panes {
                    p.extend(pane.to_le_bytes());
                }
                put_string(&mut p, session);
                p.extend(tab);
                24
            }
        };
        (ty, p)
    }

    pub fn decode(ty: u8, payload: &[u8]) -> io::Result<Self> {
        let mut r = Reader(payload);
        Ok(match ty {
            0 => ClientMsg::Hello { version: r.u32()?, attach: r.text()? },
            1 => ClientMsg::Spawn { req: r.u32()?, cols: r.u16()?, rows: r.u16()?, command: r.string()?, cwd: r.string()?, label: r.string()?, session: r.string()? },
            20 => ClientMsg::Sessions { req: r.u32()? },
            21 => ClientMsg::RenameSession { req: r.u32()?, name: r.string()?, to: r.string()? },
            22 => ClientMsg::EndSession { name: r.text()? },
            23 => ClientMsg::Move { pane: r.u64()?, session: r.text()? },
            24 => ClientMsg::MoveTab { panes: (0..r.u32()?).map(|_| r.u64()).collect::<io::Result<_>>()?, session: r.string()?, tab: r.rest() },
            25 => ClientMsg::Window { pid: r.u32()? },
            26 => ClientMsg::Watch,
            27 => ClientMsg::Focus { req: r.u32()?, pane: r.u64()? },
            28 => ClientMsg::HandOver { req: r.u32()?, force: r.take(1)?[0] != 0, to: r.string()?, program: r.string()?, args: r.strings()? },
            2 => ClientMsg::Attach { pane: r.u64()? },
            3 => ClientMsg::Input { pane: r.u64()?, bytes: r.rest() },
            4 => ClientMsg::Resize { pane: r.u64()?, cols: r.u16()?, rows: r.u16()?, cell_w: r.u16()?, cell_h: r.u16()? },
            5 => ClientMsg::Kill { pane: r.u64()? },
            6 => ClientMsg::SetLayout(r.rest()),
            7 => ClientMsg::Read { req: r.u32()?, pane: r.u64()?, lines: r.u32()? },
            8 => ClientMsg::List { req: r.u32()? },
            9 => ClientMsg::Scrollback { lines: r.u32()? },
            other => return Err(unknown(other)),
        })
    }
}

impl ServerMsg {
    pub fn encode(&self) -> (u8, Vec<u8>) {
        let mut p = Vec::new();
        let ty = match self {
            ServerMsg::Sessions { req, sessions } => {
                p.extend(req.to_le_bytes());
                for session in sessions {
                    put_string(&mut p, &session.name);
                    p.extend(session.panes.to_le_bytes());
                    p.extend(session.windows.to_le_bytes());
                    p.push(session.status as u8);
                    put_string(&mut p, &session.about);
                    p.extend(session.idle.to_le_bytes());
                    p.extend((session.shells.len() as u32).to_le_bytes());
                    for shell in &session.shells {
                        put_string(&mut p, shell);
                    }
                    put_string(&mut p, &session.screen);
                    put_numbers(&mut p, &session.pids);
                    p.extend(session.lost.to_le_bytes());
                }
                30
            }
            ServerMsg::Renamed { name } => {
                p.extend(name.as_bytes());
                31
            }
            ServerMsg::Taken { session } => {
                p.extend(session.as_bytes());
                32
            }
            ServerMsg::Raise => 33,
            ServerMsg::State { sessions, panes } => {
                p.extend((sessions.len() as u32).to_le_bytes());
                for session in sessions {
                    put_string(&mut p, &session.name);
                    put_numbers(&mut p, &session.pids);
                }
                put_panes(&mut p, panes);
                37
            }
            ServerMsg::Show { pane } => {
                p.extend(pane.to_le_bytes());
                38
            }
            ServerMsg::Left { pane } => {
                p.extend(pane.to_le_bytes());
                41
            }
            ServerMsg::Focused { req, pids } => {
                p.extend(req.to_le_bytes());
                put_numbers(&mut p, pids);
                39
            }
            ServerMsg::Moving { to } => {
                p.extend(to.as_bytes());
                40
            }
            ServerMsg::Calling { session, what } => {
                put_string(&mut p, session);
                put_string(&mut p, what);
                34
            }
            ServerMsg::Hello { version, session, layout, pending_tabs, lost, panes } => {
                p.extend(version.to_le_bytes());
                put_string(&mut p, session);
                put_bytes(&mut p, layout);
                p.extend((pending_tabs.len() as u32).to_le_bytes());
                for tab in pending_tabs {
                    put_bytes(&mut p, tab);
                }
                let mut gone = Vec::new();
                put_panes(&mut gone, lost);
                put_bytes(&mut p, &gone);
                put_panes(&mut p, panes);
                10
            }
            ServerMsg::AddedTab { panes, tab } => {
                put_bytes(&mut p, tab);
                put_panes(&mut p, panes);
                35
            }
            ServerMsg::ReplayPart { pane, bytes } => {
                p.extend(pane.to_le_bytes());
                p.extend(bytes);
                36
            }
            ServerMsg::Spawned { req, pane } => {
                p.extend(req.to_le_bytes());
                p.extend(pane.to_le_bytes());
                11
            }
            ServerMsg::Error { req, message } => {
                p.extend(req.to_le_bytes());
                p.extend(message.as_bytes());
                12
            }
            ServerMsg::Replay { pane, cols, rows, bytes } => {
                p.extend(pane.to_le_bytes());
                p.extend(cols.to_le_bytes());
                p.extend(rows.to_le_bytes());
                p.extend(bytes);
                13
            }
            ServerMsg::Output { pane, bytes } => {
                p.extend(pane.to_le_bytes());
                p.extend(bytes);
                14
            }
            ServerMsg::Exited { pane } => {
                p.extend(pane.to_le_bytes());
                15
            }
            ServerMsg::Text { req, text } => {
                p.extend(req.to_le_bytes());
                p.extend(text.as_bytes());
                16
            }
            ServerMsg::Panes { req, panes } => {
                p.extend(req.to_le_bytes());
                put_panes(&mut p, panes);
                17
            }
            ServerMsg::Added { pane, cols, rows, label, cwd } => {
                p.extend(pane.to_le_bytes());
                p.extend(cols.to_le_bytes());
                p.extend(rows.to_le_bytes());
                put_string(&mut p, label);
                put_string(&mut p, cwd);
                18
            }
            ServerMsg::Status { pane, status, activity } => {
                p.extend(pane.to_le_bytes());
                p.push(*status as u8);
                put_activity(&mut p, activity);
                19
            }
        };
        (ty, p)
    }

    pub fn decode(ty: u8, payload: &[u8]) -> io::Result<Self> {
        let mut r = Reader(payload);
        Ok(match ty {
            10 => {
                let (version, session, layout) = (r.u32()?, r.string()?, r.sized()?.to_vec());
                let pending_tabs = (0..r.u32()?).map(|_| r.sized().map(<[u8]>::to_vec)).collect::<io::Result<_>>()?;
                ServerMsg::Hello { version, session, layout, pending_tabs, lost: Reader(r.sized()?).panes()?, panes: r.panes()? }
            }
            30 => ServerMsg::Sessions { req: r.u32()?, sessions: r.sessions()? },
            31 => ServerMsg::Renamed { name: r.text()? },
            32 => ServerMsg::Taken { session: r.text()? },
            33 => ServerMsg::Raise,
            34 => ServerMsg::Calling { session: r.string()?, what: r.string()? },
            35 => ServerMsg::AddedTab { tab: r.sized()?.to_vec(), panes: r.panes()? },
            36 => ServerMsg::ReplayPart { pane: r.u64()?, bytes: r.rest() },
            11 => ServerMsg::Spawned { req: r.u32()?, pane: r.u64()? },
            12 => ServerMsg::Error { req: r.u32()?, message: r.text()? },
            13 => ServerMsg::Replay { pane: r.u64()?, cols: r.u16()?, rows: r.u16()?, bytes: r.rest() },
            14 => ServerMsg::Output { pane: r.u64()?, bytes: r.rest() },
            15 => ServerMsg::Exited { pane: r.u64()? },
            16 => ServerMsg::Text { req: r.u32()?, text: r.text()? },
            17 => ServerMsg::Panes { req: r.u32()?, panes: r.panes()? },
            18 => ServerMsg::Added { pane: r.u64()?, cols: r.u16()?, rows: r.u16()?, label: r.string()?, cwd: r.string()? },
            19 => ServerMsg::Status { pane: r.u64()?, status: Status::from_u8(r.take(1)?[0]), activity: r.activity()? },
            37 => {
                let sessions = (0..r.u32()?).map(|_| Ok(Shown { name: r.string()?, pids: r.numbers()? })).collect::<io::Result<_>>()?;
                ServerMsg::State { sessions, panes: r.panes()? }
            }
            38 => ServerMsg::Show { pane: r.u64()? },
            39 => ServerMsg::Focused { req: r.u32()?, pids: r.numbers()? },
            40 => ServerMsg::Moving { to: r.text()? },
            41 => ServerMsg::Left { pane: r.u64()? },
            other => return Err(unknown(other)),
        })
    }
}

/// Fails with `InvalidInput`, having written nothing, for a payload the
/// other side would refuse: that would end the connection.
pub async fn write_frame<W: AsyncWrite + Unpin>(w: &mut W, (ty, payload): (u8, Vec<u8>)) -> io::Result<()> {
    if payload.len() > MAX_FRAME {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "frame too large"));
    }
    let mut head = [0u8; 5];
    head[0] = ty;
    head[1..].copy_from_slice(&(payload.len() as u32).to_le_bytes());
    w.write_all(&head).await?;
    w.write_all(&payload).await?;
    w.flush().await
}

pub async fn read_frame<R: AsyncRead + Unpin>(r: &mut R) -> io::Result<(u8, Vec<u8>)> {
    let mut head = [0u8; 5];
    r.read_exact(&mut head).await?;
    let len = u32::from_le_bytes(head[1..].try_into().unwrap()) as usize;
    if len > MAX_FRAME {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "frame too large"));
    }
    let mut payload = vec![0u8; len];
    r.read_exact(&mut payload).await?;
    Ok((head[0], payload))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_message_survives_the_wire() {
        let client = [
            ClientMsg::Hello { version: VERSION, attach: String::new() },
            ClientMsg::Hello { version: VERSION, attach: "work".into() },
            ClientMsg::Sessions { req: 11 },
            ClientMsg::RenameSession { req: 12, name: "1".into(), to: "work \u{11f}".into() },
            ClientMsg::EndSession { name: "work".into() },
            ClientMsg::Spawn { req: 7, cols: 120, rows: 40, command: "pwsh.exe -NoLogo".into(), cwd: String::new(), label: String::new(), session: String::new() },
            ClientMsg::Spawn { req: 8, cols: 80, rows: 24, command: "claude".into(), cwd: r"C:\work\app.worktrees\fix-login".into(), label: "fix-login".into(), session: "work".into() },
            ClientMsg::Attach { pane: 3 },
            ClientMsg::Input { pane: 3, bytes: b"dir\r".to_vec() },
            ClientMsg::Resize { pane: 3, cols: 80, rows: 24, cell_w: 9, cell_h: 18 },
            ClientMsg::Kill { pane: u64::MAX },
            ClientMsg::SetLayout(b"{\"tabs\":[]}".to_vec()),
            ClientMsg::Read { req: 9, pane: 3, lines: 0 },
            ClientMsg::Read { req: 9, pane: 3, lines: 200 },
            ClientMsg::Move { pane: 3, session: "work".into() },
            ClientMsg::MoveTab { panes: vec![3, 4], session: "work".into(), tab: b"{\"name\":\"api\"}".to_vec() },
            ClientMsg::MoveTab { panes: vec![], session: String::new(), tab: vec![] },
            ClientMsg::List { req: 10 },
            ClientMsg::Scrollback { lines: 50_000 },
            ClientMsg::Window { pid: 4120 },
            ClientMsg::Watch,
            ClientMsg::Focus { req: 13, pane: 3 },
            ClientMsg::HandOver { req: 14, force: true, to: "/run/beacon.sock".into(), program: "/opt/beacon".into(), args: vec!["--daemon".into(), String::new()] },
        ];
        for m in client {
            let (ty, p) = m.encode();
            assert_eq!(ClientMsg::decode(ty, &p).unwrap(), m);
        }
        let server = [
            ServerMsg::Hello { version: VERSION, session: "1".into(), layout: vec![1, 2, 3], pending_tabs: vec![vec![4, 5], vec![], vec![6]], lost: vec![PaneInfo { id: 3, label: "fix-login".into(), cwd: r"C:\work".into(), ..Default::default() }], panes: vec![PaneInfo { id: 1, cols: 80, rows: 24, title: "pwsh".into(), status: Status::Busy, label: "fix-login".into(), cwd: r"C:\work".into(), session: "1".into(), ..Default::default() }, PaneInfo { id: 9, cols: 200, rows: 60, title: String::new(), status: Status::Idle, label: String::new(), cwd: String::new(), session: "work".into(), ..Default::default() }] },
            ServerMsg::Hello { version: VERSION, session: String::new(), layout: vec![], pending_tabs: vec![], lost: vec![], panes: vec![] },
            ServerMsg::Sessions { req: 11, sessions: vec![SessionInfo { name: "1".into(), panes: 3, windows: 1, status: Status::Waiting, about: "nvim in notes".into(), idle: 0, shells: vec!["nvim in notes".into(), "cmd.exe".into()], screen: "$ ls\na  b".into(), pids: vec![4120, 7], lost: 2 }, SessionInfo { name: "work".into(), panes: 0, windows: 0, status: Status::Idle, about: String::new(), idle: 4000, shells: Vec::new(), screen: String::new(), pids: Vec::new(), lost: 0 }] },
            ServerMsg::Sessions { req: 12, sessions: vec![] },
            ServerMsg::Renamed { name: "work".into() },
            ServerMsg::Taken { session: "work".into() },
            ServerMsg::Raise,
            ServerMsg::Calling { session: "api".into(), what: "claude in app".into() },
            ServerMsg::Spawned { req: 7, pane: 4 },
            ServerMsg::Error { req: 7, message: "no such program".into() },
            ServerMsg::Replay { pane: 4, cols: 80, rows: 24, bytes: b"\x1b[2Jhello".to_vec() },
            ServerMsg::Output { pane: 4, bytes: vec![0, 255, 27] },
            ServerMsg::Exited { pane: 4 },
            ServerMsg::Text { req: 9, text: "prompt> \u{11f}".into() },
            ServerMsg::Panes { req: 10, panes: vec![PaneInfo { id: 2, cols: 80, rows: 24, title: "top \u{2014} 1".into(), status: Status::Waiting, session: "work".into(), ..Default::default() }] },
            ServerMsg::Status { pane: 2, status: Status::Waiting, activity: Activity { progress: Some(Progress::Paused(40)), message: "Needs you".into(), exit: None } },
            ServerMsg::Status { pane: 2, status: Status::Idle, activity: Activity { progress: Some(Progress::Unknown), message: String::new(), exit: Some(-1) } },
            ServerMsg::State { sessions: vec![Shown { name: "work".into(), pids: vec![4120] }, Shown::default()], panes: vec![PaneInfo { id: 2, about: "cargo in app".into(), activity: Activity { progress: Some(Progress::Failed(9)), message: String::new(), exit: Some(101) }, ..Default::default() }, PaneInfo { id: 3, activity: Activity { progress: Some(Progress::Percent(100)), ..Default::default() }, ..Default::default() }] },
            ServerMsg::State { sessions: vec![], panes: vec![] },
            ServerMsg::Show { pane: 2 },
            ServerMsg::Left { pane: 2 },
            ServerMsg::Moving { to: "/run/beacon.sock".into() },
            ServerMsg::Focused { req: 13, pids: vec![4120] },
            ServerMsg::Added { pane: 5, cols: 100, rows: 30, label: "fix-login".into(), cwd: r"C:\work".into() },
            ServerMsg::Added { pane: 5, cols: 100, rows: 30, label: String::new(), cwd: String::new() },
            ServerMsg::AddedTab { panes: vec![PaneInfo { id: 2, cols: 80, rows: 24, title: "top".into(), status: Status::Busy, label: String::new(), cwd: "/work".into(), session: "work".into(), ..Default::default() }], tab: b"{}".to_vec() },
            ServerMsg::AddedTab { panes: vec![], tab: vec![] },
            ServerMsg::ReplayPart { pane: 4, bytes: b"\x1b[2J".to_vec() },
        ];
        for m in server {
            let (ty, p) = m.encode();
            assert_eq!(ServerMsg::decode(ty, &p).unwrap(), m);
        }
    }

    #[test]
    fn a_frame_the_other_side_would_refuse_is_not_sent() {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let mut wire = Vec::new();
        let refused = rt.block_on(write_frame(&mut wire, (14, vec![0; MAX_FRAME + 1]))).unwrap_err();
        assert_eq!((refused.kind(), wire.len()), (io::ErrorKind::InvalidInput, 0));
        rt.block_on(write_frame(&mut wire, (14, vec![7; 3]))).unwrap();
        assert_eq!(rt.block_on(read_frame(&mut wire.as_slice())).unwrap(), (14, vec![7; 3]));
    }

    #[test]
    fn damaged_messages_are_errors() {
        assert!(ClientMsg::decode(2, &[1, 2, 3]).is_err(), "too short");
        assert!(ClientMsg::decode(99, &[]).is_err(), "unknown type");
        assert!(ServerMsg::decode(10, &[1, 0, 0, 0, 0, 0, 0, 0, 200, 0, 0, 0]).is_err(), "length runs past the end");
        assert!(ServerMsg::decode(12, &[0, 0, 0, 0, 0xff]).is_err(), "bad text");
    }
}
