//! The window's contents: tabs, their sessions, the chrome UI tree, the
//! command palette, and frame composition. Independent of the windowing
//! library so the same code renders on screen and headlessly.

use crate::{
    config::{Config, TerminalConfig},
    panes::{Dir, Move, PaneId, Shape, Tree},
    theme::Theme,
};
use crate::agent;
use crate::settings::{self, Edit, Settings};
use beacon_pty::{Pty, SpawnOptions};
use beacon_vt::{Status, status::{Activity, Progress}};
use beacon_vt::vi::{Vi, ViAnswer, ViKey, ViSelect};
use beacon_render::{CursorInputs, Font, Instance, PaneDraw, PaneSurface, Painter, Renderer};
use beacon_ui::{self as ui, El, Frame, Id, TextInput};
use beacon_vt::{KeyAction, KeyEncoder, KeyInput, MouseAction, MouseButton, MouseEncoder, MouseGeometry, MouseInput, RenderState, SelectGeometry, SelectPoint, Terminal, mods, sys};
use std::{
    io::{Read, Write},
    sync::{Arc, mpsc},
    thread,
};

mod workspace;

/// Most palette rows shown at once.
const PALETTE_ROWS: usize = 9;

// Element ids.
const ID_NEW_TAB: Id = 1;
const ID_DRAG: Id = 2;
const ID_MINIMIZE: Id = 3;
const ID_MAXIMIZE: Id = 4;
const ID_CLOSE: Id = 5;

/// Height of the title bar, in logical pixels (points on macOS).
pub const TITLE_BAR_HEIGHT: f32 = 46.0;
/// Room for the system's window buttons at the left of the title bar on
/// macOS, where Beacon draws none of its own at the right; elsewhere it
/// draws minimise, maximise and close, 46 each.
#[cfg(target_os = "macos")]
const SYSTEM_BUTTONS: (f32, f32) = (crate::macos::BUTTONS_WIDTH, 0.0);
#[cfg(not(target_os = "macos"))]
const SYSTEM_BUTTONS: (f32, f32) = (0.0, 3.0 * 46.0);
const ID_PANE: Id = 6;
const ID_SCRIM: Id = 7;
const ID_PALETTE: Id = 8;
const ID_SETTINGS: Id = 9;
const ID_AGENT_NEW: Id = 10;
const ID_SESSIONS: Id = 11;
const ID_FIND: Id = 12;
const ID_FIND_OLDER: Id = 13;
const ID_FIND_NEWER: Id = 14;
const ID_FIND_CLOSE: Id = 15;
const ID_REVIEW_OPEN: Id = 16;
const ID_REVIEW_GO: Id = 17;
const ID_REVIEW_REFRESH: Id = 18;
const ID_REVIEW_CLOSE: Id = 19;
const ID_REVIEW_MERGE: Id = 20;
const ID_REVIEW_REMOVE: Id = 21;
const ID_REVIEW_ITEM: Id = 7_000_000;
/// The height of a line of a difference, before scaling.
const REVIEW_LINE: f32 = 18.0;
const ID_AGENT: Id = 6_000_000;
const ID_TAB: Id = 1_000;
const ID_TAB_CLOSE: Id = 2_000_000;
const ID_PALETTE_ITEM: Id = 3_000_000;
const ID_NOTICE: Id = 4_000_000;
const ID_SESSION_RENAME: Id = 8_000_000;
const ID_SESSION_END: Id = 9_000_000;
const ID_MENU: Id = 22;
const ID_MENU_RENAME: Id = 23;
const ID_MENU_AUTO: Id = 24;
const ID_MENU_CLOSE: Id = 25;
/// The swatch for no colour, then one for each of `TAB_COLORS`.
const ID_MENU_COLOR: Id = 30;
/// The band of every hue, to pick a colour of one's own from.
const ID_MENU_HUE: Id = 26;
/// The magnifying glass in the title bar, which opens the search.
const ID_FIND_OPEN: Id = 27;
const ID_TAB_LIST: Id = 28;

/// The colours offered for a tab's dot, 0xRRGGBB: strong ones, which
/// stand out on a dark title bar and on a light one.
const TAB_COLORS: [u32; 8] = [0xf04438, 0xf79009, 0xf5c518, 0x17b26a, 0x06aed4, 0x2e90fa, 0x8b5cf6, 0xee46bc];
/// How many steps the band of hues is drawn in.
const HUE_STEPS: usize = 54;

/// The colour of a hue, in degrees, at the strength the band shows it.
fn hue_color(hue: f32) -> u32 {
    let (s, v) = (0.92, 1.0);
    let channel = |n: f32| {
        let k = (n + hue.rem_euclid(360.0) / 60.0) % 6.0;
        ((v - v * s * k.min(4.0 - k).clamp(0.0, 1.0)) * 255.0).round() as u32
    };
    channel(5.0) << 16 | channel(3.0) << 8 | channel(1.0)
}

/// The hue of a colour, in degrees; None for a grey, which has none.
fn hue_of(rgb: u32) -> Option<f32> {
    let [r, g, b] = [(rgb >> 16) as u8 as f32, (rgb >> 8) as u8 as f32, rgb as u8 as f32];
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    if max - min < 1.0 {
        return None;
    }
    let hue = if max == r { (g - b) / (max - min) } else if max == g { 2.0 + (b - r) / (max - min) } else { 4.0 + (r - g) / (max - min) };
    Some((hue * 60.0).rem_euclid(360.0))
}

/// The colour of the dot that says what a shell is doing.
fn status_dot(t: &Theme, status: Status) -> ui::Color {
    match status {
        Status::Waiting => t.waiting,
        Status::Busy => t.accent,
        Status::Idle => [t.text_dim[0], t.text_dim[1], t.text_dim[2], 0.6],
    }
}

/// How far a program is, in a word, and whether it failed; nothing for one
/// that does not say how far: that it works is seen by its dot.
fn progress_words(progress: Progress) -> Option<(String, bool)> {
    Some(match progress {
        Progress::Percent(n) => (format!("{n}%"), false),
        Progress::Paused(n) => (format!("paused {n}%"), false),
        Progress::Failed(n) => (format!("failed {n}%"), true),
        Progress::Unknown => return None,
    })
}

/// A message shown in a corner of the window for a while.
struct Notice {
    lines: Vec<String>,
    error: bool,
    born: std::time::Instant,
}

impl Notice {
    /// How long it shows: an error longer, to be read.
    fn life(&self) -> std::time::Duration {
        std::time::Duration::from_secs(if self.error { 12 } else { 3 })
    }

    fn expired(&self) -> bool {
        self.born.elapsed() >= self.life()
    }
}

/// Break `text` into lines no wider than `max` pixels, at spaces where
/// possible. Line breaks and indentation in the text are kept.
fn wrap(glyphs: &mut beacon_render::Glyphs, text: &str, font: Font, px: f32, max: f32) -> Vec<String> {
    let mut out = Vec::new();
    for paragraph in text.lines() {
        let mut line = String::new();
        for word in paragraph.split_inclusive(' ') {
            if !line.trim().is_empty() && glyphs.measure(format!("{line}{}", word.trim_end()).as_str(), font, px, false).0 > max {
                out.push(std::mem::take(&mut line).trim_end().to_string());
            }
            line.push_str(word);
            // A single word wider than the line is cut where it must be.
            while glyphs.measure(line.trim_end(), font, px, false).0 > max {
                let mut cut = line.trim_end().len();
                while cut > 0 && glyphs.measure(&line[..cut], font, px, false).0 > max {
                    cut = line[..cut].char_indices().next_back().map_or(0, |(i, _)| i);
                }
                if cut == 0 {
                    break;
                }
                let rest = line.split_off(cut);
                out.push(std::mem::replace(&mut line, rest));
            }
        }
        out.push(line.trim_end().to_string());
    }
    out
}

/// Something the user asked for, by click, shortcut or palette.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Action {
    NewTab,
    SelectTab(usize),
    TabList,
    FocusMode,
    VerticalTabs,
    PickPane(PaneId),
    ScrollBottom,
    CopyDirectory,
    CloseTab(usize),
    DismissNotice(usize),
    FontBigger,
    FontSmaller,
    FontReset,
    /// Let the focused pane fill the tab, or put the others back.
    ZoomPane,
    /// Close the tab that is showing.
    CloseCurrentTab,
    Copy,
    Paste,
    ScrollPageUp,
    ScrollPageDown,
    PrevPrompt,
    NextPrompt,
    /// Move a cursor through the focused pane by keys, or stop that.
    ViMode,
    SplitRight,
    SplitDown,
    /// Close the focused pane, and its tab if it was the last one.
    ClosePane,
    FocusPane(Move),
    NextTab,
    PrevTab,
    ToggleShader,
    TogglePalette,
    DragWindow,
    Minimize,
    ToggleMaximize,
    CloseWindow,
    ToggleSettings,
    /// Ask for a name, then start an agent under it.
    NewAgent,
    /// Start the agent named in the prompt.
    StartAgent,
    ToggleSidebar,
    /// Search the focused pane's screen and history.
    Find,
    /// Go to the match before this one, further back in the history.
    FindOlder,
    FindNewer,
    FindClose,
    /// Make the profile at this place in the list the settings.
    LoadProfile(usize),
    /// Bring over the look of the terminal at this place in the list.
    Import(usize),
    /// List the sessions, to go to one, start one or end one.
    Sessions,
    /// Show a new session in this window, leaving the one it shows running.
    NewSession,
    /// As NewSession, under the name typed in the prompt.
    NewNamedSession,
    /// Show the session at this place in the list.
    AttachSession(usize),
    /// Ask whether to end the session at this place in the list.
    EndSession(usize),
    /// End every shell of the session at this place in the list.
    ConfirmEndSession(usize),
    /// Ask for a new name for the session this window shows.
    RenameSession,
    /// Give the session the name typed in the prompt.
    ApplyRename,
    /// Go to an agent's pane, by its place in the sidebar.
    SelectAgent(usize),
    /// Show or hide what the agents have changed.
    Review,
    /// Read the agents' changes again.
    ReviewRefresh,
    /// Show the changes of the agent at this place in the list.
    ReviewPick(usize),
    /// Ask whether to merge the branch of the agent at this place.
    MergeAgent(usize),
    ConfirmMergeAgent(usize),
    /// Ask whether to remove the agent at this place: its pane,
    /// worktree and branch.
    RemoveAgent(usize),
    /// Remove it; true when work that is not merged goes with it.
    ConfirmRemoveAgent(usize, bool),
    /// A merge with conflicts: have the agent at this place settle them
    /// in its branch, or start the merge for the user to settle.
    SettleByAgent(usize),
    SettleByHand(usize),
    /// A merge under way in the main checkout: finish it, or undo it.
    FinishMerge(usize),
    AbortMerge(usize),
    /// Ask for a new name for the session at this place in the list.
    RenameListed(usize),
    /// Ask whether to end the shells a daemon of an earlier version holds.
    EndOlder,
    ConfirmEndOlder,
    /// Go to the next session no other window shows, or the one before.
    NextSession,
    PrevSession,
    /// Go back to the session this window showed before this one.
    LastSession,
    /// Close the window; its session keeps running.
    Detach,
    /// Ask GitHub whether a newer Beacon is out.
    CheckUpdates,
    /// Ask whether to update to the newer Beacon found.
    Update,
    /// Download it, put it in place and start it.
    ConfirmUpdate,
    /// Open the newer release's page.
    OpenRelease,
    /// Ask which session the tab in view should move to.
    MoveTab,
    /// Move it to the session at this place in the list, or to a new
    /// one under the name typed.
    MoveTabTo(usize),
    MoveTabNew,
    /// Give the focused pane a window of its own.
    PaneWindow,
    /// Ask for a machine whose sessions to show in a window of their own,
    /// and open that window.
    Machine,
    OpenMachine,
    /// Start the session the layout at this place in the config describes.
    StartLayout(usize),
    /// Go to a session where a shell is waiting for the user.
    GoWaiting,
    /// Ask for a name for the tab in view, or for the tab of this number.
    RenameTab,
    RenameTabNumbered(usize),
    /// Give the tab asked about the name typed in the prompt.
    ApplyTabName,
    /// Let the tab of this number go by what runs in it again.
    AutoTabName(usize),
    /// Give the dot of the tab of this number a colour, 0xRRGGBB, or
    /// the one it has by itself.
    ColorTab(usize, Option<u32>),
    /// A press on the menu of a tab that picks none of its rows: on
    /// the band of hues it takes the colour there, and the menu stays.
    TabMenuPress,
    /// Put away the menu of a tab.
    CloseTabMenu,
}

/// What a thread working on an agent's repository says when it is done.
enum Job {
    /// What was done, or why it was not, which is true then.
    Done(String, bool),
    /// The agent working in this directory may be removed: its panes
    /// are to close first. True when unmerged work goes with it.
    Leave(String, bool),
    /// The merge of the agent working in this directory did not go
    /// through. True when it was started for the user to settle.
    Stuck(String, agent::Stuck, bool),
    /// What the check for a newer Beacon found; true when it was asked for.
    Checked(Result<Option<crate::update::Release>, String>, bool),
    /// The sessions of the machine on this pipe can be shown, or why not.
    Found(String, Option<String>),
    /// The machine whose sessions this window shows answers again, or
    /// why it never will.
    Reached(Box<std::io::Result<beacon_mux::Client>>),
    /// The newer Beacon is in place, or why it is not.
    Updated(Result<crate::update::Next, String>),
}

/// The view of what the agents have changed.
pub struct Review {
    /// The agent whose changes are shown, by its place in the list.
    selected: usize,
    /// The first line of the difference in view.
    scroll: usize,
    /// The directory of the agent a merge or removal was last asked
    /// about, so that the answer is never applied to another.
    asked: String,
    /// What each agent was doing when last looked at: one that stops
    /// working has its changes read again.
    statuses: Vec<Status>,
    /// What is known of each agent's directory, and which are being read.
    reports: std::collections::HashMap<String, crate::review::Report>,
    pending: std::collections::HashSet<String>,
    tx: std::sync::mpsc::Sender<(String, crate::review::Report)>,
    rx: std::sync::mpsc::Receiver<(String, crate::review::Report)>,
}

/// What the settings dialog needs to know, from the shell's own fields.
macro_rules! settings_cx {
    ($s:ident) => {
        settings::Cx { s: if $s.settings_apart && $s.settings_scale > 0.0 { $s.settings_scale } else { $s.scale }, theme: &$s.theme, config: &$s.config, window: if $s.settings_apart { ($s.settings_size.0 as f32, $s.settings_size.1 as f32) } else { ($s.size.0 as f32, $s.size.1 as f32) }, bindings: &$s.bindings, mono_fonts: &$s.font_lists.0, all_fonts: &$s.font_lists.1, fonts: &$s.fonts, shells: &$s.shells, shaders: &$s.shaders, profiles: &$s.profiles, imports: &$s.imports, file: &$s.config_file }
    };
}

/// Editing and navigation keys the palette understands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditKey {
    Up,
    Down,
    Enter,
    Escape,
    Backspace,
    Delete,
    Left,
    Right,
    Home,
    End,
}

/// The escape sequences that set a terminal's default colours from the theme.
fn theme_colors(theme: &Theme) -> String {
    let mut text = format!("\x1b]10;#{:06x}\x07\x1b]11;#{:06x}\x07", theme.term_fg, theme.term_bg);
    for (n, colour) in theme.palette.iter().enumerate() {
        text.push_str(&format!("\x1b]4;{n};#{colour:06x}\x07"));
    }
    text
}

/// Give a terminal the history length and cursor the settings ask for.
fn apply_terminal(term: &mut Terminal, opts: &TerminalConfig) {
    term.set_scrollback(opts.scrollback as usize);
    let shape = match opts.cursor {
        crate::config::Cursor::Block => beacon_vt::CursorShape::Block,
        crate::config::Cursor::Bar => beacon_vt::CursorShape::Bar,
        crate::config::Cursor::Underline => beacon_vt::CursorShape::Underline,
    };
    term.set_default_cursor(shape, opts.cursor_blink);
}

/// Cursors blink at this pace: on for so long, then off for so long.
const BLINK: std::time::Duration = std::time::Duration::from_millis(530);

/// One shell: PTY, terminal state and the last captured frame.
pub struct Session {
    pub term: Terminal,
    frame: RenderState,
    keys: KeyEncoder,
    mouse: MouseEncoder,
    link: Link,
    writer: Box<dyn Write + Send>,
    grid: (u16, u16),
    /// Works out the status of a shell in this process; the daemon
    /// does it for the shells it holds and reports the result.
    tracker: beacon_vt::status::Tracker,
    status: Status,
    /// What the pane's programs say of their work: how far it is, and how
    /// the last command ended.
    activity: Activity,
    /// The name the pane was started under, for an agent; else empty.
    label: String,
    /// The directory the shell was started in; empty for Beacon's own.
    cwd: String,
    /// The vi mode, while it is on.
    vi: Option<Vi>,
}

/// Write output to a terminal. In the vi mode the text in view stays where
/// it is, and another screen ends the mode.
fn feed(term: &mut Terminal, vi: &mut Option<Vi>, bytes: &[u8]) {
    let Some(mode) = vi else { return term.write(bytes) };
    mode.hold(term, |term| term.write(bytes));
    if !mode.holds(term) {
        *vi = None;
        term.clear_selection();
    }
}

/// Where a session's shell runs.
enum Link {
    /// In this process; it ends with the window.
    Local { pty: Pty, rx: mpsc::Receiver<Vec<u8>> },
    /// In the session daemon; it outlives the window.
    Remote { handle: beacon_mux::PaneHandle, exited: bool },
}

/// The tabs and splits of a window, as kept by the session daemon.
#[derive(serde::Serialize, serde::Deserialize)]
struct SavedLayout {
    active: usize,
    tabs: Vec<SavedTab>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct SavedTab {
    number: usize,
    /// The daemon's id of the focused pane.
    focus: u64,
    /// Leaves are the daemon's pane ids.
    shape: Shape,
    /// The name and the colour the user gave the tab, if any.
    #[serde(default)]
    name: String,
    #[serde(default)]
    rgb: Option<u32>,
}

impl Session {
    fn spawn(cmd: &str, cwd: Option<&std::path::Path>, grid: (u16, u16), theme: &Theme, opts: &TerminalConfig, wake: Arc<dyn Fn() + Send + Sync>) -> std::io::Result<Self> {
        let mut pty = Pty::spawn(&SpawnOptions {
            command_line: cmd.into(),
            cwd: cwd.map(Into::into),
            env: vec![("TERM".into(), "xterm-256color".into()), ("COLORTERM".into(), "truecolor".into())],
            cols: grid.0,
            rows: grid.1,
        })?;
        let mut reader = pty.take_reader().unwrap();
        let writer = pty.take_writer().unwrap();
        let (tx, rx) = mpsc::channel();
        let ended = wake.clone();
        thread::spawn(move || {
            let mut buf = vec![0u8; 64 * 1024];
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                    break;
                }
                wake();
            }
            wake(); // the shell is gone: the window has a pane to close
        });
        // Windows ends no output when the shell ends: its end is waited for.
        if let Some(wait) = pty.exit_watch() {
            let wake = ended.clone();
            thread::spawn(move || {
                wait();
                wake();
            });
        }
        Self::new(Link::Local { pty, rx }, writer, grid, theme, opts)
    }

    /// A session whose shell runs in the daemon. Its screen arrives as a
    /// replay once the daemon answers the attach.
    fn remote(handle: beacon_mux::PaneHandle, grid: (u16, u16), theme: &Theme, opts: &TerminalConfig) -> std::io::Result<Self> {
        Self::new(Link::Remote { handle: handle.clone(), exited: false }, Box::new(handle), grid, theme, opts)
    }

    fn new(link: Link, writer: Box<dyn Write + Send>, grid: (u16, u16), theme: &Theme, opts: &TerminalConfig) -> std::io::Result<Self> {
        let mut term = Terminal::new(grid.0, grid.1).map_err(std::io::Error::other)?;
        apply_terminal(&mut term, opts);
        term.write(theme_colors(theme).as_bytes());
        Ok(Session { term, frame: RenderState::new().map_err(std::io::Error::other)?, keys: KeyEncoder::new().map_err(std::io::Error::other)?, mouse: MouseEncoder::new().map_err(std::io::Error::other)?, link, writer, grid, tracker: Default::default(), status: Status::Idle, activity: Activity::default(), label: String::new(), cwd: String::new(), vi: None })
    }

    /// The daemon's id for this session's pane, if it lives there.
    fn remote_id(&self) -> Option<u64> {
        match &self.link {
            Link::Remote { handle, .. } => Some(handle.pane),
            Link::Local { .. } => None,
        }
    }

    /// End the shell.
    fn kill(&self) {
        match &self.link {
            Link::Local { pty, .. } => {
                let _ = pty.kill();
            }
            Link::Remote { handle, .. } => handle.kill(),
        }
    }

    fn exited(&self) -> bool {
        match &self.link {
            Link::Local { pty, .. } => pty.try_wait().ok().flatten().is_some(),
            Link::Remote { exited, .. } => *exited,
        }
    }

    /// Feed pending PTY output to the terminal. Returns true if any arrived.
    fn pump(&mut self) -> bool {
        let mut any = false;
        if let Link::Local { rx, .. } = &self.link {
            let now = std::time::Instant::now();
            while let Ok(chunk) = rx.try_recv() {
                feed(&mut self.term, &mut self.vi, &chunk);
                self.tracker.output(&chunk, now);
                any = true;
            }
            let status = self.tracker.status(now);
            any |= status != self.status;
            self.status = status;
            if *self.tracker.activity() != self.activity {
                self.activity = self.tracker.activity().clone();
                any = true;
            }
        }
        any
    }

    /// Send bytes to the program.
    fn send(&mut self, bytes: &[u8]) {
        let _ = self.writer.write_all(bytes);
        self.tracker.input(bytes, std::time::Instant::now());
    }

    /// When a local shell's status may change with no output or input.
    fn status_deadline(&self) -> Option<std::time::Instant> {
        matches!(self.link, Link::Local { .. }).then(|| self.tracker.deadline(std::time::Instant::now())).flatten()
    }

    fn resize(&mut self, grid: (u16, u16), cell: (u32, u32)) {
        if grid != self.grid && grid.0 > 0 && grid.1 > 0 {
            self.grid = grid;
            match &self.link {
                Link::Local { pty, .. } => {
                    let _ = pty.resize(grid.0, grid.1);
                }
                Link::Remote { handle, .. } => handle.resize(grid.0, grid.1, cell.0 as u16, cell.1 as u16),
            }
            let _ = self.term.resize(grid.0, grid.1, cell.0, cell.1);
        }
    }

    pub fn key(&mut self, input: &KeyInput<'_>) {
        let mut bytes = Vec::new();
        if self.keys.encode(&self.term, input, &mut bytes).is_ok() && !bytes.is_empty() {
            self.term.scroll_to_bottom(); // typing returns to the live screen
            self.term.clear_selection();
            self.send(&bytes);
        }
    }

    /// Send clipboard text to the program, bracketed if it asked for that.
    fn paste(&mut self, text: &str) {
        let bytes = self.term.encode_paste(text);
        if !bytes.is_empty() {
            self.term.scroll_to_bottom();
            self.send(&bytes);
        }
    }

    /// Report a mouse event to the program. Returns true if it wanted it.
    fn mouse(&mut self, geometry: MouseGeometry, input: &MouseInput) -> bool {
        let mut bytes = Vec::new();
        if self.mouse.encode(&self.term, geometry, input, &mut bytes).is_err() || bytes.is_empty() {
            return false;
        }
        let _ = self.writer.write_all(&bytes); // pointer reports are not an answer to a waiting program
        true
    }

    /// Send text that did not come from a key press (input method commit).
    fn text(&mut self, text: &str) {
        self.send(text.as_bytes());
    }

    /// Take what the daemon sent about this session's pane; a shell of
    /// this process has nothing to do with it.
    fn daemon_event(&mut self, event: &beacon_mux::Event, theme: &Theme, cell: (u32, u32)) {
        use beacon_mux::Event;
        if self.remote_id().is_none() {
            return;
        }
        match event {
            Event::Output { bytes, .. } => feed(&mut self.term, &mut self.vi, bytes),
            Event::Replay { cols, rows, bytes, .. } => {
                // Rebuild at the size the daemon has; the next
                // frame fits the pane and tells the daemon.
                let _ = self.term.resize(*cols, *rows, cell.0, cell.1);
                self.grid = (*cols, *rows);
                self.vi = None; // the screen is made anew
                self.term.write(bytes);
                self.term.write(theme_colors(theme).as_bytes());
            }
            Event::Status { status, activity, .. } => (self.status, self.activity) = (*status, activity.clone()),
            Event::Exited { .. } | Event::Disconnected => {
                if let Link::Remote { exited, .. } = &mut self.link {
                    *exited = true;
                }
            }
            _ => {}
        }
    }
}

/// One terminal pane: its shell plus what is needed to draw it.
struct PaneState {
    session: Session,
    surface: Option<PaneSurface>,
    instances: Vec<Instance>,
    clear: [f32; 3],
    /// Whether `instances` holds a frame to show.
    drawn: bool,
    /// Cursor position and movement, for custom shaders.
    cursor: CursorInputs,
    /// Whether this pane's wait for attention was already announced.
    rang: bool,
    /// The search through this pane, while its bar is open.
    find: Option<Find>,
}

/// A search through a pane: what is typed in its bar and what was found.
struct Find {
    input: TextInput,
    search: beacon_vt::Search,
    /// Whether the search has been through everything there is.
    done: bool,
    /// Whether the text changed and no match was gone to since.
    fresh: bool,
    /// Whether the bar has the keyboard. A click in the terminal gives
    /// it back to the shell and leaves the bar open, with its matches.
    typing: bool,
}

/// Hand a web address, a file or a folder to the program the system
/// opens such things with. Not through a command line: an address can
/// hold anything.
/// Have the daemon of an earlier version give its shells to this one's,
/// unless a window of that version shows some of them.
pub fn bring_earlier(pipe: &str, launch: &beacon_mux::Launch) {
    if pipe != beacon_mux::default_pipe() || beacon_mux::listening(pipe) {
        return;
    }
    for earlier in beacon_mux::willing_daemons() {
        let mut resume = launch.clone();
        resume.args.push("--resume".into());
        match beacon_mux::hand_over(&earlier, &resume, pipe, false) {
            Ok(()) => break,
            Err(e) => eprintln!("beacon: the shells of an earlier version stay with it: {e}"),
        }
    }
}

fn open_with_system(what: impl AsRef<std::ffi::OsStr>) -> std::io::Result<()> {
    let mut command = if cfg!(windows) {
        let mut command = std::process::Command::new("rundll32.exe");
        command.arg("url.dll,FileProtocolHandler");
        command
    } else {
        std::process::Command::new(if cfg!(target_os = "macos") { "open" } else { "xdg-open" })
    };
    let mut child = command.arg(what).stdin(std::process::Stdio::null()).spawn()?;
    // Collect it when it ends, so that it does not linger as a zombie.
    thread::spawn(move || child.wait());
    Ok(())
}

/// Whether Beacon will open `uri`: web and mail addresses only, and
/// nothing that would not survive being handed to another program whole.
fn openable(uri: &str) -> bool {
    let lower = uri.to_ascii_lowercase();
    ["https://", "http://", "ftp://", "mailto:"].iter().any(|scheme| lower.starts_with(scheme)) && !uri.chars().any(|c| c.is_whitespace() || c.is_control() || c == '"')
}

impl PaneState {
    fn new(session: Session) -> Self {
        PaneState { session, surface: None, instances: Vec::new(), clear: [0.0; 3], drawn: false, cursor: CursorInputs::default(), rang: false, find: None }
    }
}

pub struct Tab {
    tree: Tree<PaneState>,
    /// The pane that receives keyboard input.
    focus: PaneId,
    /// Whether the focused pane fills the tab, hiding the others.
    zoomed: bool,
    number: usize,
    /// The name the user gave the tab; empty while it goes by what
    /// runs in it.
    name: String,
    /// The colour the user gave its dot, 0xRRGGBB.
    color: Option<u32>,
}

impl Tab {
    fn new(tree: Tree<PaneState>, focus: PaneId, number: usize) -> Self {
        Tab { tree, focus, zoomed: false, number, name: String::new(), color: None }
    }

    fn session(&self) -> Option<&Session> {
        self.tree.get(self.focus).map(|p| &p.session)
    }

    fn session_mut(&mut self) -> Option<&mut Session> {
        self.tree.get_mut(self.focus).map(|p| &mut p.session)
    }

    fn find(&self) -> Option<&Find> {
        self.tree.get(self.focus)?.find.as_ref()
    }

    fn find_mut(&mut self) -> Option<&mut Find> {
        self.tree.get_mut(self.focus)?.find.as_mut()
    }

    /// The most pressing status among the tab's panes.
    fn status(&self) -> Status {
        self.tree.maximum(|p| p.session.status).unwrap_or_default()
    }

    /// How far the work in the tab is, of the pane whose word weighs most:
    /// one that failed, then one that is paused, then the one with the
    /// most left to do. And whether it failed.
    fn progress(&self) -> Option<(String, bool)> {
        let panes = self.tree.leaves();
        let of = panes.iter().filter_map(|(.., pane)| pane.session.activity.progress);
        of.max_by_key(|progress| match progress {
            Progress::Failed(n) => (3, 100 - n),
            Progress::Paused(n) => (2, 100 - n),
            Progress::Percent(n) => (1, 100 - n),
            Progress::Unknown => (0, 0),
        })
        .and_then(progress_words)
    }

    fn title(&self) -> String {
        if !self.name.is_empty() {
            return self.name.clone();
        }
        self.auto_title()
    }

    /// What the tab is called when the user has not named it.
    fn auto_title(&self) -> String {
        // An agent's tab goes by the agent's name.
        if let Some(label) = self.session().map(|s| &s.label).filter(|l| !l.is_empty()) {
            return label.clone();
        }
        let raw = self.session().and_then(|s| s.term.title()).unwrap_or_else(|| format!("Terminal {}", self.number));
        // Show the last path component of titles such as C:\WINDOWS\system32\cmd.exe.
        raw.rsplit(['\\', '/']).next().filter(|s| !s.is_empty()).unwrap_or(&raw).to_string()
    }
}

#[derive(Default)]
pub struct Palette {
    pub input: TextInput,
    selected: usize,
    wheel_rest: f32,
    mode: Mode,
}

/// What the palette is asking for.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Mode {
    #[default]
    Commands,
    /// A new agent's name.
    Agent,
    /// A session to go to, start or end.
    Sessions,
    /// A new name for this window's session.
    Rename,
    /// Whether to end the session at this place in the list.
    End(usize),
    /// Whether to merge the branch of the agent at this place.
    Merge(usize),
    /// Whether to remove the agent at this place.
    Remove(usize),
    /// What to do about the merge of the agent at this place, which
    /// did not go through.
    Stuck(usize),
    /// Whether to end the shells of an earlier version's daemon.
    Older,
    /// Whether to update to the newer Beacon found.
    Update,
    /// The session the tab in view should move to.
    MoveTab,
    /// A name for a tab.
    RenameTab,
    /// The machine to show sessions of.
    Machine,
}

struct Entry {
    /// A dot before the label, telling what a session's shells are doing.
    dot: Option<Status>,
    label: String,
    /// The shortcut bound to the action, if any.
    hint: String,
    action: Action,
    /// A second line under the label, in a smaller hand.
    detail: String,
    /// The session the row is, by its place in the list: such a row
    /// has its own buttons to rename and end it.
    session: Option<usize>,
}

impl Entry {
    /// A row of only a label, which does `action`.
    fn new(label: impl Into<String>, action: Action) -> Self {
        Entry { dot: None, label: label.into(), hint: String::new(), action, detail: String::new(), session: None }
    }
}

/// Let another window of this program come to the front when it is
/// asked to, which Windows only allows a background window if the one
/// in front says so.
pub(crate) fn allow_foreground() {
    #[cfg(windows)]
    // SAFETY: a plain system call; it fails harmlessly when this
    // process is not the one in front.
    unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(windows_sys::Win32::UI::WindowsAndMessaging::ASFW_ANY);
    }
}

/// How long ago a session was left, in words.
fn left_ago(secs: u32) -> String {
    let some = |n: u32, one: &str, many: &str| if n == 1 { format!("left 1 {one} ago") } else { format!("left {n} {many} ago") };
    match secs {
        0..60 => "left just now".into(),
        60..3600 => format!("left {} min ago", secs / 60),
        3600..86_400 => some(secs / 3600, "hour", "hours"),
        _ => some(secs / 86_400, "day", "days"),
    }
}

/// Every word of the query appears somewhere in the label, ignoring case.
fn matches(query: &str, label: &str) -> bool {
    let label = label.to_lowercase();
    query.split_whitespace().all(|word| label.contains(&word.to_lowercase()))
}

/// How far in from a pane's right edge a press still takes its scrollbar.
const BAR_REACH: f32 = 14.0;

/// Where a pane's scrollbar is drawn: the top of its track and the
/// track's height, then the top of the thumb and the thumb's height.
fn bar_places(rect: ui::Rect, bar: &beacon_vt::Scrollbar, scale: f32) -> (f32, f32, f32, f32) {
    let (top, track) = (rect.y + 4.0 * scale, rect.h - 8.0 * scale);
    let thumb = (track * bar.len as f32 / bar.total as f32).max(24.0 * scale).min(track);
    let y = top + (track - thumb) * bar.offset as f32 / (bar.total - bar.len).max(1) as f32;
    (top, track, y, thumb)
}

pub struct Shell {
    pub tabs: Vec<Tab>,
    pub active: usize,
    pub painter: Painter,
    pub theme: Theme,
    pub palette: Option<Palette>,
    /// The settings dialog, when open, and where it was last drawn.
    pub settings: Option<Settings>,
    settings_advanced: bool,
    settings_frame: Frame,
    /// Whether the dialog is shown in a window of its own, as it is but
    /// in a snapshot; the size of that window, where the pointer is in
    /// it, and what was last drawn there.
    pub settings_apart: bool,
    pub settings_size: (u32, u32),
    /// The scale factor of the window the dialog is in when it has one
    /// of its own, which may be on another screen than the terminal's.
    pub settings_scale: f32,
    pub settings_at: Option<(f32, f32)>,
    settings_quads: Vec<Instance>,
    /// What the settings dialog shows: the settings in effect, the
    /// shortcuts, the file they are saved to, and the installed fonts
    /// (fixed-width, all), listed when the dialog first opens.
    config: Config,
    pub bindings: Vec<crate::keys::Binding>,
    pub config_file: String,
    font_lists: (Vec<String>, Vec<String>),
    /// Installed shells and the shader files beside the config file,
    /// looked up each time the dialog opens.
    shells: Vec<(String, String)>,
    shaders: Vec<String>,
    /// The profiles saved beside the settings file.
    pub profiles: Vec<crate::profiles::Profile>,
    /// Other terminals whose settings were found: name and file.
    pub imports: Vec<(String, String)>,
    /// Whether new shells are started in the session daemon.
    keep_shells: bool,
    /// Whether the window has the keyboard; set by the application.
    pub window_focused: bool,
    /// Panes that began waiting for attention since the last look.
    rings: u32,
    /// Blinking cursors: when the blink last started over, whether a
    /// blinking cursor is on screen, the half of the blink last drawn,
    /// and whether a wake-up for the next half is on its way.
    blink_epoch: std::time::Instant,
    blinking: bool,
    blink_shown: bool,
    blink_timer: Arc<std::sync::atomic::AtomicBool>,
    /// Whether the list of agents is shown beside the panes.
    pub sidebar: bool,
    /// A per-window choice. Reloading settings must not override the shortcut.
    pub focus_mode: bool,
    vertical_tabs: bool,
    rail: workspace::Rail,
    /// The view of the agents' changes, while it is open.
    review: Option<Review>,
    /// Where threads merging or removing an agent report.
    jobs: (std::sync::mpsc::Sender<Job>, std::sync::mpsc::Receiver<Job>),
    /// The merge that did not go through and is being asked about, with
    /// the directory of the agent it is of.
    stuck: Option<(String, agent::Stuck)>,
    /// Set while a thread is waiting to wake the window for a status change.
    status_timer: Arc<std::sync::atomic::AtomicBool>,
    notices: Vec<Notice>,
    /// The configured font, and the user's temporary change to its size.
    font_size: f32,
    fonts: beacon_render::Fonts,
    font_zoom: f32,
    notice_frame: Frame,
    /// The session daemon, when shells are kept there.
    mux: Option<beacon_mux::Client>,
    /// Where the daemon is and how to start it, once that is known.
    mux_at: Option<(String, beacon_mux::Launch)>,
    /// What looks for a machine again ends when this does.
    alive: std::sync::Arc<()>,
    /// The pipe on another machine to open a window for.
    machine_window: Option<String>,
    /// The session to ask the daemon for: a name, or one of its two asks.
    pub attach: String,
    /// The session this window shows; empty without the daemon.
    session_name: String,
    /// The sessions there were when the list was last opened.
    sessions: Vec<beacon_mux::SessionInfo>,
    /// The session a new name is being asked for; empty for this window's.
    renaming: String,
    /// The tab a name is being asked for, by its number.
    naming: usize,
    /// The menu of a tab, after a right click on it: the tab's number,
    /// and where the menu's corner is.
    tab_menu: Option<(usize, (f32, f32))>,
    menu_frame: Frame,
    /// The pointer holds the band of hues in that menu.
    hue_drag: bool,
    /// Daemons of earlier versions that still run, by their pipes.
    older: Vec<String>,
    /// The pipe of the daemon that is about to have this one's shells.
    moving: Option<String>,
    /// A newer release, when a check found one.
    update: Option<crate::update::Release>,
    /// A check or an update is under way.
    updating: bool,
    /// Whether this copy can update itself, and whether doing so ends
    /// the shells the daemon keeps: found when the question is put.
    update_how: Option<(bool, bool)>,
    /// The update is in place: what to start once the window has closed.
    restart: Option<crate::update::Next>,
    /// The session this window showed before the one it shows.
    last_session: String,
    /// Sessions no window shows where a shell is waiting for the user.
    calling: Vec<String>,
    /// Set when another window asked for this one's session.
    raise: bool,
    /// The layout last given to the daemon.
    saved_layout: Vec<u8>,
    /// Shortcut text shown beside palette commands, by action.
    pub hints: std::collections::HashMap<Action, String>,
    chrome: Vec<Instance>,
    overlay: Vec<Instance>,
    frame: Frame,
    overlay_frame: Frame,
    find_frame: Frame,
    /// The link under the pointer while Ctrl is held.
    link: Option<beacon_vt::Link>,
    pub pointer: Option<(f32, f32)>,
    pub tab_drag: Option<(usize, (f32, f32))>,
    /// Where the focused pane was drawn in the last frame.
    pane_rect: ui::Rect,
    /// The divider being dragged, if any, and the number of its tab:
    /// another tab's dividers go by the same ids.
    divider_drag: Option<(usize, u64)>,
    /// The number of the tab the last frame showed, whose panes hold
    /// what they were drawn into; 0 before the first frame.
    shown: usize,
    /// Whether the tabs or panes may have changed since the daemon was
    /// last told how they are arranged.
    layout_stale: bool,
    /// What an input method is composing for the terminal, not yet text.
    preedit: String,
    /// The last frame lacked glyphs and is to be drawn again.
    again: bool,
    /// Where the focused pane's cursor was drawn in the last frame, for
    /// an input method to put its candidates by, and where it was told.
    ime_at: Option<ui::Rect>,
    ime_told: Option<ui::Rect>,
    /// The pane whose scrollbar is being dragged, and how far under the
    /// top of its thumb the pointer holds it.
    bar_drag: Option<(PaneId, f32)>,
    next_pane: PaneId,
    /// Mouse buttons currently held down, a bit for each.
    buttons_down: u32,
    /// The program in the pane was sent a press whose release is to come.
    grabbed: bool,
    /// Fraction of a row left over from smooth wheel scrolling.
    wheel_rest: f32,
    /// A selection drag is in progress.
    selecting: bool,
    last_autoscroll: std::time::Instant,
    /// Start of the monotonic clock used to time double clicks.
    epoch: std::time::Instant,
    pub shader_on: bool,
    /// Opacity of the window and terminal background, 0.0 to 1.0.
    pub opacity: f32,
    /// Opacity of the active tab's highlight, 0.0 to 1.0.
    pub tab_opacity: f32,
    pub maximized: bool,
    /// Physical pixels per logical pixel.
    scale: f32,
    /// Space between the pane's edge and the terminal grid, logical pixels.
    padding: f32,
    size: (u32, u32),
    default_cmd: String,
    wake: Arc<dyn Fn() + Send + Sync>,
    next_number: usize,
}

impl Shell {
    pub fn new(config: &Config, scale: f32, wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        let theme = config.theme();
        let mut painter = Painter::new(config.font.size * scale, config.fonts());
        painter.selection = beacon_vt::Rgb { r: (theme.selection >> 16) as u8, g: (theme.selection >> 8) as u8, b: theme.selection as u8 };
        painter.min_contrast = config.theme.minimum_contrast;
        Shell {
            tabs: Vec::new(),
            active: 0,
            painter,
            theme,
            palette: None,
            settings: None,
            settings_advanced: false,
            settings_frame: Frame::default(),
            settings_apart: false,
            settings_size: (0, 0),
            settings_scale: 0.0,
            settings_at: None,
            settings_quads: Vec::new(),
            config: config.clone(),
            bindings: Vec::new(),
            config_file: String::new(),
            font_lists: Default::default(),
            shells: Vec::new(),
            shaders: Vec::new(),
            profiles: Vec::new(),
            imports: Vec::new(),
            keep_shells: false,
            window_focused: true,
            rings: 0,
            blink_epoch: std::time::Instant::now(),
            blinking: false,
            blink_shown: true,
            blink_timer: Default::default(),
            status_timer: Default::default(),
            sidebar: false,
            focus_mode: config.window.focus_mode,
            vertical_tabs: config.window.vertical_tabs,
            rail: Default::default(),
            review: None,
            jobs: std::sync::mpsc::channel(),
            stuck: None,
            notices: Vec::new(),
            font_size: config.font.size,
            fonts: config.fonts(),
            font_zoom: 0.0,
            notice_frame: Frame::default(),
            mux: None,
            mux_at: None,
            alive: Default::default(),
            machine_window: None,
            attach: beacon_mux::ATTACH_AUTO.into(),
            session_name: String::new(),
            sessions: Vec::new(),
            renaming: String::new(),
            older: Vec::new(),
            moving: None,
            update: None,
            updating: false,
            update_how: None,
            restart: None,
            last_session: String::new(),
            calling: Vec::new(),
            raise: false,
            saved_layout: Vec::new(),
            hints: Default::default(),
            chrome: Vec::new(),
            overlay: Vec::new(),
            frame: Frame::default(),
            overlay_frame: Frame::default(),
            find_frame: Frame::default(),
            naming: 0,
            tab_menu: None,
            hue_drag: false,
            menu_frame: Frame::default(),
            link: None,
            pointer: None,
            tab_drag: None,
            pane_rect: ui::Rect::default(),
            divider_drag: None,
            shown: 0,
            layout_stale: true,
            preedit: String::new(),
            again: false,
            ime_at: None,
            ime_told: None,
            bar_drag: None,
            next_pane: 1,
            buttons_down: 0,
            grabbed: false,
            wheel_rest: 0.0,
            selecting: false,
            last_autoscroll: std::time::Instant::now(),
            epoch: std::time::Instant::now(),
            shader_on: config.window.shader,
            opacity: config.window.opacity,
            tab_opacity: config.window.tab_opacity,
            maximized: false,
            scale,
            padding: config.window.padding,
            size: (0, 0),
            default_cmd: config.shell.clone(),
            wake,
            next_number: 1,
        }
    }

    /// Take up changed settings. `fonts` says whether the fonts changed,
    /// which means measuring and drawing every glyph again.
    pub fn apply_config(&mut self, config: &Config, fonts: bool) {
        // History length and cursor reach the terminals that are open.
        if config.terminal != self.config.terminal {
            for tab in &mut self.tabs {
                for (_, _, pane) in tab.tree.leaves_mut() {
                    apply_terminal(&mut pane.session.term, &config.terminal);
                }
            }
            if let Some(mux) = &self.mux {
                mux.set_scrollback(config.terminal.scrollback);
            }
        }
        if self.config.window.vertical_tabs != config.window.vertical_tabs {
            self.vertical_tabs = config.window.vertical_tabs;
            self.sidebar = false;
        }
        self.config = config.clone();
        self.theme = config.theme();
        if fonts {
            self.font_size = config.font.size;
            self.fonts = config.fonts();
            self.rebuild_painter(true);
        }
        let sel = self.theme.selection;
        self.painter.selection = beacon_vt::Rgb { r: (sel >> 16) as u8, g: (sel >> 8) as u8, b: sel as u8 };
        self.painter.min_contrast = config.theme.minimum_contrast;
        self.shader_on = config.window.shader;
        self.opacity = config.window.opacity;
        self.tab_opacity = config.window.tab_opacity;
        self.padding = config.window.padding;
        self.default_cmd = config.shell.clone();
        // Running terminals take the new default colours too.
        let colors = theme_colors(&self.theme);
        for tab in &mut self.tabs {
            for (_, _, pane) in tab.tree.leaves_mut() {
                pane.session.term.write(colors.as_bytes());
            }
        }
    }

    /// Show a message in the corner of the window: errors for a while,
    /// other messages briefly. Clicking one dismisses it.
    pub fn notify(&mut self, text: &str, error: bool) {
        let s = self.scale;
        let room = (self.notice_width() - 46.0 * s).max(40.0 * s);
        let font = if error { Font::Mono } else { Font::Ui };
        let mut lines = wrap(&mut self.painter.glyphs, text, font, 12.0 * s, room);
        if lines.len() > 12 {
            lines.truncate(12);
            lines.push("\u{2026}".into());
        }
        let notice = Notice { lines, error, born: std::time::Instant::now() };
        // Nothing moves while a notice shows: the window is woken when
        // its time is up, and draws no frames for it until then.
        let (life, wake) = (notice.life(), self.wake.clone());
        thread::spawn(move || {
            thread::sleep(life + std::time::Duration::from_millis(20));
            wake();
        });
        self.notices.push(notice);
        if self.notices.len() > 4 {
            self.notices.remove(0);
        }
    }

    pub fn dismiss_notice(&mut self, index: usize) {
        if index < self.notices.len() {
            self.notices.remove(index);
        }
    }

    fn notice_width(&self) -> f32 {
        let s = self.scale;
        let window = if self.size.0 == 0 { 1100.0 * s } else { self.size.0 as f32 };
        (460.0 * s).min(window - 32.0 * s).max(120.0 * s)
    }

    fn notices_tree(&self) -> El {
        let (s, t) = (self.scale, &self.theme);
        let cards = self.notices.iter().enumerate().map(|(i, n)| {
            let font = if n.error { Font::Mono } else { Font::Ui };
            let lines = ui::col().gap(3.0 * s).children(n.lines.iter().map(|l| ui::text(if l.is_empty() { " " } else { l.as_str() }, 12.0 * s, t.text).font(font)));
            let dot = El::default().w(8.0 * s).h(8.0 * s).radius(4.0 * s).bg(if n.error { t.danger } else { t.accent });
            ui::row().id(ID_NOTICE + i as Id).w(self.notice_width()).pad(14.0 * s, 12.0 * s).gap(12.0 * s).bg(t.panel).hover_bg(t.hover).radius(8.0 * s).border(1.0, t.panel_border).child(dot).child(lines)
        });
        ui::col().pad(16.0 * s, 16.0 * s).child(ui::spacer()).child(ui::row().child(ui::spacer()).child(ui::col().gap(8.0 * s).children(cards)))
    }

    /// Start a shell where the focused pane is, if that is known.
    fn spawn_pane(&mut self, cmd: Option<&str>) -> Option<(PaneId, PaneState)> {
        let dir = if self.machine().is_some() { self.dir_there() } else { self.pane_dir() };
        self.spawn_pane_in(cmd, dir.as_deref(), "")
    }

    /// Start a shell in the directory `cwd`, under the name `label`.
    fn spawn_pane_in(&mut self, cmd: Option<&str>, cwd: Option<&std::path::Path>, label: &str) -> Option<(PaneId, PaneState)> {
        let grid = self.tabs.get(self.active).and_then(|t| t.session()).map_or((80, 24), |s| s.grid);
        if let Some(machine) = self.machine().filter(|_| self.mux.is_none()) {
            let said = format!("There is no connection to {machine}, so no shell can be started there.");
            self.notify(&said, true);
            return None;
        }
        // Another machine has a shell of its own, and says how to start it.
        let theirs = self.mux.as_ref().and_then(|mux| mux.shell.clone()).filter(|_| self.keep_shells);
        let cmd = cmd.or(theirs.as_deref()).unwrap_or(&self.default_cmd);
        let cmd = &if theirs.is_some() { cmd.to_string() } else if self.config.terminal.shell_integration { crate::integration::integrate(cmd) } else { cmd.to_string() };
        // Shells already in the daemon stay there when keeping is switched
        // off; only where new ones start changes.
        let session = match self.mux.as_mut().filter(|_| self.keep_shells) {
            Some(mux) => mux.spawn_wait_in(cmd, grid.0, grid.1, &cwd.map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(), label).and_then(|pane| {
                mux.attach(pane);
                Session::remote(mux.handle(pane), grid, &self.theme, &self.config.terminal)
            }),
            None => Session::spawn(cmd, cwd, grid, &self.theme, &self.config.terminal, self.wake.clone()),
        };
        match session {
            Ok(mut session) => {
                session.label = label.to_string();
                session.cwd = cwd.map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
                let id = self.next_pane;
                self.next_pane += 1;
                Some((id, PaneState::new(session)))
            }
            Err(e) => {
                eprintln!("beacon: could not start shell: {e}");
                self.notify(&format!("Could not start the shell: {e}"), true);
                None
            }
        }
    }

    /// Keep shells in the session daemon from now on, starting it if it
    /// is not running. On failure shells stay in this process.
    pub fn connect_sessions(&mut self, pipe: &str, launch: beacon_mux::Launch) {
        self.mux_at = Some((pipe.to_string(), launch.clone()));
        allow_foreground();
        bring_earlier(pipe, &launch);
        match beacon_mux::Client::connect_as(pipe, Some(launch.clone()), &self.attach, self.wake.clone()) {
            // The session asked for is on show: its window comes
            // forward, and this one starts a session of its own.
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && self.attach != beacon_mux::ATTACH_NEW => {
                let asked = std::mem::replace(&mut self.attach, beacon_mux::ATTACH_NEW.into());
                self.connect_sessions(pipe, launch);
                self.notify(&format!("Session {asked} is open in another window, which was asked to come forward.\nThis window shows a new session."), false);
            }
            Ok(client) => {
                client.set_scrollback(self.config.terminal.scrollback);
                self.session_name = client.session.clone();
                self.mux = Some(client);
                self.keep_shells = true;
                // Shells an earlier version left running are not this
                // daemon's to show; say that they are there.
                if pipe == beacon_mux::default_pipe() {
                    self.older = beacon_mux::older_daemons();
                    if !self.older.is_empty() {
                        self.notify("An earlier version of Beacon still has shells running, which this version cannot show.\nTo end them, choose \u{201c}End the earlier version\u{2019}s shells\u{201d} in the command palette.", false);
                    }
                }
            }
            Err(e) if self.machine().is_some() => {
                let said = format!("Could not show the sessions of {}: {e}\nThis window has a shell of this computer.", self.machine().unwrap_or_default());
                eprintln!("beacon: {said}");
                self.mux_at = None;
                self.notify(&said, true);
            }
            Err(e) => {
                eprintln!("beacon: session daemon: {e}");
                self.notify(&format!("Could not reach the session daemon: {e}\nShells will end with this window."), true);
            }
        }
    }

    /// Start or stop keeping new shells in the session daemon, while the
    /// window is open. Shells that are running stay where they are: one
    /// started in this window ends with it, one in the daemon lives on.
    pub fn set_persist(&mut self, on: bool, pipe: &str, launch: beacon_mux::Launch) {
        if !on || self.mux.is_some() {
            self.keep_shells = on && self.mux.is_some();
            return;
        }
        self.connect_sessions(pipe, launch);
        // The tabs an earlier window left in the daemon come after this
        // window's own, which keeps the one it shows.
        let active = self.active;
        self.restore_sessions();
        self.active = active.min(self.tabs.len().saturating_sub(1));
    }

    /// Start new shells for the panes the session had when the daemon
    /// before this one went, with the computer for one: each where the old
    /// one was, under its name. Returns them by the numbers the old had.
    fn start_lost(&mut self) -> std::collections::HashMap<u64, (PaneId, PaneState)> {
        let lost = self.mux.as_mut().map(|mux| std::mem::take(&mut mux.lost)).unwrap_or_default();
        let mut made = std::collections::HashMap::new();
        let mut missing: Vec<String> = Vec::new();
        for gone in &lost {
            let dir = Some(std::path::Path::new(&gone.cwd)).filter(|dir| !dir.as_os_str().is_empty());
            // (Of another machine's only that machine could say.)
            let there = dir.filter(|dir| self.machine().is_some() || dir.is_dir());
            if dir.is_some() && there.is_none() && !missing.contains(&gone.cwd) {
                missing.push(gone.cwd.clone());
            }
            if let Some(pane) = self.spawn_pane_in(None, there, &gone.label) {
                made.insert(gone.id, pane);
            }
        }
        if !lost.is_empty() {
            let gone = if missing.is_empty() { String::new() } else { format!("\nNo longer there, so begun elsewhere: {}", missing.join(", ")) };
            self.notify(&format!("Session {} is back as it was, with new shells in it.{gone}", self.session_name), false);
        }
        made
    }

    /// Bring back the tabs and panes the daemon still has. Panes are
    /// arranged as the last window left them; any the saved layout does
    /// not mention get a tab each. Returns whether there was anything.
    pub fn restore_sessions(&mut self) -> bool {
        let started = self.start_lost();
        let Some(mux) = self.mux.take() else { return false };
        let saved: Option<SavedLayout> = serde_json::from_slice(&mux.layout).ok();
        let active = saved.as_ref().map_or(0, |saved| saved.active);
        // Tabs moved here while no window showed the session come after
        // those the last window left.
        let moved = mux.pending_tabs.iter().filter_map(|tab| serde_json::from_slice(tab).ok());
        let tabs = saved.map(|saved| saved.tabs).unwrap_or_default().into_iter().chain(moved).collect();
        self.adopt_tabs(&mux, mux.panes.clone(), started, tabs);
        self.active = active.min(self.tabs.len().saturating_sub(1));
        self.mux = Some(mux);
        !self.tabs.is_empty()
    }

    /// Give the daemon's panes `alive` tabs in this window: arranged as
    /// `tabs` say, for those they mention, and a tab each for the rest.
    /// `started` are panes this window has already, by the numbers the
    /// daemon's had that they take the places of.
    fn adopt_tabs(&mut self, mux: &beacon_mux::Client, mut alive: Vec<beacon_mux::PaneInfo>, mut started: std::collections::HashMap<u64, (PaneId, PaneState)>, tabs: Vec<SavedTab>) {
        let (theme, opts, mut next_pane) = (self.theme.clone(), self.config.terminal.clone(), self.next_pane);
        let mut adopt = |remote: u64, alive: &mut Vec<beacon_mux::PaneInfo>| {
            let info = alive.remove(alive.iter().position(|p| p.id == remote)?);
            let mut session = Session::remote(mux.handle(info.id), (info.cols, info.rows), &theme, &opts).ok()?;
            session.label = info.label.clone();
            session.cwd = info.cwd.clone();
            // The daemon tells of changes alone: how it is now came with the list.
            (session.status, session.activity) = (info.status, info.activity.clone());
            mux.attach(info.id);
            next_pane += 1;
            // One that waits since before the window came does not ring for it.
            let rang = info.status == Status::Waiting;
            Some((next_pane - 1, PaneState { rang, ..PaneState::new(session) }))
        };
        for tab in tabs {
            let mut focus = None;
            let tree = Tree::from_shape(&tab.shape, |remote| {
                let made = started.remove(&remote).or_else(|| adopt(remote, &mut alive))?;
                if remote == tab.focus {
                    focus = Some(made.0);
                }
                Some(made)
            });
            if let Some(tree) = tree {
                let focus = focus.or(tree.first()).unwrap_or(0);
                self.tabs.push(Tab { name: tab.name, color: tab.rgb.map(|c| c & 0xff_ffff), ..Tab::new(tree, focus, tab.number) });
            }
        }
        // The numbers the saved tabs have are taken: the rest count on from them.
        self.next_number = self.tabs.iter().map(|t| t.number + 1).max().unwrap_or(1).max(self.next_number);
        for info in alive.clone() {
            if let Some((id, pane)) = adopt(info.id, &mut alive) {
                self.push_tab(id, pane);
            }
        }
        let mut started: Vec<_> = started.into_iter().collect();
        started.sort_by_key(|(was, _)| *was);
        for (_, (id, pane)) in started {
            self.push_tab(id, pane);
        }
        self.next_pane = next_pane;
        self.unique_numbers();
    }

    // ----------------------------------------------------------- sessions

    /// The other machine whose sessions this window shows, if it does.
    pub fn machine(&self) -> Option<&str> {
        self.mux_at.as_ref().and_then(|(pipe, _)| beacon_mux::machine_of(pipe))
    }

    /// Say that `what` is only done with what is on this computer, when
    /// the window shows another's sessions.
    fn only_here(&mut self, what: &str) -> bool {
        let Some(machine) = self.machine() else { return false };
        let said = format!("{what} is for the repositories of this computer, and this window shows the sessions of {machine}.");
        self.notify(&said, false);
        true
    }

    /// Ask for a machine whose sessions to show.
    pub fn prompt_machine(&mut self) {
        self.close_settings_inside();
        self.palette = Some(Palette { mode: Mode::Machine, ..Palette::default() });
    }

    /// See whether `machine` has sessions to show, and open a window for
    /// them. It may take a while to answer, or not do so at all.
    pub fn look_for(&mut self, machine: &str) {
        let Some(pipe) = beacon_mux::pipe_on(machine) else { return self.notify(&format!("\u{201c}{}\u{201d} is not the name of a machine as ssh takes one.", machine.trim()), true) };
        self.notify(&format!("Connecting to {}\u{2026}", machine.trim()), false);
        self.job(move || {
            let problem = beacon_mux::Client::connect(&pipe, None, std::sync::Arc::new(|| {})).err().map(|e| e.to_string());
            Job::Found(pipe, problem)
        });
    }

    /// The pipe on another machine to open a window for, once.
    pub fn take_machine_window(&mut self) -> Option<String> {
        self.machine_window.take()
    }

    /// The connection to the machine whose sessions this window shows is gone.
    fn lost_machine(&mut self) {
        let machine = self.machine().unwrap_or_default().to_string();
        (self.mux, self.moving) = (None, None);
        self.notify(&format!("The connection to {machine} was lost. Its shells run on there, and this window goes on with them when {machine} answers again."), true);
        self.reach_again();
    }

    /// Look for the machine whose sessions this window shows until it
    /// answers again, for as long as the window is there.
    fn reach_again(&mut self) {
        let Some((pipe, _)) = self.mux_at.clone() else { return };
        let (session, wake, alive) = (self.session_name.clone(), self.wake.clone(), std::sync::Arc::downgrade(&self.alive));
        self.job(move || {
            let mut pause = 1;
            loop {
                let client = beacon_mux::Client::connect_as(&pipe, None, &session, wake.clone());
                // (The session may count as shown by this very window
                // until it is noticed there that its connection is gone.)
                let over = match &client {
                    Ok(_) => true,
                    Err(e) => e.kind() == std::io::ErrorKind::Unsupported,
                };
                if over || alive.strong_count() == 0 {
                    return Job::Reached(Box::new(client));
                }
                std::thread::sleep(std::time::Duration::from_secs(pause));
                pause = (pause * 2).min(20);
            }
        });
    }

    /// What came of it.
    fn reached(&mut self, client: std::io::Result<beacon_mux::Client>) {
        let machine = self.machine().unwrap_or_default().to_string();
        match client {
            Ok(client) => {
                let active = self.active;
                self.show_session_of(client);
                self.active = active.min(self.tabs.len().saturating_sub(1));
                self.notify(&format!("Connected to {machine} again."), false);
            }
            Err(e) => self.notify(&format!("The sessions of {machine} cannot be shown any more: {e}"), true),
        }
    }

    /// The name of the session this window shows, if it shows one.
    pub fn session_name(&self) -> Option<&str> {
        self.persistent().then_some(self.session_name.as_str())
    }

    /// Ask the daemon what sessions there are. Says why when it cannot.
    fn refresh_sessions(&mut self) -> bool {
        let keep = self.keep_shells;
        match self.mux.as_mut().filter(|_| keep).map(|mux| mux.sessions()) {
            Some(Ok(sessions)) => {
                // A call is over once a window shows the session or its shell stopped waiting.
                self.calling.retain(|name| sessions.iter().any(|s| s.name == *name && s.windows == 0 && s.status == Status::Waiting));
                self.sessions = sessions;
                true
            }
            Some(Err(e)) => {
                self.notify(&format!("Could not list the sessions: {e}"), true);
                false
            }
            None if self.machine().is_some() => {
                let said = format!("There is no connection to {} at the moment.", self.machine().unwrap_or_default());
                self.notify(&said, true);
                false
            }
            None => {
                self.notify("Sessions need shells that keep running when the window closes.\nTurn that on under Settings, Sessions.", false);
                false
            }
        }
    }

    /// Show the list of sessions.
    pub fn prompt_sessions(&mut self) {
        if self.refresh_sessions() {
            self.close_settings_inside();
            self.palette = Some(Palette { mode: Mode::Sessions, ..Palette::default() });
        }
    }

    /// Ask for a new name for this window's session.
    pub fn prompt_rename(&mut self) {
        if self.refresh_sessions() {
            self.close_settings_inside();
            self.renaming.clear();
            self.palette = Some(Palette { mode: Mode::Rename, ..Palette::default() });
        }
    }

    /// Ask for a new name for the session at `index` of the list.
    pub fn prompt_rename_listed(&mut self, index: usize) {
        if let Some(name) = self.sessions.get(index).map(|s| s.name.clone()) {
            self.renaming = name;
            self.palette = Some(Palette { mode: Mode::Rename, ..Palette::default() });
        }
    }

    /// The session a new name is being asked for.
    fn renamed(&self) -> &str {
        if self.renaming.is_empty() { &self.session_name } else { &self.renaming }
    }

    /// Give the session asked about (this window's, unless another was
    /// picked from the list) the name `to`.
    pub fn rename_session(&mut self, to: &str) {
        let (from, to) = (self.renamed().to_string(), to.trim().to_string());
        self.renaming.clear();
        match self.mux.as_mut().map(|mux| mux.rename_session(&from, &to)) {
            Some(Ok(_)) if from == self.session_name => self.session_name = to,
            Some(Ok(_)) => {}
            Some(Err(e)) => self.notify(&format!("Could not rename the session: {e}"), true),
            None => {}
        }
    }

    /// Ask whether to end the shells of an earlier version's daemon.
    pub fn prompt_older(&mut self) {
        if !self.older.is_empty() {
            self.palette = Some(Palette { mode: Mode::Older, ..Palette::default() });
        }
    }

    /// End the daemons of earlier versions, and their shells with them.
    pub fn end_older(&mut self) {
        self.palette = None;
        let pipes = std::mem::take(&mut self.older);
        self.job(move || {
            let failed: Vec<String> = pipes.iter().filter_map(|pipe| beacon_mux::end_daemon(pipe).err().map(|e| e.to_string())).collect();
            if failed.is_empty() { Job::Done("The earlier version\u{2019}s shells have ended.".into(), false) } else { Job::Done(format!("Could not end the earlier version\u{2019}s shells: {}", failed.join("; ")), true) }
        });
    }

    /// Look for a newer Beacon on a thread of its own: once a day when the
    /// settings allow, or now when `asked`.
    pub fn check_updates(&mut self, asked: bool) {
        if self.updating {
            if asked {
                self.notify("Beacon is already looking for an update.", false);
            }
            return;
        }
        let dir = std::path::Path::new(&self.config_file).parent().map(std::path::Path::to_path_buf);
        if !asked && (!self.config.updates.check || dir.as_deref().is_none_or(|d| !crate::update::due(d))) {
            return;
        }
        if let Some(dir) = &dir {
            crate::update::stamp(dir);
        }
        self.updating = true;
        self.job(move || Job::Checked(crate::update::check(), asked));
    }

    fn checked(&mut self, found: Result<Option<crate::update::Release>, String>, asked: bool) {
        self.updating = false;
        match found {
            // Asked for from the palette, which is still open: on to
            // the question of updating, with no need to open it again.
            Ok(Some(release)) if asked && self.palette.as_ref().is_some_and(|p| p.mode == Mode::Commands) => {
                self.notify(&format!("Beacon {} is out.", release.version), false);
                self.update = Some(release);
                self.prompt_update();
            }
            Ok(Some(release)) => {
                let palette = self.hints.get(&Action::TogglePalette).cloned().unwrap_or_else(|| "the command palette".into());
                self.notify(&format!("Beacon {} is out. To update: {palette}, then \u{201c}Update Beacon\u{201d}.", release.version), false);
                self.update = Some(release);
            }
            Ok(None) if asked => self.notify(&format!("Beacon {} is the latest version.", crate::update::CURRENT), false),
            Ok(None) => {}
            Err(e) if asked => self.notify(&format!("Could not look for an update: {e}"), true),
            // A check of its own that failed is tried again tomorrow.
            Err(_) => {}
        }
    }

    /// Ask whether to update to the release found; look for one first if
    /// none has been.
    pub fn prompt_update(&mut self) {
        if self.update.is_none() {
            return self.check_updates(true);
        }
        let kind = self.self_update();
        // Found once, here: the list is put together for every frame.
        self.update_how = Some((kind.is_ok(), matches!(kind, Ok(crate::update::Install::WindowsInstaller(_))) && beacon_mux::listening(&beacon_mux::default_pipe())));
        if let Err(how) = kind {
            self.notify(&how, false);
        }
        self.palette = Some(Palette { mode: Mode::Update, ..Palette::default() });
    }

    /// How this copy is updated, or what to tell the user instead.
    fn self_update(&self) -> Result<crate::update::Install, String> {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let exe = std::fs::canonicalize(&exe).unwrap_or(exe);
        match crate::update::install_kind(&exe) {
            crate::update::Install::Elsewhere(how) => Err(how),
            kind => Ok(kind),
        }
    }

    /// Download the newer Beacon, check it and put it in place.
    pub fn update_now(&mut self) {
        self.palette = None;
        let (Some(release), Ok(kind)) = (self.update.clone(), self.self_update()) else { return };
        if self.updating {
            return;
        }
        // The session daemon ends only once the download is checked and
        // this window has closed: see update::finish.
        self.updating = true;
        self.notify(&format!("Downloading Beacon {}\u{2026}", release.version), false);
        self.job(move || Job::Updated(crate::update::install(&release, &kind)));
    }

    pub fn open_release(&mut self) {
        let page = self.update.as_ref().map_or_else(|| format!("https://github.com/{}/releases/latest", crate::update::REPO), |r| r.page.clone());
        if let Err(e) = open_with_system(&page) {
            self.notify(&format!("Could not open {page}: {e}"), true);
        }
    }

    /// What to start once this window has closed, when an update is in place.
    pub fn take_restart(&mut self) -> Option<crate::update::Next> {
        self.restart.take()
    }

    /// Show another session in this window: one by name, or one of the
    /// daemon's two asks. The session shown until now keeps running,
    /// with its tabs as they are, for a window to come back to.
    pub fn switch_session(&mut self, attach: &str) {
        if !self.refresh_sessions() || attach == self.session_name {
            return;
        }
        let Some((pipe, launch)) = self.mux_at.clone() else { return };
        self.save_layout();
        allow_foreground();
        // The session this window has just left may still count as
        // shown, until the daemon has seen the window go: it is asked for
        // again for a moment before that is believed.
        let mut tries = if attach == self.last_session { 20 } else { 0 };
        let client = loop {
            match beacon_mux::Client::connect_as(&pipe, Some(launch.clone()), attach, self.wake.clone()) {
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && tries > 0 => {
                    tries -= 1;
                    std::thread::sleep(std::time::Duration::from_millis(25));
                }
                other => break other,
            }
        };
        let client = match client {
            Ok(client) => client,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return self.notify(&format!("Session {attach} is open in another window, which was asked to come forward."), false),
            Err(e) => return self.notify(&format!("Could not open the session: {e}"), true),
        };
        self.last_session = std::mem::take(&mut self.session_name);
        self.show_session_of(client);
    }

    /// The daemon went, having said that another has its shells now: go
    /// on there with the session this window shows. False if that one is
    /// not to be had, or is no longer free.
    fn follow_daemon(&mut self, to: &str) -> bool {
        // It is asked for a little longer than it takes to come up. The
        // window stands still meanwhile, and nothing typed is lost to it.
        let began = std::time::Instant::now();
        while began.elapsed() < std::time::Duration::from_secs(5) {
            match beacon_mux::Client::connect_as(to, None, &self.session_name, self.wake.clone()) {
                Ok(client) => {
                    if let Some(at) = &mut self.mux_at {
                        at.0 = to.to_string();
                    }
                    let active = self.active;
                    self.show_session_of(client);
                    self.active = active.min(self.tabs.len().saturating_sub(1));
                    self.keep_shells = true;
                    return true;
                }
                Err(e) if e.kind() == std::io::ErrorKind::Unsupported => return false,
                Err(_) => std::thread::sleep(std::time::Duration::from_millis(25)),
            }
        }
        false
    }

    /// Show the session `client` is on, in place of the daemon's panes
    /// this window has.
    fn show_session_of(&mut self, client: beacon_mux::Client) {
        client.set_scrollback(self.config.terminal.scrollback);
        // Tabs with shells of this window's own stay; the rest belong to
        // the session being left, and letting go of them ends nothing.
        let own: Vec<Tab> = std::mem::take(&mut self.tabs).into_iter().filter(|tab| tab.tree.leaves().iter().all(|(_, _, pane)| pane.session.remote_id().is_none())).collect();
        self.session_name = client.session.clone();
        self.mux = Some(client);
        self.saved_layout.clear();
        self.calling.retain(|name| *name != self.session_name);
        if !self.restore_sessions() {
            self.open_layout();
        }
        self.tabs.extend(own);
        self.unique_numbers();
        if self.tabs.is_empty() {
            self.new_tab(None);
        }
    }

    /// A tab is known by its number, to its menu and while it is dragged:
    /// no two may have the same one. Tabs brought together from a saved
    /// layout and from this window can; the later of two gets a new one.
    fn unique_numbers(&mut self) {
        self.next_number = self.tabs.iter().map(|t| t.number + 1).max().unwrap_or(1).max(self.next_number);
        let mut seen = std::collections::HashSet::new();
        for tab in &mut self.tabs {
            if !seen.insert(tab.number) {
                tab.number = self.next_number;
                self.next_number += 1;
            }
        }
    }

    /// Give a session that has no shells yet the tabs the config file
    /// lists for its name. Returns whether it had any to give.
    pub fn open_layout(&mut self) -> bool {
        if !self.persistent() {
            return false;
        }
        // (Its directories and programs are this computer's.)
        if self.machine().is_some() {
            return false;
        }
        let Some(layout) = self.config.layout.iter().find(|l| l.name == self.session_name).cloned() else { return false };
        let before = self.tabs.len();
        for tab in &layout.tabs {
            let place = tab.place();
            if let Some(missing) = place.as_ref().filter(|dir| !dir.is_dir()) {
                self.notify(&format!("Layout {}: there is no directory {}.", layout.name, missing.display()), true);
                continue;
            }
            let Some((id, pane)) = self.spawn_pane_in(tab.command.as_deref(), place.as_deref(), "") else { continue };
            self.push_tab(id, pane);
        }
        self.active = before.min(self.tabs.len().saturating_sub(1));
        self.tabs.len() > before
    }

    /// Start the session the layout at `index` of the config describes.
    pub fn start_layout(&mut self, index: usize) {
        if let Some(name) = self.config.layout.get(index).map(|l| l.name.clone()) {
            self.switch_session(&name);
        }
    }

    /// Go `by` sessions on in the list, past those other windows show.
    pub fn step_session(&mut self, by: isize) {
        if !self.refresh_sessions() {
            return;
        }
        let free: Vec<&str> = self.sessions.iter().filter(|s| s.windows == 0 || s.name == self.session_name).map(|s| s.name.as_str()).collect();
        let here = free.iter().position(|name| *name == self.session_name).unwrap_or(0);
        let to = free.get((here as isize + by).rem_euclid(free.len().max(1) as isize) as usize).copied().unwrap_or_default().to_string();
        if to.is_empty() || to == self.session_name {
            return self.notify("There is no other session to go to.", false);
        }
        self.switch_session(&to);
    }

    /// Go back to the session this window showed before this one.
    pub fn last_session(&mut self) {
        if !self.refresh_sessions() {
            return;
        }
        let last = self.last_session.clone();
        if last.is_empty() || !self.sessions.iter().any(|s| s.name == last) {
            return self.notify("This window has shown no other session that is still running.", false);
        }
        self.switch_session(&last);
    }

    /// Go to a session where a shell is waiting for the user.
    pub fn go_waiting(&mut self) {
        if let Some(name) = self.calling.first().cloned() {
            self.switch_session(&name);
        }
    }

    /// Whether another window asked for this one to come forward.
    pub fn take_raise(&mut self) -> bool {
        std::mem::take(&mut self.raise)
    }

    /// Ask which session the tab in view should move to.
    pub fn prompt_move(&mut self) {
        if self.refresh_sessions() {
            self.close_settings_inside();
            self.palette = Some(Palette { mode: Mode::MoveTab, ..Palette::default() });
        }
    }

    /// The sessions the tab in view can move to, and a new one under
    /// the name typed.
    fn move_entries(&self, query: &str) -> Vec<Entry> {
        let mut all: Vec<Entry> = Vec::new();
        for (i, s) in self.sessions.iter().enumerate().filter(|(_, s)| s.name != self.session_name) {
            let shells = if s.panes == 1 { "1 shell".to_string() } else { format!("{} shells", s.panes) };
            all.push(Entry { dot: Some(s.status), label: format!("Move this tab to {}", s.name), hint: shells, action: Action::MoveTabTo(i), detail: String::new(), session: None });
        }
        all.retain(|e| matches(query, &e.label));
        let name = query.trim();
        if !name.is_empty() && !name.starts_with('+') && !self.sessions.iter().any(|s| s.name == name) {
            all.push(Entry::new(format!("Move this tab to a new session \u{201c}{name}\u{201d}"), Action::MoveTabNew));
        }
        all
    }

    pub fn move_tab_listed(&mut self, index: usize) {
        if let Some(name) = self.sessions.get(index).map(|s| s.name.clone()) {
            self.move_tab(&name);
        }
    }

    /// Move the tab in view, with its shells as they are, to the
    /// session `name`. The window keeps a tab.
    pub fn move_tab(&mut self, name: &str) {
        let name = name.trim();
        let Some(tab) = self.tabs.get(self.active) else { return };
        let panes: Option<Vec<u64>> = tab.tree.leaves().iter().map(|(_, _, pane)| pane.session.remote_id()).collect();
        let (Some(panes), Some(mux)) = (panes, self.mux.as_ref().filter(|_| self.keep_shells)) else { return self.notify("Only shells kept running in the background can move to another session.", true) };
        if name.is_empty() || name == self.session_name {
            return;
        }
        // The tab goes whole: its panes as they are arranged, its name and its colour.
        let whole = tab.tree.shape(|_, pane| pane.session.remote_id()).map(|shape| SavedTab { number: tab.number, focus: tab.session().and_then(|s| s.remote_id()).unwrap_or(0), shape, name: tab.name.clone(), rgb: tab.color });
        mux.move_tab(&panes, name, &whole.and_then(|tab| serde_json::to_vec(&tab).ok()).unwrap_or_default());
        // Letting go of the tab ends nothing: its shells are the daemon's.
        self.tabs.remove(self.active);
        self.active = self.active.min(self.tabs.len().saturating_sub(1));
        // A window of one pane, without bars, was there for that pane.
        if self.tabs.is_empty() && !self.focus_mode {
            self.new_tab(None);
        }
        self.save_layout();
        self.notify(&format!("Moved the tab to session {name}."), false);
    }

    /// The number the daemon has for the focused pane, for it to get a
    /// window of its own. Says why where it cannot have one.
    pub fn pane_for_window(&mut self) -> Option<u64> {
        let pane = self.tabs.get(self.active).and_then(|tab| tab.session()).and_then(|s| s.remote_id()).filter(|_| self.keep_shells);
        if pane.is_none() {
            self.notify("Only shells kept running in the background can have a window of their own.", true);
        } else if self.tabs.iter().map(|tab| tab.tree.len()).sum::<usize>() == 1 {
            self.notify("This pane has the window to itself already.", false);
            return None;
        }
        pane
    }

    /// Show the session at `index` of the list last asked for.
    pub fn attach_listed(&mut self, index: usize) {
        if let Some(name) = self.sessions.get(index).map(|s| s.name.clone()) {
            self.switch_session(&name);
        }
    }

    /// Ask before ending the session at `index` of the list last asked for.
    pub fn prompt_end(&mut self, index: usize) {
        if index < self.sessions.len() {
            self.palette = Some(Palette { mode: Mode::End(index), ..Palette::default() });
        }
    }

    /// The two answers to whether session `index` should end; keeping it comes first.
    fn end_entries(&self, index: usize) -> Vec<Entry> {
        let Some(session) = self.sessions.get(index) else { return Vec::new() };
        let shells = if session.panes + session.lost == 1 { "its shell".to_string() } else { format!("its {} shells", session.panes + session.lost) };
        let closes = if session.name == self.session_name { ", and close this window" } else { "" };
        vec![
            Entry::new(format!("Keep session {} running", session.name), Action::TogglePalette),
            Entry { detail: String::new(), session: None, dot: Some(session.status), label: format!("End session {} and {shells}{closes}", session.name), hint: String::new(), action: Action::ConfirmEndSession(index) },
        ]
    }

    /// End the session at `index` of the list last asked for. When it is
    /// the one this window shows, the window closes with its last shell.
    pub fn end_listed(&mut self, index: usize) {
        if let (Some(session), Some(mux)) = (self.sessions.get(index), &self.mux) {
            mux.end_session(&session.name);
        }
    }

    /// The entries of the session list matching `query`.
    fn session_entries(&self, query: &str) -> Vec<Entry> {
        let shells = |n: u32| if n == 1 { "1 shell".to_string() } else { format!("{n} shells") };
        let mut all: Vec<Entry> = Vec::new();
        for (i, s) in self.sessions.iter().enumerate() {
            let hint = if s.name == self.session_name {
                "this window".to_string()
            } else if s.windows > 0 {
                "open in another window".to_string()
            } else {
                left_ago(s.idle)
            };
            let count = if s.lost == 0 { shells(s.panes) } else { format!("{} to start again", shells(s.panes + s.lost)) };
            let detail = if s.about.is_empty() { count } else { format!("{count}  \u{b7}  {}", s.about) };
            all.push(Entry { dot: Some(s.status), label: s.name.clone(), hint, action: Action::AttachSession(i), detail, session: Some(i) });
        }
        all.push(Entry::new("New session", Action::NewSession));
        for (i, layout) in self.config.layout.iter().enumerate().filter(|(_, l)| self.machine().is_none() && !l.name.is_empty() && !self.sessions.iter().any(|s| s.name == l.name)) {
            let tabs = if layout.tabs.len() == 1 { "1 tab".to_string() } else { format!("{} tabs", layout.tabs.len()) };
            all.push(Entry { detail: String::new(), session: None, dot: None, label: format!("Start {}", layout.name), hint: format!("layout  \u{b7}  {tabs}"), action: Action::StartLayout(i) });
        }
        all.retain(|e| matches(query, &e.label) || matches(query, &e.detail));
        // A name that no session has starts one.
        let name = query.trim();
        if !name.is_empty() && !name.starts_with('+') && !self.sessions.iter().any(|s| s.name == name) {
            all.push(Entry::new(format!("New session \u{201c}{name}\u{201d}"), Action::NewNamedSession));
        }
        all
    }

    /// Whether shells are kept in the session daemon.
    pub fn persistent(&self) -> bool {
        self.mux.is_some() && self.keep_shells
    }

    /// Apply what the daemon sent: output, restored screens, exits.
    fn pump_daemon(&mut self) -> bool {
        let mut events = Vec::new();
        if let Some(mux) = &self.mux {
            while let Some(event) = mux.poll() {
                events.push(event);
            }
        }
        if events.is_empty() {
            return false;
        }
        let m = self.painter.glyphs.metrics;
        for event in events {
            use beacon_mux::Event;
            let target = match &event {
                Event::Output { pane, .. } | Event::Replay { pane, .. } | Event::Exited { pane } | Event::Status { pane, .. } => Some(*pane),
                _ => None,
            };
            // Output and a new status leave the tabs and panes as they are.
            self.layout_stale |= !matches!(event, Event::Output { .. } | Event::Status { .. });
            if let Event::Moving { to } = &event {
                self.moving = Some(to.clone());
                continue;
            }
            // The shells of another machine run on there. What they showed
            // last stays in view until it answers again.
            if matches!(event, Event::Disconnected)
                && self.machine().is_some()
            {
                self.lost_machine();
                continue;
            }
            if matches!(event, Event::Disconnected)
                && let Some(to) = self.moving.take()
                && self.mux.take().is_some()
                && self.follow_daemon(&to)
            {
                continue;
            }
            if matches!(event, Event::Disconnected) && self.keep_shells {
                self.mux = None;
                eprintln!("beacon: the session daemon went away");
                self.keep_shells = false;
                self.notify("The session daemon went away, and the shells it kept with it.\nShells started from now on end with this window.", true);
            }
            if let Event::Renamed { name } = &event {
                self.session_name = name.clone();
                continue;
            }
            if matches!(event, Event::Raise) {
                self.raise = true;
                continue;
            }
            // Another program asked for one of this window's panes.
            if let Event::Show { pane } = &event {
                self.go_to_pane(*pane);
                self.raise = true;
                continue;
            }
            // A pane went to another session, where its shell runs on.
            if let Event::Left { pane } = &event {
                self.let_go(*pane);
                continue;
            }
            // A shell wants the user in a session nobody is looking at.
            if let Event::Calling { session, what } = &event {
                if !self.calling.contains(session) {
                    self.calling.push(session.clone());
                    let what = if what.is_empty() { String::new() } else { format!(": {what}") };
                    self.notify(&format!("Session {session} is waiting for you{what}.\nGo there from the list of sessions, or with \u{201c}Go to the waiting session\u{201d} in the command palette."), false);
                    self.rings += 1;
                }
                continue;
            }
            // A pane started from outside this window gets a tab here.
            // A tab moved here from another session comes as it was there.
            if let Event::AddedTab { panes, tab } = &event {
                if let Some(mux) = self.mux.take() {
                    self.sidebar |= panes.iter().any(|pane| !pane.label.is_empty());
                    self.adopt_tabs(&mux, panes.clone(), Default::default(), serde_json::from_slice(tab).ok().into_iter().collect());
                    self.mux = Some(mux);
                }
                continue;
            }
            if let (Event::Added { pane, cols, rows, label, cwd }, Some(mux)) = (&event, &self.mux)
                && let Ok(mut session) = Session::remote(mux.handle(*pane), (*cols, *rows), &self.theme, &self.config.terminal)
            {
                mux.attach(*pane);
                session.label = label.clone();
                session.cwd = cwd.clone(); // where an agent works, for what is done with its changes
                self.sidebar |= !label.is_empty(); // an agent arrived: show the list
                self.push_tab(self.next_pane, PaneState::new(session));
                self.next_pane += 1;
                continue;
            }
            match target {
                // What is for one pane goes to it, with no list made of the rest.
                Some(_) => {
                    if let Some(state) = self.tabs.iter_mut().find_map(|tab| tab.tree.find_mut(|p| p.session.remote_id() == target)) {
                        state.session.daemon_event(&event, &self.theme, (m.w as u32, m.h as u32));
                    }
                }
                None => {
                    for tab in &mut self.tabs {
                        for (_, _, state) in tab.tree.leaves_mut() {
                            state.session.daemon_event(&event, &self.theme, (m.w as u32, m.h as u32));
                        }
                    }
                }
            }
        }
        true
    }

    /// Tell the daemon how the tabs and panes are arranged, when that changed.
    fn save_layout(&mut self) {
        let Some(mux) = &self.mux else { return };
        let tabs: Vec<SavedTab> = self
            .tabs
            .iter()
            .filter_map(|tab| {
                let shape = tab.tree.shape(|_, pane| pane.session.remote_id())?;
                let focus = tab.session().and_then(|s| s.remote_id()).unwrap_or(0);
                Some(SavedTab { number: tab.number, focus, shape, name: tab.name.clone(), rgb: tab.color })
            })
            .collect();
        let Ok(bytes) = serde_json::to_vec(&SavedLayout { active: self.active, tabs }) else { return };
        if bytes != self.saved_layout {
            mux.set_layout(&bytes);
            self.saved_layout = bytes;
        }
    }

    // ---------------------------------------------------------- tab menu

    fn tab_numbered(&self, number: usize) -> Option<usize> {
        self.tabs.iter().position(|t| t.number == number)
    }

    /// A right click: show the menu of the tab under the pointer. True
    /// when the click was for the menu, to show it or to put it away.
    pub fn tab_menu_at_pointer(&mut self) -> bool {
        let was = self.close_tab_menu();
        let (Some(index), Some(at)) = (self.tab_at_pointer(), self.pointer) else { return was };
        self.tab_menu = Some((self.tabs[index].number, at));
        true
    }

    /// The tab under the pointer, on its name or on its button to close
    /// it: what a right click shows the menu of, and a middle click
    /// closes. None while something is open over the tabs.
    pub fn tab_at_pointer(&self) -> Option<usize> {
        let (x, y) = self.pointer?;
        if self.modal() || self.tab_menu.is_some() {
            return None;
        }
        let index = match self.frame.hit(x, y)? {
            id @ ID_TAB..ID_TAB_CLOSE => id - ID_TAB,
            id @ ID_TAB_CLOSE..ID_PALETTE_ITEM => id - ID_TAB_CLOSE,
            _ => return None,
        } as usize;
        (index < self.tabs.len()).then_some(index)
    }

    /// Show the menu of the tab at `index` as a right click in its
    /// middle would, for a snapshot.
    pub fn show_tab_menu(&mut self, index: usize) {
        if let Some(r) = self.frame.rect(ID_TAB + index as Id) {
            let pointer = self.pointer.replace((r.x + r.w / 2.0, r.y + r.h / 2.0));
            self.tab_menu_at_pointer();
            self.pointer = pointer;
        }
    }

    /// Put the menu of a tab away; true if it was showing.
    pub fn close_tab_menu(&mut self) -> bool {
        self.hue_drag = false;
        self.tab_menu.take().is_some()
    }

    /// A press on the menu, off its rows: on the band of hues it takes
    /// the colour under the pointer, and goes on doing so while held.
    pub fn tab_menu_press(&mut self) {
        self.hue_drag = self.pointer.is_some_and(|(x, y)| self.menu_frame.hit(x, y) == Some(ID_MENU_HUE));
        self.hue_drag_to();
    }

    /// Give the menu's tab the colour of the band where the pointer is.
    fn hue_drag_to(&mut self) {
        if let (true, Some((number, _)), Some((x, _)), Some(band)) = (self.hue_drag, self.tab_menu, self.pointer, self.menu_frame.rect(ID_MENU_HUE)) {
            let step = (((x - band.x) / band.w.max(1.0)) * HUE_STEPS as f32).floor().clamp(0.0, HUE_STEPS as f32 - 1.0);
            self.color_tab(number, Some(hue_color(step * 360.0 / HUE_STEPS as f32)));
        }
    }

    /// Ask for a name for the tab of this number, or the one in view.
    pub fn prompt_tab_name(&mut self, number: Option<usize>) {
        let Some(tab) = number.map_or(self.tabs.get(self.active), |n| self.tabs.iter().find(|t| t.number == n)) else { return };
        self.naming = tab.number;
        let mut palette = Palette { mode: Mode::RenameTab, ..Palette::default() };
        palette.input.insert(&tab.name);
        self.close_settings_inside();
        self.review = None;
        self.palette = Some(palette);
    }

    /// Give the tab asked about the name `to`; an empty one lets it go
    /// by what runs in it.
    pub fn apply_tab_name(&mut self, to: &str) {
        self.name_tab(self.naming, to);
    }

    pub fn name_tab(&mut self, number: usize, to: &str) {
        if let Some(index) = self.tab_numbered(number) {
            self.tabs[index].name = to.trim().chars().filter(|c| !c.is_control()).take(80).collect();
            self.save_layout();
        }
    }

    pub fn color_tab(&mut self, number: usize, color: Option<u32>) {
        if let Some(index) = self.tab_numbered(number) {
            self.tabs[index].color = color.map(|c| c & 0xff_ffff);
            self.save_layout();
        }
    }

    /// The menu of a tab, at the pointer.
    fn menu_tree(&self) -> Option<El> {
        let (number, (x, y)) = self.tab_menu?;
        let tab = self.tabs.iter().find(|t| t.number == number)?;
        let (s, t) = (self.scale, &self.theme);
        let width = 236.0 * s;
        let inner = width - 12.0 * s;
        let item = |id: Id, label: &str, hint: &str, ink: ui::Color| {
            let mut row = ui::row().id(id).w(inner).h(30.0 * s).pad(10.0 * s, 0.0).gap(10.0 * s).radius(6.0 * s).hover_bg(t.hover).child(ui::text(label, 12.5 * s, ink).truncate()).child(ui::spacer());
            if !hint.is_empty() {
                row = row.child(ui::text(hint, 11.0 * s, t.text_dim));
            }
            row
        };
        let line = || ui::col().w(inner).pad(4.0 * s, 4.0 * s).child(El::default().h(1.0).bg(t.panel_border));
        let swatch = |place: Option<usize>| {
            let color = place.map(|n| TAB_COLORS[n]);
            let dot = El::default().w(12.0 * s).h(12.0 * s).radius(6.0 * s);
            let dot = match color {
                Some(c) => dot.bg(ui::rgb(c)),
                None => dot.border((1.5 * s).max(1.0), t.text_dim),
            };
            let mut el = ui::row().id(ID_MENU_COLOR + place.map_or(0, |n| n as Id + 1)).w(22.0 * s).h(26.0 * s).center().radius(6.0 * s).hover_bg(t.hover_strong).child(dot);
            if tab.color == color {
                el = el.bg(t.selected);
            }
            el
        };
        // Every hue in a band, to press or drag along; a taller piece
        // marks the hue of a colour that is not one of the swatches.
        let piece = (4.0 * s).round();
        let marked = tab.color.filter(|c| !TAB_COLORS.contains(c)).and_then(hue_of).map(|hue| ((hue / 360.0 * HUE_STEPS as f32).round() as usize).min(HUE_STEPS - 1));
        let band = ui::row().id(ID_MENU_HUE).h(24.0 * s).children((0..HUE_STEPS).map(|n| {
            let color = ui::rgb(hue_color(n as f32 * 360.0 / HUE_STEPS as f32));
            if marked == Some(n) { El::default().w(piece).h(22.0 * s).radius(2.0 * s).bg(color).border((1.5 * s).max(1.0), t.text) } else { El::default().w(piece).h(12.0 * s).bg(color) }
        }));
        let mut panel = ui::col().id(ID_MENU).w(width).pad(6.0 * s, 6.0 * s).gap(1.0 * s).bg(t.panel).radius(9.0 * s).border(1.0, t.panel_border);
        panel = panel.child(item(ID_MENU_RENAME, "Rename tab\u{2026}", self.hints.get(&Action::RenameTab).map_or("", String::as_str), t.text));
        if !tab.name.is_empty() {
            panel = panel.child(item(ID_MENU_AUTO, "Use the automatic name", "", t.text));
        }
        panel = panel
            .child(line())
            .child(ui::row().w(inner).h(32.0 * s).pad(4.0 * s, 0.0).gap(2.0 * s).child(swatch(None)).children((0..TAB_COLORS.len()).map(|n| swatch(Some(n)))))
            .child(ui::row().w(inner).h(30.0 * s).pad(4.0 * s, 0.0).child(band))
            .child(line())
            // Amber, as what asks for care: it ends the tab's shells.
            .child(item(ID_MENU_CLOSE, "Close tab", "", t.waiting));
        // The menu floats from a point: what it is hung on has no height,
        // and the menu's width, so that their left edges are in line.
        Some(ui::col().child(El::default().h(y)).child(ui::row().child(El::default().w(x)).child(El::default().w(width).h(0.0).popup(panel))))
    }

    pub fn new_tab(&mut self, cmd: Option<&str>) {
        let Some((id, pane)) = self.spawn_pane(cmd) else { return };
        self.active = self.push_tab(id, pane);
    }

    /// A new tab in the directory `dir`, or where the focused pane is.
    pub fn new_tab_in(&mut self, cmd: Option<&str>, dir: Option<&std::path::Path>) {
        let Some(dir) = dir.filter(|d| d.is_dir()) else { return self.new_tab(cmd) };
        let Some((id, pane)) = self.spawn_pane_in(cmd, Some(dir), "") else { return };
        self.active = self.push_tab(id, pane);
    }

    /// A new tab of one pane, after the others. Returns where it is.
    fn push_tab(&mut self, id: PaneId, pane: PaneState) -> usize {
        self.tabs.push(Tab::new(Tree::new(id, pane), id, self.next_number));
        self.next_number += 1;
        self.tabs.len() - 1
    }

    pub fn close_tab(&mut self, index: usize) {
        if index >= self.tabs.len() {
            return;
        }
        let tab = self.tabs.remove(index);
        for (_, _, pane) in tab.tree.leaves() {
            pane.session.kill();
        }
        if self.active > index || self.active >= self.tabs.len() {
            self.active = self.active.saturating_sub(1);
        }
    }

    /// Split the focused pane and focus the new one.
    pub fn split(&mut self, dir: Dir) {
        let Some((id, pane)) = self.spawn_pane(None) else { return };
        let Some(tab) = self.tabs.get_mut(self.active) else { return };
        tab.zoomed = false;
        match tab.tree.split(tab.focus, dir, id, pane) {
            Ok(()) => tab.focus = id,
            Err(pane) => {
                pane.session.kill();
            }
        }
    }

    /// Close the focused pane; the tab goes with its last pane.
    pub fn close_pane(&mut self) {
        if let Some(tab) = self.tabs.get(self.active) {
            self.remove_pane(self.active, tab.focus);
        }
    }

    /// Close a pane, and end its shell.
    fn remove_pane(&mut self, tab_index: usize, id: PaneId) {
        if let Some(pane) = self.take_pane(tab_index, id) {
            pane.session.kill();
        }
    }

    /// Show the daemon's pane `id` no more, and leave its shell running.
    fn let_go(&mut self, id: u64) {
        let found = self.tabs.iter().enumerate().find_map(|(i, tab)| tab.tree.leaves().iter().find(|(_, _, pane)| pane.session.remote_id() == Some(id)).map(|(pane, _, _)| (i, *pane)));
        if let Some((index, pane)) = found {
            self.take_pane(index, pane);
        }
    }

    /// Take a pane out of its tab, which goes with its last one.
    fn take_pane(&mut self, tab_index: usize, id: PaneId) -> Option<PaneState> {
        let tab = self.tabs.get_mut(tab_index)?;
        tab.zoomed = false;
        if tab.focus == id
            && let Some(next) = [Move::Left, Move::Up, Move::Right, Move::Down].into_iter().find_map(|m| tab.tree.neighbor(id, m))
        {
            tab.focus = next; // focus goes to a neighbour
        }
        let taken = tab.tree.remove(id);
        if tab.tree.is_empty() {
            self.close_tab(tab_index);
        } else if tab.tree.get(tab.focus).is_none() {
            tab.focus = tab.tree.first().unwrap_or(id);
        }
        taken
    }

    pub fn toggle_zoom(&mut self) {
        if let Some(tab) = self.tabs.get_mut(self.active) {
            tab.zoomed = !tab.zoomed && tab.tree.len() > 1;
        }
    }

    pub fn toggle_focus_mode(&mut self) {
        self.focus_mode = !self.focus_mode;
        self.palette = None;
        self.review = None;
        self.close_tab_menu();
        self.tab_drag = None;
        self.bar_drag = None;
        self.divider_drag = None;
        if self.focus_mode {
            // Keep search text but don't leave a hidden field taking input.
            for tab in &mut self.tabs {
                for (_, _, pane) in tab.tree.leaves_mut() {
                    if let Some(find) = &mut pane.find {
                        find.typing = false;
                        find.input.preedit.clear();
                    }
                }
            }
            self.frame = Frame::default();
            self.find_frame = Frame::default();
            self.notice_frame = Frame::default();
        }
    }

    /// Change the font size by `step` points, or back to the configured
    /// size with `None`.
    pub fn zoom_font(&mut self, step: Option<f32>) {
        let zoom = match step {
            Some(step) => (self.font_zoom + step).max(6.0 - self.font_size).min(72.0 - self.font_size),
            None => 0.0,
        };
        if self.font_zoom != zoom {
            self.font_zoom = zoom;
            self.rebuild_painter(false);
        }
    }

    /// The display's scale factor changed, as when the window moves to
    /// another monitor: sizes and glyphs are worked out again.
    pub fn set_scale(&mut self, scale: f32) {
        if scale != self.scale {
            self.scale = scale;
            self.rebuild_painter(false);
        }
    }

    /// Glyphs at the size now asked for, and of other families when
    /// `families` says those changed. The fonts of the system are not
    /// gone through again, which takes long enough to be felt.
    fn rebuild_painter(&mut self, families: bool) {
        let px = (self.font_size + self.font_zoom).max(4.0) * self.scale;
        if families { self.painter.set_fonts(px, self.fonts.clone()) } else { self.painter.set_font_px(px) }
    }

    pub fn focus_move(&mut self, towards: Move) {
        if let Some(tab) = self.tabs.get_mut(self.active)
            && tab.zoomed
        {
            // Other panes are hidden; show them again and lay them out
            // so there is something to move to.
            tab.zoomed = false;
            return;
        }
        if let Some(tab) = self.tabs.get_mut(self.active)
            && let Some(next) = tab.tree.neighbor(tab.focus, towards)
        {
            tab.focus = next;
            self.pane_rect = tab.tree.rect_of(next).unwrap_or_default();
        }
    }

    fn set_focus(&mut self, id: PaneId) {
        if let Some(tab) = self.tabs.get_mut(self.active) {
            tab.focus = id;
            self.pane_rect = tab.tree.rect_of(id).unwrap_or_default();
        }
    }

    /// Show the tab with the daemon's pane `id` and focus the pane.
    /// Returns whether this window has it.
    fn go_to_pane(&mut self, id: u64) -> bool {
        let found = self.tabs.iter().enumerate().find_map(|(i, tab)| tab.tree.leaves().iter().find(|(_, _, pane)| pane.session.remote_id() == Some(id)).map(|(pane, _, _)| (i, *pane)));
        let Some((index, pane)) = found else { return false };
        self.select(index);
        if let Some(tab) = self.tabs.get_mut(index) {
            tab.zoomed &= tab.focus == pane; // a pane filling the tab would hide it
        }
        self.set_focus(pane);
        true
    }

    /// Focus the pane under the pointer; returns the previously focused
    /// pane if focus changed.
    fn focus_under_pointer(&mut self) -> Option<PaneId> {
        let (px, py) = self.pointer?;
        let tab = self.tabs.get(self.active)?;
        let (id, previous) = (tab.tree.pane_at(px, py)?, tab.focus);
        (id != previous).then(|| {
            self.set_focus(id);
            previous
        })
    }

    /// The split direction of the divider under the pointer, for the cursor shape.
    pub fn divider_hover(&self) -> Option<Dir> {
        let (px, py) = self.pointer?;
        if self.modal() {
            return None;
        }
        self.tabs.get(self.active)?.tree.divider_at(px, py, 3.0 * self.scale).map(|d| d.dir)
    }

    /// The pane whose scrollbar the pointer is over, where there is
    /// scrollback to move through, with its place and position.
    fn bar_under_pointer(&self) -> Option<(PaneId, ui::Rect, beacon_vt::Scrollbar)> {
        let (px, py) = self.pointer?;
        if self.focus_mode || self.modal() {
            return None;
        }
        let tab = self.tabs.get(self.active)?;
        let id = tab.tree.pane_at(px, py)?;
        let rect = tab.tree.rect_of(id)?;
        if px < rect.x + rect.w - BAR_REACH * self.scale {
            return None;
        }
        let bar = tab.tree.get(id)?.session.term.scrollbar().filter(|bar| bar.total > bar.len)?;
        Some((id, rect, bar))
    }

    /// Scroll a pane so that its scrollbar's thumb is where the pointer
    /// holds it, `grab` under the thumb's top.
    fn bar_drag_to(&mut self, id: PaneId, grab: f32) {
        let (Some((_, py)), scale) = (self.pointer, self.scale) else { return };
        let Some(tab) = self.tabs.get_mut(self.active) else { return };
        let Some(rect) = tab.tree.rect_of(id) else { return };
        let Some(pane) = tab.tree.get_mut(id) else { return };
        let Some(bar) = pane.session.term.scrollbar().filter(|bar| bar.total > bar.len) else { return };
        let (top, track, _, thumb) = bar_places(rect, &bar, scale);
        let at = ((py - grab - top) / (track - thumb).max(1.0)).clamp(0.0, 1.0);
        let delta = (at * (bar.total - bar.len) as f32).round() as isize - bar.offset as isize;
        if delta != 0 {
            pane.session.term.scroll_rows(delta);
        }
    }

    pub fn select(&mut self, index: usize) {
        if index < self.tabs.len() {
            self.active = index;
        }
    }

    pub fn next_tab(&mut self, step: isize) {
        let n = self.tabs.len() as isize;
        if n > 0 {
            self.active = (self.active as isize + step).rem_euclid(n) as usize;
        }
    }

    /// The session of the focused pane in the active tab.
    pub fn active_session(&mut self) -> Option<&mut Session> {
        self.tabs.get_mut(self.active).and_then(|t| t.session_mut())
    }

    /// Read output from every pane and drop panes whose shell exited.
    /// Returns true if anything changed on screen.
    pub fn pump(&mut self) -> bool {
        let kept = self.mux.is_some();
        // A notice whose time is up goes with the next frame.
        let mut changed = self.pump_daemon() | self.notices.iter().any(Notice::expired);
        let jobs = self.review_pump() | self.jobs_pump();
        changed |= jobs;
        self.layout_stale |= jobs;
        let mut exited = Vec::new();
        let mut due: Option<std::time::Instant> = None;
        for (index, tab) in self.tabs.iter_mut().enumerate() {
            for (id, _, pane) in tab.tree.leaves_mut() {
                changed |= pane.session.pump();
                // A search still going through the history wants more frames.
                changed |= pane.find.as_ref().is_some_and(|f| !f.done);
                // A pane that starts waiting for attention rings once.
                let waiting = pane.session.status == Status::Waiting;
                self.rings += (waiting && !pane.rang) as u32;
                pane.rang = waiting;
                if pane.session.exited() {
                    exited.push((index, id));
                } else if let Some(deadline) = pane.session.status_deadline() {
                    due = Some(due.map_or(deadline, |old| old.min(deadline)));
                }
            }
        }
        for (index, id) in exited.into_iter().rev() {
            // An agent that ends says so: its tab is about to go.
            let agent = self.tabs.get(index).and_then(|t| t.tree.get(id)).map(|p| p.session.label.clone()).filter(|l| !l.is_empty());
            self.remove_pane(index, id);
            if let Some(name) = agent {
                self.notify(&format!("Agent {name} has ended. Its branch and worktree are still there."), false);
            }
            (changed, self.layout_stale) = (true, true);
        }
        // The daemon went with every shell shown: a shell of this
        // window's own keeps it open, to say what happened.
        if kept && self.mux.is_none() && self.tabs.is_empty() {
            self.new_tab(None);
        }
        // A busy shell goes idle by staying quiet, which sends nothing:
        // come back when the first of them is due.
        if let Some(due) = due
            && !self.status_timer.swap(true, std::sync::atomic::Ordering::Relaxed)
        {
            let (armed, wake) = (self.status_timer.clone(), self.wake.clone());
            thread::spawn(move || {
                thread::sleep(due.saturating_duration_since(std::time::Instant::now()) + std::time::Duration::from_millis(20));
                armed.store(false, std::sync::atomic::Ordering::Relaxed);
                wake();
            });
        }
        // A blinking cursor changes with no output at all: come back for
        // the next half of the blink.
        if self.blinking && self.window_focused {
            changed |= self.blink_on() != self.blink_shown;
            if !self.blink_timer.swap(true, std::sync::atomic::Ordering::Relaxed) {
                let (armed, wake) = (self.blink_timer.clone(), self.wake.clone());
                let left = BLINK.as_millis() - self.blink_epoch.elapsed().as_millis() % BLINK.as_millis();
                thread::spawn(move || {
                    thread::sleep(std::time::Duration::from_millis(left as u64 + 5));
                    armed.store(false, std::sync::atomic::Ordering::Relaxed);
                    wake();
                });
            }
        }
        // Output alone moves no tab and no pane: the layout is put
        // together and compared only after something that could have.
        if std::mem::take(&mut self.layout_stale) {
            self.save_layout();
        }
        changed
    }

    /// Give the frame's glyphs to the GPU. A frame that found no room
    /// left for a glyph is shown without it and the glyphs start over:
    /// the frame is then drawn again, with all of them.
    fn upload_atlas(&mut self, queue: &wgpu::Queue, renderer: &mut Renderer) {
        let before = self.painter.glyphs.generation();
        renderer.upload_atlas(queue, &mut self.painter.glyphs);
        self.again |= self.painter.glyphs.generation() != before;
    }

    /// Whether the last frame is to be drawn once more.
    pub fn take_again(&mut self) -> bool {
        std::mem::take(&mut self.again)
    }

    /// Something was done to the window, which may have changed how its
    /// tabs and panes are arranged: the daemon is told at the next turn.
    pub fn touched(&mut self) {
        self.layout_stale = true;
    }

    /// Whether a blinking cursor is in the half of its blink that shows.
    fn blink_on(&self) -> bool {
        (self.blink_epoch.elapsed().as_millis() / BLINK.as_millis()).is_multiple_of(2)
    }

    /// Whether a pane began waiting for attention since this was last asked.
    pub fn take_ring(&mut self) -> bool {
        std::mem::take(&mut self.rings) > 0
    }

    // -------------------------------------------------------------- mouse

    /// The pointer position relative to the pane, if it is over the pane
    /// and nothing modal covers it.
    fn pane_pointer(&self) -> Option<(f32, f32)> {
        let (x, y) = self.pointer?;
        (!self.modal() && self.pane_rect.contains(x, y)).then_some((x - self.pane_rect.x, y - self.pane_rect.y))
    }

    fn mouse_geometry(&self) -> MouseGeometry {
        let m = self.painter.glyphs.metrics;
        MouseGeometry { width: self.pane_rect.w as u32, height: self.pane_rect.h as u32, cell_width: m.w as u32, cell_height: m.h as u32, padding: (self.padding * self.scale).round() as u32 }
    }

    /// A button press, release or pointer motion. Returns true if the
    /// running program asked for mouse events and received this one.
    /// Otherwise the left button selects text. Holding Shift keeps the
    /// mouse for Beacon even when a program tracks it; holding Alt while
    /// dragging selects a rectangle.
    pub fn mouse(&mut self, action: MouseAction, button: Option<MouseButton>, mod_bits: u16) -> bool {
        // One bit for each button: a release that never comes, or comes
        // twice, leaves no count out of step.
        let bit = match button {
            Some(MouseButton::Left) => 1,
            Some(MouseButton::Right) => 2,
            Some(MouseButton::Middle) => 4,
            _ => 0, // the wheel is turned, not held
        };
        match action {
            MouseAction::Press => self.buttons_down |= bit,
            MouseAction::Release => self.buttons_down &= !bit,
            MouseAction::Motion => {}
        }
        let left = button == Some(MouseButton::Left);

        // Holding the band of hues in a tab's menu picks along it.
        if self.hue_drag {
            self.hue_drag_to();
            self.hue_drag &= !(action == MouseAction::Release && left);
            return false;
        }
        // Dragging a divider between panes resizes them.
        if let Some((number, split)) = self.divider_drag {
            let tab = self.tabs.get_mut(self.active).filter(|tab| tab.number == number);
            let held = tab.is_some();
            if let (Some((px, py)), Some(tab)) = (self.pointer, tab) {
                tab.tree.drag_divider(split, px, py);
            }
            // Its tab went out of view or away: there is nothing to hold.
            if !held || action == MouseAction::Release && left {
                self.divider_drag = None;
            }
            return false;
        }
        // Dragging a scrollbar moves through the scrollback.
        if let Some((id, grab)) = self.bar_drag {
            self.bar_drag_to(id, grab);
            if action == MouseAction::Release && left {
                self.bar_drag = None;
            }
            return false;
        }
        // A press while a selection drag is still going means its release
        // was never seen (macOS may not report it, such as after the
        // pointer left the window): end that drag, then take the press as
        // any other, so a click elsewhere can focus another pane.
        if action == MouseAction::Press && self.selecting {
            self.end_selection_drag();
        }
        if action == MouseAction::Press && !self.modal() && !self.selecting {
            if left
                && let Some((px, py)) = self.pointer
                && let Some(tab) = self.tabs.get(self.active)
                && let Some(divider) = tab.tree.divider_at(px, py, 3.0 * self.scale)
            {
                self.divider_drag = Some((tab.number, divider.id));
                return false;
            }
            // The thumb is taken where it is pressed; a press beside it
            // on the track brings its middle there first.
            if left
                && let Some((_, py)) = self.pointer
                && let Some((id, rect, bar)) = self.bar_under_pointer()
            {
                let (_, _, y, thumb) = bar_places(rect, &bar, self.scale);
                let grab = if (y..y + thumb).contains(&py) { py - y } else { thumb / 2.0 };
                self.bar_drag = Some((id, grab));
                self.bar_drag_to(id, grab);
                return false;
            }
            // A click in the terminal takes the keyboard from the search
            // bar, in the pane that had the focus and the one that gets it.
            self.find_release();
            self.focus_under_pointer(); // clicking a pane focuses it
            self.find_release();
        }

        // A selection drag in progress owns the pointer, even outside the pane.
        // Its release ends it even where the pointer is not known.
        if self.selecting {
            if action == MouseAction::Release && left {
                self.end_selection_drag();
            } else if action == MouseAction::Motion
                && let (Some(at), geometry) = (self.select_point(), self.select_geometry())
                && let Some(s) = self.active_session()
            {
                s.term.select_drag(at, geometry, mod_bits & mods::ALT != 0);
            }
            return false;
        }

        self.link = None;
        // A program that took a press is told of the drag and of the
        // release wherever the pointer went, at the pane's nearest edge:
        // else it goes on believing the button held.
        let grabbed = self.grabbed && action != MouseAction::Press;
        self.grabbed &= self.buttons_down != 0;
        let edge = |(px, py): (f32, f32)| ((px - self.pane_rect.x).clamp(0.0, (self.pane_rect.w - 1.0).max(0.0)), (py - self.pane_rect.y).clamp(0.0, (self.pane_rect.h - 1.0).max(0.0)));
        let Some((x, y)) = self.pane_pointer().or_else(|| self.pointer.filter(|_| grabbed && !self.modal()).map(edge)) else { return false };
        let (geometry, any_pressed, at) = (self.mouse_geometry(), self.buttons_down > 0, self.select_point());
        // With Ctrl held, a link under the pointer is shown, and a click
        // opens it. A program that tracks the mouse keeps it unless Shift
        // is held too, as for selecting.
        if mod_bits & mods::CTRL != 0
            && let Some(at) = at
            && let Some(s) = self.tabs.get(self.active).and_then(|t| t.session())
            && (mod_bits & mods::SHIFT != 0 || !s.term.mouse_tracking())
            && let Some(link) = s.term.link_at(at.col, at.row, s.grid.0, s.grid.1)
        {
            if action == MouseAction::Press && left {
                self.open_link(&link.uri);
            }
            self.link = Some(link);
            if action != MouseAction::Motion {
                return false;
            }
        }
        let now = self.epoch.elapsed().as_nanos() as u64;
        let Some(s) = self.active_session() else { return false };
        if mod_bits & mods::SHIFT == 0 && s.term.mouse_tracking() && s.mouse(geometry, &MouseInput { action, button, mods: mod_bits, x, y, any_pressed }) {
            self.grabbed |= action == MouseAction::Press;
            return true;
        }
        if action == MouseAction::Press
            && left
            && let Some(at) = at
        {
            if let Some(vi) = &mut s.vi {
                vi.click(&mut s.term, at.col, at.row);
            }
            s.term.select_press(at, now);
            self.selecting = true;
        }
        false
    }

    /// The window lost the pointer or the keyboard with buttons held:
    /// their releases go elsewhere, and none is held as far as it knows.
    pub fn release_buttons(&mut self) {
        (self.buttons_down, self.grabbed) = (0, false);
    }

    /// Finish a selection drag where the pointer is, if it is known.
    fn end_selection_drag(&mut self) {
        self.selecting = false;
        if let Some(at) = self.select_point()
            && let Some(s) = self.active_session()
        {
            s.term.select_release(at);
        }
    }

    /// The pointer as a terminal cell (clamped to the grid) plus its
    /// position in pane pixels.
    fn select_point(&self) -> Option<SelectPoint> {
        let (px, py) = self.pointer?;
        let (x, y) = (px - self.pane_rect.x, py - self.pane_rect.y);
        let (m, pad) = (self.painter.glyphs.metrics, (self.padding * self.scale).round());
        let grid = self.tabs.get(self.active)?.session()?.grid;
        let cell = |v: f32, size: f32, count: u16| (((v - pad) / size).floor().max(0.0) as u16).min(count.saturating_sub(1));
        Some(SelectPoint { col: cell(x, m.w, grid.0), row: cell(y, m.h, grid.1), x, y })
    }

    fn select_geometry(&self) -> SelectGeometry {
        let grid = self.tabs.get(self.active).and_then(|t| t.session()).map_or((1, 1), |s| s.grid);
        SelectGeometry { columns: grid.0 as u32, cell_width: self.painter.glyphs.metrics.w as u32, padding_left: (self.padding * self.scale).round() as u32, height: self.pane_rect.h.max(1.0) as u32 }
    }

    pub fn pointer_in_pane(&self) -> bool {
        self.pane_pointer().is_some()
    }

    /// Whether the pointer is on a link that a click would open.
    pub fn over_link(&self) -> bool {
        self.link.is_some()
    }

    /// Hand a link to the program the system opens such links with.
    fn open_link(&mut self, uri: &str) {
        if !openable(uri) {
            return self.notify(&format!("Beacon opens web and mail links only, not this one:\n{uri}"), false);
        }
        if let Err(e) = open_with_system(uri) {
            self.notify(&format!("Could not open {uri}: {e}"), true);
        }
    }

    // --------------------------------------------------------------- find

    /// Whether the focused pane's search bar is open and has the keyboard.
    pub fn finding(&self) -> bool {
        self.tabs.get(self.active).is_some_and(|t| t.find().is_some_and(|find| find.typing))
    }

    /// Open the search bar of the focused pane, or give the keyboard back
    /// to one that is open.
    pub fn open_find(&mut self) {
        let Some(pane) = self.tabs.get_mut(self.active).and_then(|t| t.tree.get_mut(t.focus)) else { return };
        match &mut pane.find {
            Some(find) => find.typing = true,
            None => match beacon_vt::Search::new(&pane.session.term) {
                Ok(search) => pane.find = Some(Find { input: TextInput::default(), search, done: true, fresh: false, typing: true }),
                Err(e) => self.notify(&format!("Could not search: {e}"), true),
            },
        }
    }

    /// Give the keyboard to the shell of the focused pane; its search bar,
    /// if it is open, stays so.
    fn find_release(&mut self) {
        if let Some(find) = self.tabs.get_mut(self.active).and_then(|t| t.find_mut()) {
            find.typing = false;
            find.input.preedit.clear();
        }
    }

    pub fn close_find(&mut self) {
        if let Some(pane) = self.tabs.get_mut(self.active).and_then(|t| t.tree.get_mut(t.focus)) {
            pane.find = None;
            // Back to where the search was begun from.
            if let Some(vi) = &pane.session.vi {
                vi.follow(&mut pane.session.term);
            }
        }
    }

    /// Go to the match before the selected one (`older`) or after it.
    pub fn find_step(&mut self, older: bool) {
        if self.vi_active() {
            self.vi_match(older);
            return;
        }
        if let Some(find) = self.tabs.get_mut(self.active).and_then(|t| t.find_mut()) {
            find.fresh = false;
            let _ = if older { find.search.older() } else { find.search.newer() };
        }
    }

    /// Search for what the bar holds now.
    fn find_changed(&mut self) {
        if let Some(find) = self.tabs.get_mut(self.active).and_then(|t| t.find_mut()) {
            find.search.set_needle(find.input.text());
            (find.done, find.fresh) = (false, true);
        }
    }

    /// Handle a key while the search bar is open.
    pub fn find_key(&mut self, key: EditKey, shift: bool) {
        match key {
            EditKey::Escape => return self.close_find(),
            EditKey::Enter if self.vi_active() => return self.vi_found(),
            EditKey::Enter => return self.find_step(!shift),
            EditKey::Up => return self.find_step(true),
            EditKey::Down => return self.find_step(false),
            _ => {}
        }
        let Some(find) = self.tabs.get_mut(self.active).and_then(|t| t.find_mut()) else { return };
        match key {
            EditKey::Escape | EditKey::Enter | EditKey::Up | EditKey::Down => return,
            EditKey::Left => return find.input.left(),
            EditKey::Right => return find.input.right(),
            EditKey::Home => return find.input.home(),
            EditKey::End => return find.input.end(),
            EditKey::Backspace => find.input.backspace(),
            EditKey::Delete => find.input.delete(),
        }
        self.find_changed();
    }

    // ------------------------------------------------------------ vi mode

    /// Whether the focused pane is in the vi mode.
    pub fn vi_active(&self) -> bool {
        self.tabs.get(self.active).and_then(|t| t.session()).is_some_and(|s| s.vi.is_some())
    }

    /// Begin the vi mode in the focused pane, or leave it.
    pub fn toggle_vi(&mut self) {
        if self.vi_active() {
            return self.leave_vi();
        }
        if let Some(s) = self.active_session() {
            s.term.clear_selection();
            s.vi = Some(Vi::new(&s.term));
        }
    }

    /// Back to the live screen, without the selection and the search.
    fn leave_vi(&mut self) {
        let Some(pane) = self.tabs.get_mut(self.active).and_then(|t| t.tree.get_mut(t.focus)) else { return };
        if pane.session.vi.take().is_some() {
            pane.find = None;
            pane.session.term.clear_selection();
            pane.session.term.scroll_to_bottom();
        }
    }

    /// A key in the vi mode. Returns what is to be copied, if anything.
    pub fn vi_key(&mut self, key: ViKey) -> Option<String> {
        let s = self.active_session()?;
        match s.vi.as_mut()?.press(&mut s.term, key) {
            ViAnswer::Stay => {}
            ViAnswer::Leave => self.leave_vi(),
            ViAnswer::Copy => {
                let text = self.selection_text();
                self.leave_vi();
                return text;
            }
            ViAnswer::Find => {
                self.open_find();
                // A new search, not the last one's words.
                if let Some(find) = self.tabs.get_mut(self.active).and_then(|t| t.find_mut()) {
                    find.input = TextInput::default();
                }
                self.find_changed();
            }
            ViAnswer::Match { older } => {
                self.vi_match(older);
            }
        }
        None
    }

    /// Put the cursor at the match nearest to it. False for none.
    fn vi_match(&mut self, older: bool) -> bool {
        let Some(pane) = self.tabs.get_mut(self.active).and_then(|t| t.tree.get_mut(t.focus)) else { return false };
        let (Some(find), Some(vi), term) = (&mut pane.find, &mut pane.session.vi, &mut pane.session.term) else { return false };
        find.done = find.search.advance(std::time::Duration::from_millis(250));
        let Some(at) = find.search.beside(term, vi.place(term), older) else { return false };
        find.fresh = false;
        vi.go(term, at);
        true
    }

    /// The words to search for are typed: go to the match, and have the
    /// keys move the cursor again.
    fn vi_found(&mut self) {
        let older = self.tabs.get(self.active).and_then(|t| t.session()).and_then(|s| s.vi.as_ref()).is_none_or(Vi::older);
        if self.vi_match(older) {
            self.find_release();
        }
    }

    /// The name of the mode, at the foot of the pane.
    fn vi_tree(&self) -> Option<El> {
        let (s, t, rect) = (self.scale, &self.theme, self.pane_rect);
        let vi = self.tabs.get(self.active)?.session()?.vi.as_ref()?;
        let name = match vi.selecting() {
            None => "VI",
            Some(ViSelect::Characters) => "VI \u{2022} SELECT",
            Some(ViSelect::Lines) => "VI \u{2022} SELECT LINES",
            Some(ViSelect::Block) => "VI \u{2022} SELECT BLOCK",
        };
        let typed = vi.typed();
        let mut label = ui::row().h(24.0 * s).pad(9.0 * s, 0.0).gap(8.0 * s).bg(t.panel).radius(5.0 * s).border(1.0, t.accent);
        if !typed.is_empty() {
            label = label.child(ui::text(typed, 11.5 * s, t.text_dim));
        }
        label = label.child(ui::text(name, 11.5 * s, t.text));
        let below = (self.size.1 as f32 - rect.y - rect.h).max(0.0) + 8.0 * s;
        let right = (self.size.0 as f32 - rect.x - rect.w).max(0.0) + 18.0 * s;
        Some(ui::col().child(ui::spacer()).child(ui::row().child(ui::spacer()).child(label).child(El::default().w(right))).child(El::default().h(below)))
    }

    /// The search bar, at the top right of the focused pane.
    fn find_tree(&self) -> Option<El> {
        let (s, t, rect) = (self.scale, &self.theme, self.pane_rect);
        let find = self.tabs.get(self.active)?.find()?;
        let count = match (find.input.text().is_empty(), find.search.total(), find.search.selected()) {
            (true, _, _) => String::new(),
            (_, 0, _) if find.done => "No results".to_string(),
            (_, 0, _) => "Searching\u{2026}".to_string(),
            (_, n, Some(i)) => format!("{} of {n}", i + 1),
            (_, n, None) => format!("{n} found"),
        };
        let mut field = ui::row().h(34.0 * s).grow().child(self.icon("\u{E721}", 11.0, t.text_dim)).child(El::default().w(9.0 * s));
        if !find.input.before_caret().is_empty() {
            field = field.child(ui::text(find.input.before_caret(), 13.0 * s, t.text).truncate_start());
        }
        if !find.input.preedit.is_empty() {
            field = field.child(ui::text(find.input.preedit.as_str(), 13.0 * s, t.accent).truncate_start());
        }
        // The caret shows while the bar has the keyboard.
        field = field.child(El::default().w((1.5 * s).round().max(1.0)).h(16.0 * s).bg(if find.typing { t.accent } else { [0.0; 4] }));
        if find.input.text().is_empty() && find.input.preedit.is_empty() {
            field = field.child(El::default().w(2.0 * s)).child(ui::text("Find", 13.0 * s, t.text_dim));
        } else if !find.input.after_caret().is_empty() {
            field = field.child(ui::text(find.input.after_caret(), 13.0 * s, t.text).truncate());
        }
        let button = |id: Id, glyph: &str| ui::row().id(id).w(26.0 * s).h(26.0 * s).center().radius(5.0 * s).hover_bg(t.hover_strong).child(self.icon(glyph, 9.0, t.text_dim));
        let bar = ui::row()
            .id(ID_FIND)
            .w((360.0 * s).min(rect.w - 28.0 * s).max(120.0 * s))
            .pad(12.0 * s, 0.0)
            .gap(4.0 * s)
            .bg(t.panel)
            .radius(8.0 * s)
            .border(1.0, if find.typing { t.accent } else { t.panel_border })
            .child(field)
            .child(ui::text(count, 11.5 * s, if find.done && find.search.total() == 0 && !find.input.text().is_empty() { t.waiting } else { t.text_dim }).truncate())
            .child(El::default().w(4.0 * s))
            .child(button(ID_FIND_OLDER, "\u{E70E}"))
            .child(button(ID_FIND_NEWER, "\u{E70D}"))
            .child(button(ID_FIND_CLOSE, "\u{E8BB}"));
        let right = (self.size.0 as f32 - rect.x - rect.w).max(0.0) + 18.0 * s;
        Some(ui::col().child(El::default().h(rect.y + 8.0 * s)).child(ui::row().child(ui::spacer()).child(bar).child(El::default().w(right))))
    }

    /// Where the link under the pointer leads, at the foot of the pane.
    fn link_tree(&self) -> Option<El> {
        let (s, t, rect) = (self.scale, &self.theme, self.pane_rect);
        let uri: String = self.link.as_ref()?.uri.chars().take(120).collect();
        let label = ui::row().h(24.0 * s).pad(9.0 * s, 0.0).bg(t.panel).radius(5.0 * s).border(1.0, t.panel_border).child(ui::text(uri, 11.5 * s, t.text_dim));
        let below = (self.size.1 as f32 - rect.y - rect.h).max(0.0) + 8.0 * s;
        Some(ui::col().child(ui::spacer()).child(ui::row().child(El::default().w(rect.x + 8.0 * s)).child(label).child(ui::spacer())).child(El::default().h(below)))
    }

    pub fn selection_text(&self) -> Option<String> {
        self.tabs.get(self.active)?.session()?.term.selection_text().filter(|t| !t.is_empty())
    }

    pub fn clear_selection(&mut self) {
        self.leave_vi(); // copied: done with, too
        if let Some(s) = self.active_session() {
            s.term.clear_selection();
        }
    }

    /// Advance time-based behaviour. While a selection drag holds the
    /// pointer above or below the pane, scroll and extend the selection.
    /// Returns true if another frame is wanted soon.
    pub fn tick(&mut self) -> bool {
        self.notices.retain(|n| !n.expired());
        self.tick_selection()
    }

    fn tick_selection(&mut self) -> bool {
        if !self.selecting {
            return false;
        }
        let (Some(at), geometry) = (self.select_point(), self.select_geometry()) else { return false };
        let due = self.last_autoscroll.elapsed() >= std::time::Duration::from_millis(30);
        let Some(s) = self.active_session() else { return false };
        if s.term.select_autoscroll() == 0 {
            return false;
        }
        if due {
            s.term.select_autoscroll_tick(at, geometry);
            self.last_autoscroll = std::time::Instant::now();
        }
        true
    }

    /// The wheel turned by `rows` (positive is up, towards older output).
    /// Goes to the program if it tracks the mouse, becomes arrow keys in
    /// full-screen programs that ask for that, and otherwise scrolls the
    /// scrollback.
    pub fn wheel(&mut self, rows: f32, mod_bits: u16) {
        if let Some(p) = &mut self.palette {
            // Do not scroll the shell behind a modal, or change an answer
            // to a confirmation question by accident.
            if matches!(p.mode, Mode::Commands | Mode::Sessions | Mode::MoveTab) {
                p.wheel_rest -= rows;
                let steps = p.wheel_rest.trunc() as isize;
                p.wheel_rest -= steps as f32;
                if steps != 0 {
                    self.palette_move(steps);
                }
            }
            return;
        }
        if self.review.is_some() {
            return self.review_scroll(-(rows.round() as isize));
        }
        if self.scroll_rail(rows) {
            return;
        }
        // The wheel acts on the pane under the pointer without moving focus.
        let previous = self.focus_under_pointer();
        self.wheel_focused(rows, mod_bits);
        if let Some(id) = previous {
            self.set_focus(id);
        }
    }

    fn wheel_focused(&mut self, rows: f32, mod_bits: u16) {
        let Some((x, y)) = self.pane_pointer() else { return };
        let total = rows + self.wheel_rest;
        let steps = total.trunc();
        self.wheel_rest = total - steps;
        let (steps, up) = ((steps.abs() as usize).min(50), steps > 0.0);
        if steps == 0 {
            return;
        }
        let geometry = self.mouse_geometry();
        let Some(s) = self.active_session() else { return };
        if s.term.mouse_tracking() && mod_bits & mods::SHIFT == 0 {
            let button = Some(if up { MouseButton::WheelUp } else { MouseButton::WheelDown });
            for _ in 0..steps {
                s.mouse(geometry, &MouseInput { action: MouseAction::Press, button, mods: mod_bits, x, y, any_pressed: false });
            }
        } else if s.term.alt_screen() && s.term.dec_mode(1007) {
            let key = if up { sys::GHOSTTY_KEY_ARROW_UP } else { sys::GHOSTTY_KEY_ARROW_DOWN };
            for _ in 0..steps {
                s.key(&KeyInput { key, action: KeyAction::Press, mods: 0, consumed_mods: 0, text: None, unshifted: '\0' });
            }
        } else {
            s.term.scroll_rows(if up { -(steps as isize) } else { steps as isize });
        }
    }

    /// Scroll the scrollback by whole pages (negative is up).
    pub fn scroll_pages(&mut self, pages: isize) {
        if let Some(s) = self.active_session() {
            let rows = (s.grid.1 as isize - 1).max(1);
            s.term.scroll_rows(pages * rows);
        }
    }

    /// Scroll to the prompt before the top of the view (negative) or
    /// after it, in a pane whose shell marks its prompts.
    pub fn scroll_prompts(&mut self, delta: isize) {
        if let Some(s) = self.active_session() {
            s.term.scroll_prompts(delta);
        }
    }

    /// Paste text into whatever has keyboard focus.
    pub fn paste(&mut self, text: &str) {
        if let Some(p) = &mut self.palette {
            p.input.insert(&text.replace(['\r', '\n'], " "));
            p.selected = 0;
        } else if self.settings_inside() {
            // Into the field being edited; the caller saves what results.
            let _ = self.settings_key(None, Default::default(), None, Some(&text.replace(['\r', '\n'], " ")));
        } else if self.finding() {
            self.find_text(text.lines().next().unwrap_or_default());
        } else {
            self.leave_vi();
            if let Some(s) = self.active_session() {
                s.paste(text);
            }
        }
    }

    // ------------------------------------------------------------ palette

    pub fn toggle_palette(&mut self) {
        if self.palette.take().is_none() {
            self.refresh_profiles();
            self.refresh_imports();
            self.review = None;
            self.palette = Some(Palette::default());
        }
    }

    pub fn tab_list(&mut self) {
        self.review = None;
        let mut p = Palette::default();
        p.input.insert("@");
        self.palette = Some(p);
    }

    /// Whether a panel over the window has the keyboard and the mouse.
    fn modal(&self) -> bool {
        self.palette.is_some() || self.review.is_some() || self.settings_inside()
    }

    /// Whether the settings dialog is open over this window, not in one
    /// of its own.
    fn settings_inside(&self) -> bool {
        self.settings.is_some() && !self.settings_apart
    }

    /// Where the pointer is for the dialog: in its window, or in this one.
    fn settings_pointer(&self) -> Option<(f32, f32)> {
        if self.settings_apart { self.settings_at } else { self.pointer }
    }

    /// A list over this window takes the place of a dialog over it.
    fn close_settings_inside(&mut self) {
        if self.settings_inside() {
            self.close_settings();
        }
    }

    pub fn close_settings(&mut self) {
        if let Some(settings) = self.settings.take() {
            self.settings_advanced = settings.advanced;
        }
        self.settings_at = None;
    }

    /// Whether the pointer is where the dialog's window is moved by.
    pub fn settings_on_header(&self) -> bool {
        matches!((&self.settings, self.settings_at), (Some(st), Some(at)) if st.on_header(&self.settings_frame, at, self.dialog_scale()))
    }

    /// Where the window is moved from, as the last frame showed it: the
    /// bar's empty stretch, where `action_at` finds `DragWindow`, unless
    /// something takes the click first.
    pub fn caption(&self, border: f32) -> crate::caption::Regions {
        let mut regions = crate::caption::Regions { border, ..Default::default() };
        if self.modal() || self.tab_menu.is_some() {
            return regions; // a scrim covers the bar, or a click there puts the menu away
        }
        regions.caption.extend(self.frame.rect(ID_DRAG));
        regions.above = self.frame.above(ID_DRAG);
        regions.above.extend(self.notice_frame.hits().filter(|(id, _)| *id >= ID_NOTICE).map(|(_, r)| r));
        regions.above.extend(self.find_frame.hits().map(|(_, r)| r));
        regions
    }

    /// The scale the dialog is drawn at: its own window's, or this one's.
    fn dialog_scale(&self) -> f32 {
        if self.settings_apart && self.settings_scale > 0.0 { self.settings_scale } else { self.scale }
    }

    /// Where the settings window is moved from, as its last frame showed it.
    pub fn settings_caption(&self, border: f32) -> crate::caption::Regions {
        let mut regions = crate::caption::Regions { border, ..Default::default() };
        if let Some(st) = &self.settings {
            let size = (self.settings_size.0 as f32, self.settings_size.1 as f32);
            (regions.caption, regions.above) = st.header(&self.settings_frame, size, self.dialog_scale());
        }
        regions
    }

    /// Draw the dialog into a window of its own, `size` pixels large.
    pub fn render_settings(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, renderer: &mut Renderer, target: &wgpu::TextureView, size: (u32, u32)) {
        self.settings_size = size;
        self.settings_quads.clear();
        self.settings_frame = Frame::default();
        if let Some(st) = self.settings.as_mut() {
            let tree = st.tree(&settings_cx!(self));
            self.settings_frame = ui::render(&tree, (size.0 as f32, size.1 as f32), self.settings_at, &mut self.painter.glyphs, &mut self.settings_quads);
        }
        self.upload_atlas(queue, renderer);
        renderer.draw_ui(device, queue, target, size, &self.settings_quads, self.theme.panel);
    }

    // ----------------------------------------------------------- settings

    pub fn toggle_settings(&mut self) {
        if self.settings.is_some() {
            self.close_settings();
        } else {
            let mut settings = Settings::new();
            settings.advanced = self.settings_advanced;
            self.open_settings(settings);
        }
    }

    /// Look again at which profiles there are and which is in use.
    /// Look again for other terminals' settings files.
    pub fn refresh_imports(&mut self) {
        self.imports = crate::import::sources().into_iter().map(|s| (s.kind.name().to_string(), s.path.display().to_string())).collect();
    }

    pub fn refresh_profiles(&mut self) {
        self.profiles = if self.config_file.is_empty() { Vec::new() } else { crate::profiles::list(std::path::Path::new(&self.config_file)) };
    }

    fn open_settings(&mut self, settings: Settings) {
        if self.font_lists.1.is_empty() {
            self.font_lists = self.painter.glyphs.families();
        }
        self.shells = settings::detect_shells();
        self.shaders = settings::list_shaders(self.config.dir.as_deref());
        self.refresh_imports();
        self.refresh_profiles();
        if !self.settings_apart {
            self.palette = None;
        }
        self.settings = Some(settings);
    }

    /// Open the settings dialog on a named page, for screenshots.
    pub fn show_settings(&mut self, page: &str) {
        self.open_settings(Settings::new());
        self.settings = Some(Settings::at(page, &settings_cx!(self)));
    }

    fn settings_done(&mut self) {
        // "Show in folder": point the file manager at the config file.
        if self.settings.as_mut().is_some_and(|s| std::mem::take(&mut s.show_file)) {
            let file = std::path::Path::new(&self.config_file);
            let shown = if cfg!(windows) && file.exists() {
                std::process::Command::new("explorer.exe").arg(format!("/select,{}", self.config_file)).spawn().map(drop)
            } else {
                let folder = file.parent().unwrap_or(file);
                let _ = std::fs::create_dir_all(folder);
                open_with_system(folder)
            };
            if let Err(e) = shown {
                self.notify(&format!("Could not open the folder of {}: {e}", self.config_file), true);
            }
        }
        if self.settings.as_ref().is_some_and(|s| s.closed) {
            self.close_settings();
        }
    }

    /// The left button went down while the dialog is open. Returns the
    /// changes to make to the config file, as do the methods below.
    pub fn settings_press(&mut self) -> Vec<Edit> {
        let pointer = self.settings_pointer();
        let (Some(st), Some(pointer)) = (self.settings.as_mut(), pointer) else { return Vec::new() };
        let edits = st.press(&self.settings_frame, pointer, &settings_cx!(self));
        self.settings_done();
        edits
    }

    /// Hover styles depend on which control is under the pointer. Keep
    /// exact positions for clicks and always process motion during a drag.
    pub fn move_settings_pointer(&mut self, pos: (f32, f32)) -> bool {
        let previous = self.settings_at.replace(pos);
        self.settings.as_ref().is_some_and(Settings::dragging)
            || previous.and_then(|(x, y)| self.settings_frame.hit(x, y)) != self.settings_frame.hit(pos.0, pos.1)
    }

    pub fn settings_drag(&mut self) -> Vec<Edit> {
        let pointer = self.settings_pointer();
        let (Some(st), Some(pointer)) = (self.settings.as_mut(), pointer) else { return Vec::new() };
        if !st.dragging() {
            return Vec::new();
        }
        st.drag(&self.settings_frame, pointer, &settings_cx!(self))
    }

    pub fn settings_release(&mut self) {
        if let Some(st) = &mut self.settings {
            st.release();
        }
    }

    pub fn settings_wheel(&mut self, rows: f32) {
        let pointer = self.settings_pointer();
        if let Some(st) = self.settings.as_mut() {
            if let Some(pointer) = pointer {
                // The dialog's own layout: the window's knows nothing of the list.
                st.hover(&self.settings_frame, pointer);
            }
            st.wheel(rows, &settings_cx!(self));
        }
    }

    pub fn settings_recording(&self) -> bool {
        self.settings.as_ref().is_some_and(|s| s.recording())
    }

    pub fn settings_key(&mut self, code: Option<winit::keyboard::KeyCode>, mods: winit::keyboard::ModifiersState, edit: Option<EditKey>, text: Option<&str>) -> Vec<Edit> {
        let Some(st) = self.settings.as_mut() else { return Vec::new() };
        let edits = st.key(code, mods, edit, text, &settings_cx!(self));
        self.settings_done();
        edits
    }

    /// What an input method is composing for the dialog's field.
    pub fn settings_preedit(&mut self, text: &str) {
        if let Some(st) = self.settings.as_mut() {
            st.preedit(text);
        }
    }

    /// The dialog's field being typed in, as it was last drawn.
    pub fn settings_ime_area(&self) -> Option<ui::Rect> {
        self.settings.as_ref()?.typing_at(&self.settings_frame)
    }

    // ------------------------------------------------------------- agents

    /// Ask for the name of a new agent.
    pub fn prompt_agent(&mut self) {
        if self.only_here("Starting an agent from here") {
            return;
        }
        self.close_settings_inside();
        self.palette = Some(Palette { mode: Mode::Agent, ..Palette::default() });
    }

    /// Start an agent under `name`: give it a git worktree of its own in
    /// the configured repository, and a tab running the agent command.
    pub fn start_agent(&mut self, name: &str) {
        let name = name.trim();
        // The repository: the one set, else where the focused pane is.
        let Some(dir) = self.config.agent.repo.clone().or_else(|| self.pane_dir()).or_else(|| std::env::current_dir().ok()) else { return self.notify("There is no directory to start the agent in.", true) };
        let (place, made) = match agent::prepare(&dir, name, None) {
            Ok(prepared) => prepared,
            Err(e) => return self.notify(&format!("Could not start the agent: {e}\nSet the repository under Settings, Agents."), true),
        };
        let command = self.config.agent.command.clone();
        let Some((id, pane)) = self.spawn_pane_in(Some(&command), Some(&place.path), name) else { return };
        self.active = self.push_tab(id, pane);
        self.sidebar = true;
        self.notify(&format!("Agent {name} works on branch {} in {}{}", place.branch, place.path.display(), if made { "" } else { " (an existing worktree)" }), false);
    }

    /// The directory of the focused pane: where its shell says it is, if
    /// it says, else where it was started. None when neither is known,
    /// or when the directory is no longer there.
    fn pane_dir(&self) -> Option<std::path::PathBuf> {
        if self.machine().is_some() {
            return None;
        }
        let s = self.tabs.get(self.active)?.session()?;
        let said = s.term.pwd().and_then(|pwd| beacon_vt::directory_of(&pwd)).map(std::path::PathBuf::from).filter(|p| p.is_dir());
        said.or_else(|| (!s.cwd.is_empty()).then(|| std::path::PathBuf::from(&s.cwd)).filter(|p| p.is_dir()))
    }

    /// The directory of the focused pane on the machine its shell is on,
    /// as that shell says it.
    fn dir_there(&self) -> Option<std::path::PathBuf> {
        self.current_directory().map(std::path::PathBuf::from)
    }

    /// The agents' panes in tab order: tab, pane, name and status.
    fn agents(&self) -> Vec<(usize, PaneId, &str, Status)> {
        let mut all = Vec::new();
        for (index, tab) in self.tabs.iter().enumerate() {
            for (id, _, pane) in tab.tree.leaves() {
                if !pane.session.label.is_empty() {
                    all.push((index, id, pane.session.label.as_str(), pane.session.status));
                }
            }
        }
        all
    }

    /// Show the pane of agent number `n` of the sidebar.
    pub fn select_agent(&mut self, n: usize) {
        self.review = None;
        let Some((tab, pane)) = self.agents().get(n).map(|a| (a.0, a.1)) else { return };
        self.select(tab);
        if let Some(tab) = self.tabs.get_mut(tab) {
            tab.focus = pane;
            if tab.zoomed {
                tab.zoomed = false;
            }
        }
    }

    // ------------------------------------------------------------- review

    /// Where each agent works, in the order of `agents`. A pane that was
    /// given no directory runs where Beacon was started.
    fn agent_dirs(&self) -> Vec<String> {
        let here = || std::env::current_dir().map(|p| p.display().to_string()).unwrap_or_default();
        let mut all = Vec::new();
        for tab in &self.tabs {
            for (_, _, pane) in tab.tree.leaves() {
                if !pane.session.label.is_empty() {
                    all.push(if pane.session.cwd.is_empty() { here() } else { pane.session.cwd.clone() });
                }
            }
        }
        all
    }

    pub fn reviewing(&self) -> bool {
        self.review.is_some()
    }

    /// Show what the agents have changed, or put the view away.
    pub fn toggle_review(&mut self) {
        if self.review.take().is_some() || self.only_here("Reviewing changes") {
            return;
        }
        self.palette = None;
        let shown = self.tabs.get(self.active).map(|tab| (self.active, tab.focus));
        let selected = self.agents().iter().position(|a| Some((a.0, a.1)) == shown).unwrap_or(0);
        let (tx, rx) = std::sync::mpsc::channel();
        let statuses = self.agents().iter().map(|a| a.3).collect();
        self.review = Some(Review { selected, scroll: 0, asked: String::new(), statuses, reports: Default::default(), pending: Default::default(), tx, rx });
        self.review_load();
    }

    /// Read what every agent has changed. Git is asked on threads of
    /// their own, so a large repository does not hold the window up.
    pub fn review_load(&mut self) {
        let dirs = self.agent_dirs();
        let wake = self.wake.clone();
        let Some(r) = self.review.as_mut() else { return };
        for dir in dirs {
            if dir.is_empty() || !r.pending.insert(dir.clone()) {
                continue;
            }
            let (tx, wake) = (r.tx.clone(), wake.clone());
            std::thread::spawn(move || {
                let report = crate::review::report(std::path::Path::new(&dir));
                if tx.send((dir, report)).is_ok() {
                    wake();
                }
            });
        }
    }

    /// Open the view and wait for what it shows, for snapshots and tests.
    pub fn show_review(&mut self) {
        if self.review.is_none() {
            self.toggle_review();
        }
        if let Some(r) = self.review.as_mut() {
            while !r.pending.is_empty() {
                let Ok((dir, report)) = r.rx.recv_timeout(std::time::Duration::from_secs(20)) else { break };
                r.pending.remove(&dir);
                r.reports.insert(dir, report);
            }
        }
    }

    /// Take in what the threads have read. Returns whether anything came.
    fn review_pump(&mut self) -> bool {
        if self.review.is_none() {
            return false;
        }
        // An agent that has stopped working, to rest or to ask, has
        // likely changed something; so has one that came or went.
        let now: Vec<Status> = self.agents().iter().map(|a| a.3).collect();
        let before = self.review.as_ref().map(|r| r.statuses.clone()).unwrap_or_default();
        if now != before {
            let stopped = now.len() != before.len() || now.iter().zip(&before).any(|(now, before)| now != before && *now != Status::Busy);
            if let Some(r) = self.review.as_mut() {
                r.statuses = now;
            }
            if stopped {
                self.review_load();
            }
        }
        let Some(r) = self.review.as_mut() else { return false };
        let mut changed = false;
        while let Ok((dir, report)) = r.rx.try_recv() {
            r.pending.remove(&dir);
            r.reports.insert(dir, report);
            changed = true;
        }
        changed
    }

    /// The changes of the agent being shown, once they are read.
    fn review_report(&self) -> Option<&crate::review::Report> {
        let r = self.review.as_ref()?;
        r.reports.get(self.agent_dirs().get(r.selected)?)
    }

    fn review_size(&self) -> (f32, f32) {
        let s = self.scale;
        ((self.size.0 as f32 - 48.0 * s).min(1180.0 * s).max(240.0 * s), (self.size.1 as f32 - 72.0 * s).max(200.0 * s))
    }

    /// How many lines of a difference the view has room for.
    fn review_room(&self) -> usize {
        let s = self.scale;
        (((self.review_size().1 - (49.0 + 41.0 + 8.0) * s) / (REVIEW_LINE * s)).floor() as usize).max(1)
    }

    pub fn review_scroll(&mut self, lines: isize) {
        let most = self.review_report().map_or(0, |p| p.lines.len()).saturating_sub(self.review_room()) as isize;
        if let Some(r) = self.review.as_mut() {
            r.scroll = (r.scroll as isize).saturating_add(lines).clamp(0, most) as usize;
        }
    }

    pub fn review_page(&mut self, pages: isize) {
        self.review_scroll(pages * (self.review_room() as isize - 2).max(1));
    }

    pub fn review_pick(&mut self, n: usize) {
        let count = self.agents().len();
        if let Some(r) = self.review.as_mut().filter(|_| n < count) {
            (r.selected, r.scroll) = (n, 0);
        }
    }

    /// A key while the view is open. Returns what to do, if the key asks
    /// for something outside the view.
    pub fn review_key(&mut self, key: EditKey) -> Option<Action> {
        let count = self.agents().len();
        let (selected, scroll) = self.review.as_ref().map(|r| (r.selected, r.scroll))?;
        match key {
            EditKey::Escape => return Some(Action::Review),
            EditKey::Enter if count > 0 => return Some(Action::SelectAgent(selected)),
            EditKey::Delete if count > 0 => return Some(Action::RemoveAgent(selected)),
            EditKey::Up if count > 0 => self.review_pick((selected + count - 1) % count),
            EditKey::Down if count > 0 => self.review_pick((selected + 1) % count),
            EditKey::Home => self.review_scroll(isize::MIN / 2),
            EditKey::End => self.review_scroll(isize::MAX / 2),
            // From one file of the difference to the next.
            EditKey::Left | EditKey::Right => {
                let files: Vec<usize> = self.review_report().map(|p| p.lines.iter().enumerate().filter(|(_, l)| l.kind == crate::review::Kind::File).map(|(n, _)| n).collect()).unwrap_or_default();
                let to = if key == EditKey::Right { files.iter().find(|n| **n > scroll) } else { files.iter().rev().find(|n| **n < scroll) };
                if let Some(to) = to {
                    self.review_scroll(*to as isize - scroll as isize);
                }
            }
            _ => {}
        }
        None
    }

    /// A letter typed while the view is open.
    pub fn review_letter(&mut self, text: &str) -> Option<Action> {
        let selected = self.review.as_ref()?.selected;
        match text.to_ascii_lowercase().as_str() {
            "r" => self.review_load(),
            "m" => return Some(Action::MergeAgent(selected)),
            _ => {}
        }
        None
    }

    // ------------------------------------------------------ merge, remove

    /// Ask whether to merge the agent being shown, or remove it.
    pub fn review_ask(&mut self, remove: bool) {
        if let Some(n) = self.review.as_ref().map(|r| r.selected) {
            self.prompt_agent_job(n, remove);
        }
    }

    /// For a picture of it: ask what to do about a merge of the agent
    /// being shown that did not go through, as if these files conflicted.
    pub fn review_ask_conflict(&mut self, files: &[&str]) {
        let Some(n) = self.review.as_ref().map(|r| r.selected) else { return };
        let Some(dir) = self.agent_dirs().get(n).cloned() else { return };
        let (branch, into) = self.review.as_ref().and_then(|r| r.reports.get(&dir)).map_or(("agent/fix".to_string(), "master".to_string()), |p| (p.branch.clone(), p.into.clone()));
        self.stuck(dir, agent::Stuck::Conflict { branch, into, files: files.iter().map(|f| f.to_string()).collect() }, false);
    }

    /// Ask whether to merge the branch of the agent at `n` of the view
    /// into the main checkout, or with `remove` whether to remove it.
    /// What cannot be done is said instead of asked.
    pub fn prompt_agent_job(&mut self, n: usize, remove: bool) {
        let Some(name) = self.agents().get(n).map(|a| a.2.to_string()) else { return };
        let Some(dir) = self.agent_dirs().get(n).cloned() else { return };
        let Some(r) = self.review.as_mut() else { return };
        let problem = match r.reports.get(&dir) {
            None => Some("Still reading what the agent has changed. Try again in a moment.".to_string()),
            Some(p) if p.problem.is_some() => Some(format!("{name} is not in a git repository.")),
            Some(p) if p.main => Some(format!("{name} works in the repository's main checkout, not in a worktree of its own, so there is nothing to {}.", if remove { "remove" } else { "merge" })),
            Some(p) if !remove && p.counts.commits == 0 && p.uncommitted > 0 => Some(format!("{} has no commits to merge: its {} not committed. Have the agent commit first.", p.branch, if p.uncommitted == 1 { "one change is".to_string() } else { format!("{} changes are", p.uncommitted) })),
            Some(p) if !remove && p.counts.commits == 0 => Some(format!("{} has no commits to merge.", p.branch)),
            Some(_) => None,
        };
        match problem {
            Some(problem) => self.notify(&problem, true),
            None => {
                r.asked = dir;
                self.palette = Some(Palette { mode: if remove { Mode::Remove(n) } else { Mode::Merge(n) }, ..Palette::default() });
            }
        }
    }

    /// The directory of the agent at `n`, if it is the one asked about.
    fn asked_dir(&self, n: usize) -> Option<String> {
        let dir = self.agent_dirs().get(n).cloned()?;
        self.review.as_ref().filter(|r| r.asked == dir).map(|_| dir)
    }

    /// The two answers to whether the agent at `n` should be merged, or
    /// removed; leaving things as they are comes first.
    fn job_entries(&self, n: usize, remove: bool) -> Vec<Entry> {
        let Some(name) = self.agents().get(n).map(|a| a.2) else { return Vec::new() };
        let Some(dir) = self.asked_dir(n) else { return Vec::new() };
        let Some(p) = self.review.as_ref().and_then(|r| r.reports.get(&dir)) else { return Vec::new() };
        let commits = agent::count(p.counts.commits, "commit", "commits");
        let files = agent::count(p.uncommitted, "uncommitted change", "uncommitted changes");
        let entry = |label: String, action| Entry::new(label, action);
        if remove {
            let label = match (p.counts.commits > 0, p.uncommitted > 0) {
                (false, false) => format!("Remove {name}: its pane, its worktree and its branch"),
                (true, false) => format!("Remove {name} and lose {commits} never merged"),
                (false, true) => format!("Remove {name} and lose {files}"),
                (true, true) => format!("Remove {name} and lose {commits} never merged, {files}"),
            };
            vec![entry(format!("Keep agent {name}"), Action::TogglePalette), entry(label, Action::ConfirmRemoveAgent(n, p.counts.commits > 0 || p.uncommitted > 0))]
        } else {
            let left = if p.uncommitted > 0 { format!("; {files} left behind") } else { String::new() };
            vec![entry(format!("Leave {} as it is", p.branch), Action::TogglePalette), entry(format!("Merge {commits} of {} into {}{left}", p.branch, p.into), Action::ConfirmMergeAgent(n))]
        }
    }

    /// Do `work` on a thread of its own, and hear of it in `jobs_pump`.
    fn job(&self, work: impl FnOnce() -> Job + Send + 'static) {
        let (tx, wake) = (self.jobs.0.clone(), self.wake.clone());
        std::thread::spawn(move || {
            if tx.send(work()).is_ok() {
                wake();
            }
        });
    }

    /// Merge the branch of the agent at `n`, as was asked about.
    pub fn merge_agent(&mut self, n: usize) {
        self.palette = None;
        let Some(dir) = self.asked_dir(n) else { return };
        self.job(move || match agent::merge(std::path::Path::new(&dir)) {
            Ok(done) => Job::Done(done, false),
            Err(stuck) => Job::Stuck(dir, stuck, false),
        });
    }

    /// The directory of the agent at `n`, if its merge is the one that
    /// did not go through and is being asked about.
    fn stuck_dir(&self, n: usize) -> Option<String> {
        let dir = self.agent_dirs().get(n).cloned()?;
        self.stuck.as_ref().filter(|(of, _)| *of == dir).map(|_| dir)
    }

    /// What can be done about the merge of the agent at `n`: leaving
    /// things as they are comes first.
    fn stuck_entries(&self, n: usize) -> Vec<Entry> {
        let Some(name) = self.agents().get(n).map(|a| a.2) else { return Vec::new() };
        let Some((_, stuck)) = self.stuck.as_ref().filter(|_| self.stuck_dir(n).is_some()) else { return Vec::new() };
        let entry = |label: String, action| Entry::new(label, action);
        match stuck {
            agent::Stuck::Conflict { branch, into, .. } => vec![
                entry("Leave it: nothing was changed".into(), Action::TogglePalette),
                entry(format!("Ask {name} to merge {into} into {branch} and settle them there"), Action::SettleByAgent(n)),
                entry(format!("Settle them yourself: start the merge, in a new tab on {into}"), Action::SettleByHand(n)),
            ],
            agent::Stuck::Underway { into, files, .. } => {
                let finish = if files.is_empty() { "Finish it: everything is settled".to_string() } else { format!("Finish it, once {} settled and added", if files.len() == 1 { format!("{} is", files[0]) } else { format!("{} files are", files.len()) }) };
                vec![entry("Leave it under way".into(), Action::TogglePalette), entry(finish, Action::FinishMerge(n)), entry(format!("Undo it: put {into} back as it was"), Action::AbortMerge(n))]
            }
            agent::Stuck::Other(_) => Vec::new(),
        }
    }

    /// Have the agent at `n` merge the main branch into its own and
    /// settle the conflicts there: the request is typed into its pane.
    pub fn settle_by_agent(&mut self, n: usize) {
        self.palette = None;
        if self.stuck_dir(n).is_none() {
            return;
        }
        let Some((_, agent::Stuck::Conflict { branch, into, files })) = self.stuck.take() else { return };
        let Some((tab, pane, name)) = self.agents().get(n).map(|a| (a.0, a.1, a.2.to_string())) else { return };
        let Some(pane) = self.tabs.get_mut(tab).and_then(|t| t.tree.get_mut(pane)) else { return };
        pane.session.paste(&agent::settle_request(&branch, &into, &files));
        pane.session.text("\r");
        self.notify(&format!("Asked {name} to merge {into} into {branch} and settle the conflicts. When it has, merge again."), false);
    }

    /// Start the merge of the agent at `n` and leave it under way, for
    /// the user to settle in a tab on the main checkout.
    pub fn settle_by_hand(&mut self, n: usize) {
        self.palette = None;
        let Some(dir) = self.stuck_dir(n) else { return };
        self.stuck = None;
        self.job(move || match agent::merge_by_hand(std::path::Path::new(&dir)) {
            Ok(done) => Job::Done(done, false),
            Err(stuck) => Job::Stuck(dir, stuck, true),
        });
    }

    /// Finish the merge under way of the agent at `n`, or with `undo` undo it.
    pub fn end_merge(&mut self, n: usize, undo: bool) {
        self.palette = None;
        let Some(dir) = self.stuck_dir(n) else { return };
        self.stuck = None;
        self.job(move || {
            let dir = std::path::Path::new(&dir);
            match if undo { agent::merge_abort(dir) } else { agent::merge_finish(dir) } {
                Ok(done) => Job::Done(done, false),
                Err(e) => Job::Done(e, true),
            }
        });
    }

    /// A merge did not go through: ask what to do about it, when there
    /// is something to do; one started for the user gets its tab.
    fn stuck(&mut self, dir: String, stuck: agent::Stuck, started: bool) {
        let n = self.agent_dirs().iter().position(|d| *d == dir);
        match (&stuck, n) {
            (agent::Stuck::Underway { repo, .. }, _) if started => {
                self.notify(&stuck.text(), false);
                let repo = repo.clone();
                self.review = None;
                if let Some((id, pane)) = self.spawn_pane_in(None, Some(&repo), "") {
                    self.active = self.push_tab(id, pane);
                }
            }
            (agent::Stuck::Conflict { .. } | agent::Stuck::Underway { .. }, Some(n)) if self.review.is_some() => {
                self.stuck = Some((dir, stuck));
                self.palette = Some(Palette { mode: Mode::Stuck(n), ..Palette::default() });
            }
            _ => self.notify(&stuck.text(), true),
        }
        self.review_load();
    }

    /// Remove the agent at `n`, as was asked about: first see that it
    /// may be, then close its panes, then remove its worktree and branch.
    pub fn remove_agent(&mut self, n: usize, lose: bool) {
        self.palette = None;
        let Some(dir) = self.asked_dir(n) else { return };
        self.job(move || match agent::removable(std::path::Path::new(&dir), lose) {
            Ok(()) => Job::Leave(dir, lose),
            Err(e) => Job::Done(e, true),
        });
    }

    /// Take in what the threads have done. Returns whether anything came.
    fn jobs_pump(&mut self) -> bool {
        let mut changed = false;
        while let Ok(job) = self.jobs.1.try_recv() {
            changed = true;
            match job {
                Job::Done(text, error) => {
                    self.notify(&text, error);
                    self.review_load();
                }
                Job::Stuck(dir, stuck, started) => self.stuck(dir, stuck, started),
                Job::Checked(found, asked) => self.checked(found, asked),
                Job::Found(pipe, None) => self.machine_window = Some(pipe),
                Job::Found(pipe, Some(problem)) => {
                    let machine = beacon_mux::machine_of(&pipe).unwrap_or_default().to_string();
                    self.notify(&format!("Could not show the sessions of {machine}: {problem}"), true);
                }
                Job::Reached(client) => self.reached(*client),
                Job::Updated(done) => {
                    self.updating = false;
                    match done {
                        Ok(next) => self.restart = Some(next),
                        Err(e) => self.notify(&format!("Beacon was not updated: {e}"), true),
                    }
                }
                Job::Leave(dir, lose) => {
                    self.leave(&dir);
                    self.job(move || match agent::remove(std::path::Path::new(&dir), lose) {
                        Ok(done) => Job::Done(done, false),
                        Err(e) => Job::Done(e, true),
                    });
                }
            }
        }
        changed
    }

    /// Close the panes of the agent working in `dir`, so that nothing
    /// holds its worktree. The window keeps a tab: it would close with
    /// its last one, and the removal with it.
    fn leave(&mut self, dir: &str) {
        loop {
            let found = self.tabs.iter().enumerate().find_map(|(index, tab)| tab.tree.leaves().into_iter().find(|(_, _, pane)| !pane.session.label.is_empty() && pane.session.cwd == dir).map(|(id, _, _)| (index, id)));
            let Some((tab, id)) = found else { break };
            if self.tabs.len() == 1 && self.tabs[0].tree.len() == 1 {
                self.new_tab(None);
            }
            self.remove_pane(tab, id);
        }
        let count = self.agents().len();
        if let Some(r) = self.review.as_mut() {
            r.reports.remove(dir);
            (r.selected, r.scroll) = (r.selected.min(count.saturating_sub(1)), 0);
        }
    }

    fn review_tree(&self, r: &Review) -> El {
        use crate::review::Kind;
        let (s, t) = (self.scale, &self.theme);
        let (agents, dirs) = (self.agents(), self.agent_dirs());
        let (width, height) = self.review_size();
        let (green, red) = (ui::rgba(t.palette[2], 1.0), ui::rgba(t.palette[1], 1.0));
        let button = |id: Id, label: &str| ui::row().id(id).h(26.0 * s).pad(10.0 * s, 0.0).radius(6.0 * s).bg(t.hover).hover_bg(t.hover_strong).child(ui::text(label, 11.5 * s, t.text));
        let rule = || El::default().h(1.0).bg(t.panel_border);
        let header = ui::row()
            .h(48.0 * s)
            .pad(16.0 * s, 0.0)
            .gap(8.0 * s)
            .child(ui::text("Agents\u{2019} changes", 14.0 * s, t.text).bold())
            .child(ui::spacer())
            .child(button(ID_REVIEW_MERGE, "Merge   M"))
            .child(button(ID_REVIEW_REMOVE, "Remove   Del"))
            .child(button(ID_REVIEW_REFRESH, "Refresh   R"))
            .child(button(ID_REVIEW_GO, "Go to pane   Enter"))
            .child(button(ID_REVIEW_CLOSE, "Close   Esc"));

        // The agents, each with how much it has changed.
        let list_w = (250.0 * s).min(width * 0.4);
        // Given their height, so that they start at the top of the panel.
        let body_h = height - 49.0 * s;
        let mut list = ui::col().w(list_w).h(body_h).pad(8.0 * s, 8.0 * s).gap(2.0 * s);
        for (n, (_, _, name, status)) in agents.iter().enumerate() {
            let dot = status_dot(t, *status);
            let mut about = ui::row().gap(8.0 * s);
            match dirs.get(n).and_then(|dir| r.reports.get(dir)) {
                None => about = about.child(ui::text("Reading\u{2026}", 11.0 * s, t.text_dim)),
                Some(p) if p.problem.is_some() => about = about.child(ui::text("Not in a git repository", 11.0 * s, t.text_dim).truncate()),
                Some(p) if p.counts.files == 0 && p.counts.commits == 0 => about = about.child(ui::text("No changes", 11.0 * s, t.text_dim)),
                Some(p) => {
                    let files = if p.counts.files == 1 { "1 file".to_string() } else { format!("{} files", p.counts.files) };
                    about = about.child(ui::text(files, 11.0 * s, t.text_dim)).child(ui::text(format!("+{}", p.counts.added), 11.0 * s, green)).child(ui::text(format!("\u{2212}{}", p.counts.removed), 11.0 * s, red));
                }
            }
            let words = ui::col().w(list_w - 16.0 * s - 20.0 * s - 17.0 * s).gap(3.0 * s).child(ui::text(*name, 12.5 * s, t.text).truncate()).child(about);
            let mut row = ui::row().id(ID_REVIEW_ITEM + n as Id).h(46.0 * s).pad(10.0 * s, 0.0).gap(10.0 * s).radius(7.0 * s).hover_bg(t.hover).child(El::default().w(7.0 * s).h(7.0 * s).radius(3.5 * s).bg(dot)).child(words);
            if n == r.selected {
                row = row.bg(t.selected);
            }
            list = list.child(row);
        }
        if agents.is_empty() {
            let hint = self.hints.get(&Action::NewAgent).map_or("the command palette".to_string(), |keys| keys.clone());
            list = list.child(ui::col().pad(6.0 * s, 6.0 * s).gap(4.0 * s).child(ui::text("No agents yet.", 12.0 * s, t.text_dim)).child(ui::text(format!("Start one with {hint}."), 12.0 * s, t.text_dim).truncate()));
        }

        // The difference of the one chosen.
        let diff_w = width - list_w - 1.0;
        let room = self.review_room();
        let report = dirs.get(r.selected).and_then(|dir| r.reports.get(dir));
        let mut top = ui::row().w(diff_w).h(40.0 * s).pad(14.0 * s, 0.0).gap(12.0 * s);
        let lines_h = room as f32 * REVIEW_LINE * s;
        let mut lines = ui::col().w(diff_w - 12.0 * s).h(lines_h);
        let says = |text: &str| ui::row().h(40.0 * s).pad(14.0 * s, 0.0).child(ui::text(text, 12.5 * s, t.text_dim));
        let mut bar = El::default().w(4.0 * s);
        match report {
            None if agents.is_empty() => lines = lines.child(says("An agent works in a git worktree of its own; what it changes there shows here.")),
            None => lines = lines.child(says("Reading what changed\u{2026}")),
            Some(p) if p.problem.is_some() => {
                top = top.child(ui::text("Nothing to show", 12.5 * s, t.text));
                lines = lines.child(says(p.problem.as_deref().unwrap_or_default()));
            }
            Some(p) => {
                let commits = if p.counts.commits == 1 { "1 commit".to_string() } else { format!("{} commits", p.counts.commits) };
                top = top
                    .child(ui::text(p.branch.as_str(), 12.5 * s, t.text).font(Font::Mono).truncate())
                    .child(ui::text(format!("since {}", p.base), 11.5 * s, t.text_dim))
                    .child(ui::text(commits, 11.5 * s, t.text_dim))
                    .child(ui::text(format!("+{}", p.counts.added), 11.5 * s, green))
                    .child(ui::text(format!("\u{2212}{}", p.counts.removed), 11.5 * s, red));
                if p.uncommitted > 0 {
                    top = top.child(ui::text(format!("{} not committed", p.uncommitted), 11.5 * s, t.waiting));
                }
                top = top.child(ui::spacer());
                if p.lines.is_empty() {
                    lines = lines.child(says("Nothing has changed since the branch began."));
                } else {
                    let last = (r.scroll + room).min(p.lines.len());
                    top = top.child(ui::text(format!("lines {}\u{2013}{} of {}", r.scroll + 1, last, p.lines.len()), 11.0 * s, t.text_dim));
                }
                for line in p.lines.iter().skip(r.scroll).take(room) {
                    let (ink, ground) = match line.kind {
                        Kind::Added => (green, Some(ui::rgba(t.palette[2], 0.10))),
                        Kind::Removed => (red, Some(ui::rgba(t.palette[1], 0.10))),
                        Kind::File => (t.text, Some(t.hover)),
                        Kind::Hunk => (t.accent, None),
                        Kind::Note => (t.text_dim, None),
                        Kind::Same => (t.text_dim, None),
                    };
                    let mut text = ui::text(line.text.as_str(), 12.0 * s, ink).font(Font::Mono).truncate();
                    if line.kind == Kind::File {
                        text = text.bold();
                    }
                    let mut row = ui::row().w(diff_w - 12.0 * s).h(REVIEW_LINE * s).pad(14.0 * s, 0.0).child(text);
                    if let Some(ground) = ground {
                        row = row.bg(ground);
                    }
                    lines = lines.child(row);
                }
                // Where in the difference the view is.
                if p.lines.len() > room {
                    let track = room as f32 * REVIEW_LINE * s;
                    let thumb = (track * room as f32 / p.lines.len() as f32).max(18.0 * s);
                    let at = (track - thumb) * r.scroll as f32 / (p.lines.len() - room) as f32;
                    bar = ui::col().w(4.0 * s).h(track).radius(2.0 * s).bg(t.sunken).child(El::default().h(at)).child(El::default().w(4.0 * s).h(thumb).radius(2.0 * s).bg(t.text_dim));
                }
            }
        }
        let keys = ui::text("\u{2191}\u{2193} agent    \u{2190}\u{2192} file    PgUp PgDn scroll", 11.0 * s, t.text_dim);
        let diff = ui::col().w(diff_w).h(body_h).child(top.child(El::default().w(12.0 * s)).child(keys)).child(rule()).child(El::default().h(4.0 * s)).child(ui::row().w(diff_w).h(lines_h).child(lines).child(El::default().w(4.0 * s)).child(bar));
        let body = ui::row().h(body_h).child(list).child(El::default().w(1.0).h(body_h).bg(t.panel_border)).child(diff);
        let panel = ui::col().id(ID_PALETTE).w(width).h(height).bg(t.panel).radius(10.0 * s).border(1.0, t.panel_border).child(header).child(rule()).child(body);
        ui::col().id(ID_SCRIM).align_center().bg(t.scrim).child(El::default().h(36.0 * s)).child(panel)
    }

    /// Name the focused pane of a tab as an agent's, for screenshots.
    pub fn label_tab(&mut self, index: usize, label: &str, status: Status) {
        if let Some(session) = self.tabs.get_mut(index).and_then(|t| t.session_mut()) {
            session.label = label.to_string();
            session.status = status;
        }
    }

    /// The commands matching `query`, in display order.
    fn entries(&self, query: &str) -> Vec<Entry> {
        // The prompts for a name: one thing to do with it.
        let name = query.trim();
        let one = |label: String, action| if name.is_empty() { Vec::new() } else { vec![Entry { detail: String::new(), session: None, dot: None, label, hint: "Enter".into(), action }] };
        match self.palette.as_ref().map(|p| p.mode).unwrap_or_default() {
            Mode::Agent => return one(format!("Start agent \u{201c}{name}\u{201d} in its own worktree"), Action::StartAgent),
            Mode::Rename => return one(format!("Rename session {} to \u{201c}{name}\u{201d}", self.renamed()), Action::ApplyRename),
            Mode::MoveTab => return self.move_entries(query),
            Mode::Machine => return one(format!("Show the sessions of {name} in a new window"), Action::OpenMachine),
            Mode::RenameTab if name.is_empty() => return vec![Entry { detail: String::new(), session: None, dot: None, label: "Use the automatic name".into(), hint: "Enter".into(), action: Action::AutoTabName(self.naming) }],
            Mode::RenameTab => return one(format!("Name the tab \u{201c}{name}\u{201d}"), Action::ApplyTabName),
            Mode::Older => {
                let entry = |label: &str, action| Entry::new(label, action);
                return vec![entry("Leave them running", Action::TogglePalette), entry("End them; windows of the earlier version lose their shells", Action::ConfirmEndOlder)];
            }
            Mode::Update => {
                let entry = |label: String, action| Entry::new(label, action);
                let Some(release) = &self.update else { return Vec::new() };
                let mut all = Vec::new();
                if let Some((true, kept)) = self.update_how {
                    let label = if kept {
                        format!("Update to Beacon {} and restart; the shells kept running end", release.version)
                    } else if self.persistent() {
                        format!("Update to Beacon {} and restart; sessions keep running", release.version)
                    } else {
                        format!("Update to Beacon {} and restart; this window\u{2019}s shells end", release.version)
                    };
                    all.push(entry(label, Action::ConfirmUpdate));
                }
                all.push(entry(format!("Read what is new in Beacon {}", release.version), Action::OpenRelease));
                all.push(entry("Not now".into(), Action::TogglePalette));
                return all;
            }
            Mode::Sessions => return self.session_entries(query),
            Mode::End(index) => return self.end_entries(index),
            Mode::Merge(n) => return self.job_entries(n, false),
            Mode::Remove(n) => return self.job_entries(n, true),
            Mode::Stuck(n) => return self.stuck_entries(n),
            Mode::Commands => {}
        }
        // A leading @ narrows the palette to open tabs. Avoid constructing
        // unrelated commands, profiles and import entries in this view.
        if let Some(filter) = name.strip_prefix('@') {
            let filter = filter.trim().to_lowercase();
            let mut tabs: Vec<_> = self.tabs.iter().enumerate().filter_map(|(i, tab)| {
                let number = i + 1;
                let label = format!("{number}   {}", tab.title());
                if !filter.is_empty() && !matches(&filter, &label) {
                    return None;
                }
                let hint = if i == self.active { "Current".into() } else { String::new() };
                Some(Entry { label, action: Action::SelectTab(i), dot: Some(tab.status()), hint, detail: String::new(), session: None })
            }).collect();
            if let Ok(number @ 1..) = filter.parse::<usize>() {
                tabs.sort_by_key(|e| e.action != Action::SelectTab(number - 1));
            }
            return tabs;
        }
        let fixed = [
            ("New tab", Action::NewTab),
            ("Close tab", Action::CloseCurrentTab),
            ("Split pane right", Action::SplitRight),
            ("Split pane down", Action::SplitDown),
            ("Close pane", Action::ClosePane),
            ("Zoom pane", Action::ZoomPane),
            (if self.focus_mode { "Exit Focus mode" } else { "Enter Focus mode" }, Action::FocusMode),
            ("Increase font size", Action::FontBigger),
            ("Decrease font size", Action::FontSmaller),
            ("Reset font size", Action::FontReset),
            ("Copy selection", Action::Copy),
            ("Paste", Action::Paste),
            ("Next tab", Action::NextTab),
            ("Previous tab", Action::PrevTab),
            ("Switch to tab\u{2026}", Action::TabList),
            (if self.vertical_tabs && !self.sidebar { "Use horizontal tabs" } else { "Use vertical tabs" }, Action::VerticalTabs),
            ("Scroll to bottom", Action::ScrollBottom),
            (if self.shader_on { "Turn shader effect off" } else { "Turn shader effect on" }, Action::ToggleShader),
            (if self.maximized { "Restore window" } else { "Maximize window" }, Action::ToggleMaximize),
            ("Minimize window", Action::Minimize),
            ("Settings", Action::ToggleSettings),
            ("New agent\u{2026}", Action::NewAgent),
            ("Review agents\u{2019} changes", Action::Review),
            ("Find in this pane\u{2026}", Action::Find),
            (if self.vi_active() { "Leave vi mode" } else { "Vi mode: move, select and copy by keys" }, Action::ViMode),
            ("Go to the previous prompt", Action::PrevPrompt),
            ("Go to the next prompt", Action::NextPrompt),
            ("Sessions\u{2026}", Action::Sessions),
            ("New session", Action::NewSession),
            ("Sessions of another machine\u{2026}", Action::Machine),
            ("Rename session\u{2026}", Action::RenameSession),
            ("Rename tab\u{2026}", Action::RenameTab),
            (if self.sidebar { "Hide agents" } else { "Show agents" }, Action::ToggleSidebar),
            ("Quit Beacon", Action::CloseWindow),
        ];
        let mut all: Vec<Entry> = fixed.into_iter().map(|(label, action)| Entry { detail: String::new(), session: None, dot: None, label: label.into(), hint: self.hints.get(&action).cloned().unwrap_or_default(), action }).collect();
        all.extend(self.tabs.iter().enumerate().map(|(i, tab)| Entry::new(format!("Go to tab {}: {}", i + 1, tab.title()), Action::SelectTab(i))));
        all.extend(self.profiles.iter().enumerate().filter(|(_, p)| !p.in_use).map(|(i, p)| Entry::new(format!("Load profile: {}", p.name), Action::LoadProfile(i))));
        all.extend(self.imports.iter().enumerate().map(|(i, (name, _))| Entry::new(format!("Import the look of {name}"), Action::Import(i))));
        let mut more: Vec<(String, Action)> = Vec::new();
        if self.current_directory().is_some() {
            more.push(("Copy current directory".into(), Action::CopyDirectory));
        }
        if self.persistent() {
            more.push((format!("Detach: close this window, session {} keeps running", self.session_name), Action::Detach));
            more.push(("Next session".into(), Action::NextSession));
            more.push(("Previous session".into(), Action::PrevSession));
            more.push(("Last session".into(), Action::LastSession));
            more.push(("Move this tab to a session\u{2026}".into(), Action::MoveTab));
            more.push(("Move this pane to a window of its own".into(), Action::PaneWindow));
        }
        if let Some(name) = self.calling.first() {
            more.push((format!("Go to the waiting session: {name}"), Action::GoWaiting));
        }
        match &self.update {
            Some(release) => more.push((format!("Update Beacon to {}\u{2026}", release.version), Action::Update)),
            None if self.updating => more.push(("Update Beacon: looking for a newer version\u{2026}".into(), Action::Update)),
            None => more.push(("Update Beacon: look for a newer version".into(), Action::Update)),
        }
        more.push(("Check for updates".into(), Action::CheckUpdates));
        all.extend(more.into_iter().map(|(label, action)| Entry { detail: String::new(), session: None, dot: None, label, hint: self.hints.get(&action).cloned().unwrap_or_default(), action }));
        if !self.older.is_empty() {
            all.push(Entry::new("End the earlier version\u{2019}s shells\u{2026}", Action::EndOlder));
        }
        if !name.is_empty() {
            let query = name.to_lowercase();
            let binding = self.bindings.iter().find(|b| b.label.eq_ignore_ascii_case(name) || b.chord.eq_ignore_ascii_case(name));
            let mut ranked: Vec<_> = all.into_iter().filter_map(|mut e| {
                if let Some(b) = binding.filter(|b| b.action == e.action) {
                    e.hint.clone_from(&b.label);
                    return Some((0, e));
                }
                let label = e.label.to_lowercase();
                let rank = if label == query || e.hint.eq_ignore_ascii_case(&query) {
                    0
                } else if label.starts_with(&query) {
                    1
                } else if query.split_whitespace().all(|word| label.contains(word)) {
                    2
                } else if query.contains('+') && e.hint.to_lowercase().contains(&query) {
                    3
                } else {
                    return None;
                };
                Some((rank, e))
            }).collect();
            ranked.sort_by_key(|(rank, _)| *rank);
            return ranked.into_iter().map(|(_, e)| e).collect();
        }
        all
    }

    /// Text typed or committed by an input method: goes to the palette
    /// when it is open, otherwise to the active terminal.
    pub fn text(&mut self, text: &str) {
        self.preedit.clear(); // what was being composed is this text now
        if let Some(p) = &mut self.palette {
            p.input.insert(text);
            p.selected = 0;
        } else if self.settings_inside() {
            let _ = self.settings_key(None, Default::default(), None, Some(text));
        } else if self.finding() {
            self.find_text(text);
        } else if self.vi_active() {
            // (A command more than a letter long comes key by key.)
            if let Some(c) = text.chars().next() {
                self.vi_key(ViKey::Char(c));
            }
        } else if let Some(s) = self.active_session() {
            s.text(text);
        }
    }

    fn find_text(&mut self, text: &str) {
        if let Some(find) = self.tabs.get_mut(self.active).and_then(|t| t.find_mut()) {
            find.input.insert(text);
            self.find_changed();
        }
    }

    /// Text an input method is still composing: shown where it will go,
    /// in the palette, the search bar, the dialog or at the terminal's cursor.
    pub fn preedit(&mut self, text: &str) {
        self.preedit.clear();
        if let Some(p) = &mut self.palette {
            p.input.preedit = text.to_string();
        } else if self.settings_inside() {
            self.settings_preedit(text);
        } else if let Some(find) = self.tabs.get_mut(self.active).and_then(|t| t.find_mut()).filter(|find| find.typing) {
            find.input.preedit = text.to_string();
        } else if !self.reviewing() {
            self.preedit = text.chars().filter(|c| !c.is_control()).collect();
        }
    }

    /// Where an input method should show what it offers: by the field
    /// being typed in, or by the terminal's cursor. Some only when that
    /// is somewhere else than when this was last asked.
    pub fn take_ime_area(&mut self) -> Option<ui::Rect> {
        let at = if self.palette.is_some() {
            self.overlay_frame.rect(ID_PALETTE)
        } else if self.settings_inside() {
            self.settings_ime_area()
        } else if self.finding() {
            self.find_frame.rect(ID_FIND)
        } else {
            self.ime_at.filter(|_| !self.modal())
        };
        if at.is_none() || at == self.ime_told {
            return None;
        }
        self.ime_told = at;
        at
    }

    fn palette_move(&mut self, steps: isize) {
        let Some(p) = &self.palette else { return };
        let last = self.entries(p.input.text()).len().saturating_sub(1);
        if let Some(p) = &mut self.palette {
            p.selected = p.selected.saturating_add_signed(steps).min(last);
        }
    }

    pub fn palette_page(&mut self, down: bool) {
        let Some(p) = &self.palette else { return };
        if matches!(p.mode, Mode::Commands | Mode::Sessions | Mode::MoveTab) {
            let shown = self.overlay_frame.hits().filter(|(id, _)| (ID_PALETTE_ITEM..ID_NOTICE).contains(id)).count().max(1);
            self.palette_move(if down { shown as isize } else { -(shown as isize) });
        }
    }

    /// Handle a key while the palette is open. Returns the action to run.
    pub fn palette_key(&mut self, key: EditKey) -> Option<Action> {
        let p = self.palette.as_ref()?;
        let entries = match key {
            EditKey::Enter | EditKey::Up | EditKey::Down => self.entries(p.input.text()),
            EditKey::Delete if p.mode == Mode::Sessions && p.input.text().is_empty() => self.entries(""),
            _ => Vec::new(),
        };
        let p = self.palette.as_mut()?;
        let n = entries.len().max(1);
        match key {
            EditKey::Escape => return Some(Action::TogglePalette),
            EditKey::Enter => return entries.get(p.selected).map(|e| e.action),
            EditKey::Up => p.selected = (p.selected + n - 1) % n,
            EditKey::Down => p.selected = (p.selected + 1) % n,
            EditKey::Left => p.input.left(),
            EditKey::Right => p.input.right(),
            EditKey::Home => p.input.home(),
            EditKey::End => p.input.end(),
            EditKey::Backspace => {
                p.input.backspace();
                p.selected = 0;
            }
            // On a session, with nothing typed, Delete asks to end it.
            EditKey::Delete if p.mode == Mode::Sessions && p.input.text().is_empty() => return entries.get(p.selected).and_then(|e| e.session).map(Action::EndSession),
            EditKey::Delete => {
                p.input.delete();
                p.selected = 0;
            }
        }
        None
    }

    /// F2 in the list of sessions: a new name for the one marked.
    pub fn palette_rename(&self) -> Option<Action> {
        let p = self.palette.as_ref().filter(|p| p.mode == Mode::Sessions)?;
        self.entries(p.input.text()).get(p.selected).and_then(|e| e.session).map(Action::RenameListed)
    }

    /// The action under a point, from the last rendered frame. While the
    /// palette is open it is modal: the chrome behind it does not respond.
    pub fn action_at(&self, x: f32, y: f32) -> Option<Action> {
        if let Some(id) = self.notice_frame.hit(x, y).filter(|id| *id >= ID_NOTICE) {
            return Some(Action::DismissNotice((id - ID_NOTICE) as usize));
        }
        // The menu of a tab takes the click: on one of its rows, or
        // anywhere else, which puts it away.
        if let Some((number, _)) = self.tab_menu {
            return Some(match self.menu_frame.hit(x, y) {
                Some(ID_MENU_RENAME) => Action::RenameTabNumbered(number),
                Some(ID_MENU_AUTO) => Action::AutoTabName(number),
                Some(ID_MENU_CLOSE) => self.tab_numbered(number).map_or(Action::CloseTabMenu, Action::CloseTab),
                Some(id) if (ID_MENU_COLOR..=ID_MENU_COLOR + TAB_COLORS.len() as Id).contains(&id) => Action::ColorTab(number, (id - ID_MENU_COLOR).checked_sub(1).map(|n| TAB_COLORS[n as usize])),
                Some(_) => Action::TabMenuPress,
                None => Action::CloseTabMenu,
            });
        }
        if let Some(p) = &self.palette {
            return match self.overlay_frame.hit(x, y)? {
                ID_SCRIM => Some(Action::TogglePalette),
                id if id >= ID_SESSION_END => Some(Action::EndSession((id - ID_SESSION_END) as usize)),
                id if id >= ID_SESSION_RENAME => Some(Action::RenameListed((id - ID_SESSION_RENAME) as usize)),
                id if id >= ID_PALETTE_ITEM => self.entries(p.input.text()).get((id - ID_PALETTE_ITEM) as usize).map(|e| e.action),
                _ => None,
            };
        }
        if let Some(r) = &self.review {
            return match self.overlay_frame.hit(x, y)? {
                ID_SCRIM | ID_REVIEW_CLOSE => Some(Action::Review),
                ID_REVIEW_REFRESH => Some(Action::ReviewRefresh),
                ID_REVIEW_MERGE => Some(Action::MergeAgent(r.selected)),
                ID_REVIEW_REMOVE => Some(Action::RemoveAgent(r.selected)),
                ID_REVIEW_GO => Some(Action::SelectAgent(r.selected)),
                id if id >= ID_REVIEW_ITEM => Some(Action::ReviewPick((id - ID_REVIEW_ITEM) as usize)),
                _ => None,
            };
        }
        if self.settings_inside() {
            return None; // the dialog answers the mouse itself
        }
        match self.find_frame.hit(x, y) {
            Some(ID_FIND_OLDER) => return Some(Action::FindOlder),
            Some(ID_FIND_NEWER) => return Some(Action::FindNewer),
            Some(ID_FIND_CLOSE) => return Some(Action::FindClose),
            Some(_) => return Some(Action::Find), // the bar itself: not a click on the terminal
            None => {}
        }
        let hit = self.frame.hit(x, y)?;
        if let Some(action) = workspace::action(hit) {
            return Some(action);
        }
        Some(match hit {
            ID_NEW_TAB => Action::NewTab,
            ID_TAB_LIST => Action::TabList,
            ID_SETTINGS => Action::ToggleSettings,
            ID_FIND_OPEN => Action::Find,
            ID_SESSIONS => Action::Sessions,
            ID_AGENT_NEW => Action::NewAgent,
            ID_REVIEW_OPEN => Action::Review,
            id if id >= ID_AGENT => Action::SelectAgent((id - ID_AGENT) as usize),
            ID_DRAG => Action::DragWindow,
            ID_MINIMIZE => Action::Minimize,
            ID_MAXIMIZE => Action::ToggleMaximize,
            ID_CLOSE => Action::CloseWindow,
            id if id >= ID_TAB_CLOSE => Action::CloseTab((id - ID_TAB_CLOSE) as usize),
            id if id >= ID_TAB => Action::SelectTab((id - ID_TAB) as usize),
            _ => return None,
        })
    }

    // -------------------------------------------------------------- trees

    fn icon(&self, glyph: &str, px: f32, color: ui::Color) -> El {
        ui::text(glyph, px * self.scale, color).font(Font::Icons)
    }

    fn chrome_tree(&mut self) -> El {
        if self.focus_mode {
            return ui::col().child(ui::slot(ID_PANE));
        }
        let rail = self.rail_tree();
        let (s, t) = (self.scale, &self.theme);

        // Fit the tabs between the fixed parts of the bar. When they get
        // crowded, inactive tabs lose their close button; when even that
        // is not enough, show the tabs around the active one and a count
        // of the rest.
        let wide = self.size.0 as f32 / s;
        let vertical = self.rail_visible() && self.vertical_tabs && !self.sidebar;
        let n = if vertical { 0 } else { self.tabs.len() };
        let gap = 4.0 * s;
        // The session's name, when there are sessions: a button to the list.
        let session = self.session_name().filter(|_| wide >= 560.0).map(|name| self.machine().map_or(name.to_string(), |machine| format!("{machine}: {name}"))).map(|name| name.chars().take(if wide < 640.0 { 0 } else if wide < 850.0 { 10 } else { 20 }).collect::<String>());
        let chip_w = session.as_ref().map_or(0.0, |name| (48.0 + 7.5 * name.chars().count() as f32) * s);
        let (buttons_left, buttons_right) = SYSTEM_BUTTONS;
        let commands = wide >= 800.0;
        let actions = if wide < 460.0 { 0.0 } else { 76.0 };
        let mut avail = self.size.0 as f32 - (145.0 + actions + if commands { 112.0 } else { 0.0 } + buttons_left + buttons_right) * s - chip_w;
        let compact = avail / (n.max(1) as f32) < 110.0 * s;
        // The active tab keeps room for some of its title and its close button.
        let active_extra = if compact && wide >= 400.0 { 52.0 * s } else { 0.0 };
        avail -= active_extra;
        let min_w = if compact { 48.0 * s } else { 94.0 * s };
        let fits = |space: f32| (((space + gap) / (min_w + gap)).floor().max(1.0)) as usize;
        let visible = if n <= fits(avail) { n } else { fits(avail - 40.0 * s).min(n) };
        let first = (self.active + 1).saturating_sub(visible).min(n - visible);

        let tab_bg = [t.tab_active[0], t.tab_active[1], t.tab_active[2], self.tab_opacity];
        let tabs = self.tabs.iter().enumerate().skip(first).take(visible).map(|(i, tab)| {
            let active = i == self.active;
            let mut el = ui::row()
                .id(ID_TAB + i as Id)
                .h(34.0 * s)
                .shrink()
                .min_w(if active { min_w + active_extra } else { min_w })
                .max_w(220.0 * s)
                .pad(if compact { 10.0 * s } else { 12.0 * s }, 0.0)
                .gap(if compact { 6.0 * s } else { 10.0 * s })
                .radius(7.0 * s)
                .hover_bg(if active { tab_bg } else { t.hover })
                .child(match (tab.status(), tab.color) {
                    // The dot tells what the tab's shells are doing. One
                    // the user gave a colour keeps it, and is larger, with
                    // a ring around it while a shell waits for the user.
                    (status, Some(color)) => {
                        let dot = El::default().w(8.0 * s).h(8.0 * s).radius(4.0 * s).bg(ui::rgb(color));
                        if status == Status::Waiting { ui::row().w(14.0 * s).h(14.0 * s).center().radius(7.0 * s).border((1.5 * s).max(1.0), t.waiting).child(dot) } else { dot }
                    }
                    (status, None) => El::default().w(6.0 * s).h(6.0 * s).radius(3.0 * s).bg(match status {
                        Status::Waiting => t.waiting,
                        Status::Busy => t.accent,
                        Status::Idle if active => t.accent,
                        Status::Idle => [t.text_dim[0], t.text_dim[1], t.text_dim[2], 0.5],
                    }),
                })
                .child({
                    let title = ui::text(tab.title(), 13.0 * s, if active { t.text } else { t.text_dim }).truncate();
                    if active { title.bold() } else { title }
                })
                .children(tab.progress().map(|(words, failed)| ui::text(words, 11.0 * s, if failed { t.danger } else { t.text_dim })));
            if active || !compact {
                el = el.child(ui::row().id(ID_TAB_CLOSE + i as Id).w(18.0 * s).h(18.0 * s).center().radius(4.0 * s).hover_bg(t.hover_strong).child(self.icon("\u{E8BB}", 8.0, t.text_dim)));
            }
            if active { el.bg(tab_bg).border(1.0, [t.panel_border[0], t.panel_border[1], t.panel_border[2], t.panel_border[3] * self.tab_opacity]) } else { el }
        });
        let hidden = n - visible;
        let more = (hidden > 0 && wide >= 395.0).then(|| ui::row().id(ID_TAB_LIST).w(36.0 * s).h(30.0 * s).center().radius(7.0 * s).bg(t.sunken).hover_bg(t.hover_strong).child(ui::text(format!("+{hidden}"), 12.0 * s, t.text_dim)));

        let window_button = |id: Id, glyph: &str, hover: ui::Color| ui::row().id(id).w(46.0 * s).fill_h().center().hover_bg(hover).hover_fg(t.text).child(self.icon(glyph, 10.0, t.text_dim));

        let mut title_bar = ui::row()
            .h(TITLE_BAR_HEIGHT * s)
            .gap(4.0 * s)
            .child(El::default().w((4.0 + buttons_left) * s))
            .child(self.workspace_button(vertical))
            .children(vertical.then(|| ui::row().shrink().gap(10.0 * s)
                .child(ui::text("Beacon", 14.0 * s, t.text).bold())
                .child(ui::text("/", 14.0 * s, t.text_dim))
                .child(ui::text(self.tabs.get(self.active).map(Tab::title).unwrap_or_default(), 13.0 * s, t.text_dim).truncate())))
            .children(tabs)
            .children(more)
            .children((!vertical && wide >= 340.0).then(|| self.tool_button(ID_NEW_TAB, "\u{E710}")))
            .child(ui::spacer().min_w(if wide < 500.0 { 4.0 } else { 32.0 } * s).fill_h().id(ID_DRAG))
            .children(commands.then(|| self.commands_button()))
            .children(session.map(|name| ui::row().id(ID_SESSIONS).max_w(chip_w).h(28.0 * s).pad(10.0 * s, 0.0).gap(8.0 * s).radius(7.0 * s).hover_bg(t.hover).child(self.icon("\u{E7C4}", 11.0, t.text_dim)).child(ui::text(name, 12.0 * s, t.text_dim).truncate()).children((!self.calling.is_empty()).then(|| El::default().w(7.0 * s).h(7.0 * s).radius(3.5 * s).bg(t.waiting)))))
            .child(El::default().w(if chip_w > 0.0 { 6.0 * s } else { 0.0 }));
        if wide >= 460.0 {
            title_bar = title_bar.child(self.tool_button(ID_FIND_OPEN, "\u{E721}")).child(self.tool_button(ID_SETTINGS, "\u{E713}"));
        }
        if buttons_right > 0.0 {
            title_bar = title_bar
                .child(window_button(ID_MINIMIZE, "\u{E921}", t.hover))
                .child(window_button(ID_MAXIMIZE, if self.maximized { "\u{E923}" } else { "\u{E922}" }, t.hover))
                .child(window_button(ID_CLOSE, "\u{E8BB}", t.danger));
        }

        let body = ui::row().grow().children(rail).child(ui::slot(ID_PANE).fill_h());
        ui::col().bg([t.chrome[0], t.chrome[1], t.chrome[2], self.opacity])
            .child(title_bar).child(El::default().h(1.0).bg(t.panel_border))
            .child(body).children(self.status_bar())
    }

    fn palette_tree(&self, p: &Palette) -> El {
        let (s, t) = (self.scale, &self.theme);
        let entries = self.entries(p.input.text());
        let width = (560.0 * s).min(self.size.0 as f32 - 32.0 * s).max(120.0 * s);

        let commands = p.mode == Mode::Commands;
        let tabs = commands && p.input.text().trim_start().starts_with('@');
        let glyph = if tabs { "\u{E7C4}" } else { "\u{E721}" };
        let mut field = ui::row().h(48.0 * s).pad(16.0 * s, 0.0).child(self.icon(glyph, 14.0, t.accent)).child(El::default().w(12.0 * s));
        let empty = p.input.text().is_empty() && p.input.preedit.is_empty();
        if !p.input.before_caret().is_empty() {
            field = field.child(ui::text(p.input.before_caret(), 14.0 * s, t.text).truncate_start());
        }
        if !p.input.preedit.is_empty() {
            field = field.child(ui::text(p.input.preedit.as_str(), 14.0 * s, t.accent).truncate_start());
        }
        field = field.child(El::default().w((1.5 * s).round().max(1.0)).h(18.0 * s).bg(t.accent));
        let stuck_said = self.stuck.as_ref().map(|(_, stuck)| stuck.text().lines().next().unwrap_or_default().to_string()).unwrap_or_default();
        if empty {
            field = field.child(El::default().w(2.0 * s)).child(ui::text(
                match p.mode {
                    Mode::Agent => "Name the new agent, such as fix-login",
                    Mode::Sessions => "Go to a session, or type a name for a new one",
                    Mode::Rename => "The session's new name",
                    Mode::End(_) => "End the session? What its shells are running is lost",
                    Mode::Merge(_) => "Merge the agent\u{2019}s branch into the main checkout?",
                    Mode::Remove(_) => "Remove the agent? Its pane closes; its worktree and branch are deleted",
                    Mode::Stuck(_) => match self.stuck.as_ref().map(|(_, stuck)| stuck) {
                        Some(agent::Stuck::Underway { .. }) => "A merge of the agent\u{2019}s branch is under way in the main checkout",
                        // Which files, in the first line of what happened.
                        Some(_) => stuck_said.as_str(),
                        None => "The agent\u{2019}s branch does not merge as it is",
                    },
                    Mode::Older => "End the shells an earlier version of Beacon left running?",
                    Mode::Update => "Update Beacon?",
                    Mode::MoveTab => "Move this tab to a session, or type a name for a new one",
                    Mode::RenameTab => "The tab\u{2019}s name; none for the automatic one",
                    Mode::Machine => "A machine as ssh knows it, such as me@workshop",
                    Mode::Commands => "Search commands or shortcuts",
                },
                14.0 * s,
                t.text_dim,
            ).truncate());
        } else if !p.input.after_caret().is_empty() {
            field = field.child(ui::text(p.input.after_caret(), 14.0 * s, t.text).truncate());
        }

        if commands {
            if p.input.text() == "@" && p.input.preedit.is_empty() && p.input.after_caret().is_empty() {
                field = field.child(ui::text(" Tab name or number", 14.0 * s, t.text_dim).truncate());
            }
            let position = format!("{} / {}", (p.selected + 1).min(entries.len()), entries.len());
            field = field.child(ui::spacer()).child(El::default().w(10.0 * s)).child(ui::text(position, 11.5 * s, t.text_dim));
        }

        // As many rows as the window has room for; keep the selected one in view.
        let pitch = if entries.iter().any(|e| e.session.is_some()) { 54.0 } else if commands { 40.0 } else { 36.0 };
        // More of the session marked: each of its shells, and the end of a screen.
        let marked = entries.get(p.selected).and_then(|e| e.session).and_then(|n| self.sessions.get(n)).filter(|_| p.mode == Mode::Sessions);
        let (shells, screen): (Vec<&str>, Vec<&str>) = marked.map(|m| (if m.shells.len() > 1 { m.shells.iter().map(String::as_str).take(6).collect() } else { Vec::new() }, m.screen.lines().collect())).unwrap_or_default();
        let more_h = if shells.is_empty() && screen.is_empty() { 0.0 } else { (shells.len() as f32 * 18.0 + screen.len() as f32 * 15.0 + if screen.is_empty() { 20.0 } else { 40.0 }) * s };
        let room = ((self.size.1 as f32 - 180.0 * s - more_h) / (pitch * s)).floor().max(1.0) as usize;
        let shown = PALETTE_ROWS.min(room);
        // Keep room below the selection so wheel and page navigation reveal
        // upcoming commands, even before the highlight reaches the last row.
        let first = if commands {
            p.selected.saturating_sub(shown / 2).min(entries.len().saturating_sub(shown))
        } else {
            (p.selected + 1).saturating_sub(shown)
        };
        let keycap = |label: &str| ui::row().h(21.0 * s).pad(7.0 * s, 0.0).radius(5.0 * s)
            .bg(t.sunken).border(1.0, t.panel_border).child(ui::text(label, 11.0 * s, t.text_dim));
        let rows = entries.iter().enumerate().skip(first).take(shown).map(|(i, e)| {
            // A session: its name and where it stands, what it runs
            // under that, and its own two buttons.
            if let Some(n) = e.session {
                let dot = El::default().w(7.0 * s).h(7.0 * s).radius(3.5 * s).bg(status_dot(t, e.dot.unwrap_or_default()));
                let button = |id: Id, label: &str| ui::row().id(id).h(24.0 * s).pad(8.0 * s, 0.0).center().radius(6.0 * s).hover_bg(t.hover_strong).hover_fg(t.text).child(ui::text(label, 11.0 * s, t.text_dim));
                let words_w = (width - 12.0 * s - 24.0 * s - 19.0 * s - 132.0 * s).max(60.0 * s);
                let top = ui::row().w(words_w).gap(10.0 * s).child(ui::text(e.label.as_str(), 13.0 * s, t.text).bold().truncate()).child(ui::spacer()).child(ui::text(e.hint.as_str(), 11.0 * s, t.text_dim));
                let words = ui::col().w(words_w).gap(4.0 * s).child(top).child(ui::text(e.detail.as_str(), 11.5 * s, t.text_dim).truncate());
                let mut row = ui::row().id(ID_PALETTE_ITEM + i as Id).h(52.0 * s).pad(12.0 * s, 0.0).gap(12.0 * s).radius(6.0 * s).hover_bg(t.hover).child(dot).child(words).child(ui::spacer()).child(button(ID_SESSION_RENAME + n as Id, "Rename")).child(button(ID_SESSION_END + n as Id, "End"));
                if i == p.selected {
                    row = row.bg(t.selected);
                }
                return row;
            }
            let mut row = ui::row().id(ID_PALETTE_ITEM + i as Id).h((pitch - 2.0) * s).pad(12.0 * s, 0.0).gap(12.0 * s).radius(6.0 * s).hover_bg(t.hover);
            if let Some(status) = e.dot {
                row = row.child(El::default().w(7.0 * s).h(7.0 * s).radius(3.5 * s).bg(status_dot(t, status)));
            }
            if commands && !tabs {
                let glyph = match e.action {
                    Action::NewTab | Action::NewSession => "\u{E710}",
                    Action::ClosePane | Action::CloseCurrentTab | Action::CloseWindow => "\u{E711}",
                    Action::FontBigger | Action::FontSmaller | Action::FontReset => "\u{E8D2}",
                    Action::ToggleSettings => "\u{E713}",
                    Action::ToggleShader => "\u{E790}",
                    Action::Find | Action::ZoomPane => "\u{E721}",
                    Action::NewAgent | Action::Review | Action::ToggleSidebar => "\u{E99A}",
                    Action::RenameSession | Action::RenameTab => "\u{E70F}",
                    Action::TabList | Action::SelectTab(_) | Action::Sessions => "\u{E7C4}",
                    Action::Copy => "\u{E923}",
                    Action::Paste => "\u{E8F1}",
                    Action::SplitRight | Action::SplitDown => "\u{E756}",
                    _ => "\u{E7C4}",
                };
                row = row.child(self.icon(glyph, 12.0, if i == p.selected { t.accent } else { t.text_dim }));
            }
            let label = ui::text(e.label.as_str(), 13.0 * s, t.text).truncate();
            row = row.child(if commands && i == p.selected { label.bold() } else { label }).child(ui::spacer());
            if !e.hint.is_empty() {
                row = row.child(if commands { keycap(&e.hint) } else { ui::text(e.hint.as_str(), 11.5 * s, t.text_dim) });
            }
            if i == p.selected {
                row = row.bg(t.selected);
            }
            row
        });
        let mut list = ui::col().pad(6.0 * s, 6.0 * s).gap(2.0 * s).children(rows);
        if entries.is_empty() {
            list = list.child(ui::row().h(34.0 * s).pad(12.0 * s, 0.0).child(ui::text(
                match p.mode {
                    Mode::Agent => "The agent gets a branch and a worktree of that name",
                    Mode::Rename => "Shells and tabs stay as they are",
                    Mode::Commands if tabs => "No open tabs match",
                    Mode::Commands => "No commands match. Try a shorter search.",
                    Mode::Sessions | Mode::End(_) | Mode::Merge(_) | Mode::Remove(_) | Mode::Stuck(_) | Mode::Older | Mode::Update => "Nothing matches",
                    Mode::MoveTab => "Type a name to move the tab to a new session",
                    Mode::RenameTab => "Nothing matches",
                    Mode::Machine => "Beacon has to be installed there too, in the same version",
                },
                13.0 * s,
                t.text_dim,
            )));
        }

        let mut panel = ui::col().id(ID_PALETTE).w(width).bg(t.panel).radius(10.0 * s).border(1.0, t.panel_border).child(field).child(El::default().h(1.0).bg(t.panel_border)).child(list);
        if more_h > 0.0 {
            let inner = width - 36.0 * s;
            let mut more = ui::col().w(width).pad(18.0 * s, 10.0 * s).gap(0.0);
            for shell in &shells {
                more = more.child(ui::row().w(inner).h(18.0 * s).gap(8.0 * s).child(El::default().w(4.0 * s).h(4.0 * s).radius(2.0 * s).bg(t.text_dim)).child(ui::text(*shell, 11.5 * s, t.text_dim).truncate()));
            }
            if !screen.is_empty() {
                let mut lines = ui::col().w(inner).pad(10.0 * s, 7.0 * s).radius(6.0 * s).bg(t.sunken);
                for line in &screen {
                    lines = lines.child(ui::row().w(inner - 20.0 * s).h(15.0 * s).child(ui::text(*line, 10.5 * s, t.text_dim).font(Font::Mono).truncate()));
                }
                more = more.child(El::default().h(if shells.is_empty() { 0.0 } else { 6.0 * s })).child(lines);
            }
            panel = panel.child(El::default().h(1.0).bg(t.panel_border)).child(more);
        }
        if commands && self.size.1 as f32 >= 200.0 * s {
            let hint = |key: &str, text: &str| ui::row().gap(6.0 * s).child(keycap(key)).child(ui::text(text, 11.5 * s, t.text_dim));
            let mut footer = ui::row().h(39.0 * s).pad(16.0 * s, 0.0).gap(16.0 * s);
            if width >= 400.0 * s && !tabs {
                footer = footer.child(hint("@", "Search tabs"));
            }
            footer = footer.child(ui::spacer()).child(hint("Enter", if tabs { "Switch" } else { "Run" }));
            if width >= 245.0 * s {
                footer = footer.child(hint("Esc", "Close"));
            }
            panel = panel.child(El::default().h(1.0).bg(t.panel_border)).child(footer);
        }
        if p.mode == Mode::Sessions {
            // What the keys do to the session marked.
            let key = |keys: &str, does: &str| ui::row().gap(6.0 * s).child(ui::text(keys, 11.0 * s, t.text)).child(ui::text(does, 11.0 * s, t.text_dim));
            panel = panel.child(El::default().h(1.0).bg(t.panel_border)).child(ui::row().h(32.0 * s).pad(18.0 * s, 0.0).gap(18.0 * s).child(key("Enter", "go to it")).child(key("F2", "rename")).child(key("Del", "end")));
        }
        ui::col().id(ID_SCRIM).align_center().bg(t.scrim).child(El::default().h((self.size.1 as f32 * 0.10).min(72.0 * s))).child(panel)
    }

    /// Draw the whole window into `target`.
    pub fn render(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, renderer: &mut Renderer, target: &wgpu::TextureView, size: (u32, u32), time: f32) {
        self.size = size;
        let window = (size.0 as f32, size.1 as f32);
        // Sub-pixel text only where nothing will blend or distort it afterwards.
        self.painter.glyphs.set_subpixel(renderer.subpixel_capable() && self.opacity >= 1.0 && !self.shader_on);

        // 1. Chrome and, above it, the palette: layout, paint, hit maps.
        let tree = self.chrome_tree();
        self.chrome.clear();
        if self.tab_menu.is_some_and(|(number, _)| self.tab_numbered(number).is_none() || self.modal()) {
            self.tab_menu = None; // its tab is gone, or a panel came up over it
        }
        let chrome_pointer = if self.modal() || self.tab_menu.is_some() { None } else { self.pointer };
        self.frame = ui::render(&tree, window, chrome_pointer, &mut self.painter.glyphs, &mut self.chrome);
        let area = self.frame.slot(ID_PANE).unwrap_or_default();
        self.overlay.clear();
        self.ime_at = None;

        // 2. Panes of the active tab: lay them out, fit each grid to its
        //    rectangle and paint its cells.
        let s = self.scale;
        let pad = (self.padding * s).round();
        let m = self.painter.glyphs.metrics;
        let chrome = [self.theme.chrome[0], self.theme.chrome[1], self.theme.chrome[2]];
        let (thumb_color, line_color, cursor_color) = (self.theme.text_dim, self.theme.panel_border, self.theme.text);
        // The scrollbar the pointer holds or is over is drawn wider and stronger.
        let bar_hot = self.bar_drag.map(|(id, _)| id).or_else(|| self.bar_under_pointer().map(|(id, ..)| id));
        let solid = |r: ui::Rect, color: ui::Color| Instance { pos: [r.x, r.y], size: [r.w, r.h], uv_pos: [0.0; 2], uv_size: [0.0; 2], color, kind: beacon_render::KIND_SOLID, clip: beacon_render::NO_CLIP };
        if let Some(tab) = self.tabs.get_mut(self.active) {
            if tab.zoomed {
                tab.tree.layout_only(tab.focus, area);
            } else {
                tab.tree.layout(area, s.round().max(1.0));
            }
            self.pane_rect = tab.tree.rect_of(tab.focus).unwrap_or_default();
            for divider in tab.tree.dividers() {
                self.chrome.push(solid(divider.rect, line_color));
            }
            let (focus, several) = (tab.focus, tab.tree.len() > 1);
            let (blink_on, mut blinking, mut moved) = ((self.blink_epoch.elapsed().as_millis() / BLINK.as_millis()).is_multiple_of(2), false, false);
            let cursor = self.theme.cursor;
            self.painter.cursor = Some(beacon_vt::Rgb { r: (cursor >> 16) as u8, g: (cursor >> 8) as u8, b: cursor as u8 });
            for (id, rect, pane) in tab.tree.leaves_mut() {
                (self.painter.focused, self.painter.cursor_on) = (id == focus && self.window_focused, blink_on);
                if rect.w < 1.0 || rect.h < 1.0 {
                    pane.drawn = false; // hidden behind a zoomed pane
                    continue;
                }
                let cols = ((rect.w - 2.0 * pad) / m.w).floor().max(2.0) as u16;
                let rows = ((rect.h - 2.0 * pad) / m.h).floor().max(1.0) as u16;
                pane.session.resize((cols, rows), (m.w as u32, m.h as u32));
                pane.drawn = false;
                self.painter.show_cursor = pane.session.vi.is_none();
                // The search catches up before the frame is taken, since
                // going to a match can scroll the pane.
                if let Some(find) = &mut pane.find {
                    find.done = find.search.advance(std::time::Duration::from_millis(4));
                    if let Some(vi) = pane.session.vi.as_ref().filter(|_| find.fresh) {
                        // The nearest one to the cursor, which is known
                        // for certain once all are found.
                        let found = find.search.beside(&pane.session.term, vi.place(&pane.session.term), vi.older());
                        find.fresh = !(find.done && found.is_some());
                        find.search.advance(std::time::Duration::from_millis(1));
                    } else if find.fresh && find.search.total() > 0 {
                        // The newest match, as soon as there is one.
                        find.fresh = !find.search.older();
                        find.search.advance(std::time::Duration::from_millis(1));
                    }
                }
                if rect.w >= 1.0
                    && rect.h >= 1.0
                    && pane.session.frame.update(&pane.session.term).is_ok()
                    && let Ok(bg) = self.painter.paint(&mut pane.session.frame, [pad, pad])
                {
                    std::mem::swap(&mut pane.instances, &mut self.painter.instances);
                    pane.clear = bg;
                    pane.drawn = true;
                    let cells = |span: &beacon_vt::Span, top: f32, h: f32| ui::Rect { x: pad + span.start as f32 * m.w, y: pad + span.row as f32 * m.h + top, w: (span.end - span.start + 1) as f32 * m.w, h };
                    // What the search found: every match tinted, the chosen one more.
                    if let Some(find) = pane.find.as_mut().filter(|f| !self.focus_mode || f.typing) {
                        let (all, chosen) = find.search.spans(&pane.session.term, cols, rows);
                        let (tint, strong) = (self.theme.waiting, self.theme.accent);
                        pane.instances.extend(all.iter().filter(|span| !chosen.contains(span)).map(|span| solid(cells(span, 0.0, m.h), [tint[0], tint[1], tint[2], 0.32])));
                        pane.instances.extend(chosen.iter().map(|span| solid(cells(span, 0.0, m.h), [strong[0], strong[1], strong[2], 0.55])));
                        if !find.done {
                            (self.wake)();
                        }
                    }
                    // The link a click would open is underlined.
                    if id == focus
                        && let Some(link) = &self.link
                    {
                        let line = s.round().max(1.0);
                        pane.instances.extend(link.spans.iter().map(|span| solid(cells(span, m.h - line - s.round(), line), self.theme.accent)));
                    }
                    let vi_cell = pane.session.vi.as_ref().map(|vi| vi.cell(&pane.session.term));
                    if let Some(Some((col, row))) = vi_cell {
                        let c = self.theme.accent;
                        let alpha = if id == focus && self.window_focused { 0.75 } else { 0.35 };
                        let at = beacon_vt::Span { row, start: col, end: col };
                        pane.instances.push(solid(cells(&at, 0.0, m.h), [c[0], c[1], c[2], alpha]));
                    }
                    if let Some((col, row)) = vi_cell.unwrap_or_else(|| pane.session.frame.cursor().ok().flatten()) {
                        if id == focus {
                            let (x, y) = (pad + col as f32 * m.w, pad + row as f32 * m.h);
                            self.ime_at = Some(ui::Rect { x: rect.x + x, y: rect.y + y, w: m.w, h: m.h });
                            // What an input method is composing shows at the
                            // cursor, underlined, until it is text.
                            if !self.preedit.is_empty() {
                                let px = (self.font_size + self.font_zoom).max(4.0) * s;
                                let (w, h) = self.painter.glyphs.measure(&self.preedit, Font::Mono, px, false);
                                let (x, line) = (x.min((rect.w - pad - w).max(pad)), s.round().max(1.0));
                                pane.instances.push(solid(ui::Rect { x, y, w, h: m.h }, [bg[0], bg[1], bg[2], 1.0]));
                                self.painter.glyphs.push_run(&self.preedit, Font::Mono, px, false, x, y + (m.h - h) / 2.0, self.theme.text, &mut pane.instances);
                                pane.instances.push(solid(ui::Rect { x, y: y + m.h - line, w, h: line }, self.theme.accent));
                            }
                        }
                        let at = [pad + col as f32 * m.w, rect.h - (pad + row as f32 * m.h), m.w, m.h];
                        if at != pane.cursor.current {
                            pane.cursor = CursorInputs { previous: pane.cursor.current, current: at, color: cursor_color, changed_at: time };
                            moved |= id == focus;
                        }
                        blinking |= id == focus && vi_cell.is_none() && pane.session.frame.cursor_look().is_ok_and(|(_, blinks)| blinks);
                    }
                }
                // Scrollbar thumb, shown while there is scrollback to move through.
                if !self.focus_mode && let Some(sb) = pane.session.term.scrollbar()
                    && sb.total > sb.len
                {
                    let (_, _, y, thumb) = bar_places(rect, &sb, s);
                    let hot = bar_hot == Some(id);
                    let alpha = if hot { 0.85 } else if sb.at_bottom() { 0.25 } else { 0.6 };
                    let wide = if hot { 8.0 } else { 5.0 } * s;
                    self.overlay.push(Instance {
                        pos: [rect.x + rect.w - 4.0 * s - wide, y.round()],
                        size: [wide, thumb.round()],
                        uv_pos: [wide / 2.0, 0.0],
                        uv_size: [0.0; 2],
                        color: [thumb_color[0], thumb_color[1], thumb_color[2], alpha],
                        kind: beacon_render::KIND_ROUNDED,
                        clip: beacon_render::NO_CLIP,
                    });
                }
                if !self.focus_mode && several && id == focus && !tab.zoomed && pad >= 2.0 {
                    self.overlay.push(solid(ui::Rect { h: (2.0 * s).round().min(pad), ..rect }, self.theme.accent));
                }
                // Panes without keyboard focus are dimmed.
                if several && id != focus {
                    self.overlay.push(solid(rect, [chrome[0], chrome[1], chrome[2], self.config.window.dim_inactive]));
                }
            }
            // A cursor that just moved shows steadily for a moment, so
            // it is never lost while typing.
            if moved {
                self.blink_epoch = std::time::Instant::now();
            }
            (self.blinking, self.blink_shown) = (blinking, blink_on || moved);
        }
        self.draw_grid_size();
        if let Some(rect) = self.drop_marker() {
            self.overlay.push(solid(rect, self.theme.accent));
        }
        self.find_frame = Frame::default();
        if (!self.focus_mode || self.finding()) && let Some(tree) = self.find_tree() {
            self.find_frame = ui::render(&tree, window, self.pointer, &mut self.painter.glyphs, &mut self.overlay);
        }
        if let Some(tree) = self.vi_tree() {
            ui::render(&tree, window, None, &mut self.painter.glyphs, &mut self.overlay);
        }
        if !self.focus_mode && let Some(tree) = self.link_tree() {
            ui::render(&tree, window, None, &mut self.painter.glyphs, &mut self.overlay);
        }
        self.overlay_frame = Frame::default();
        if let Some(p) = &self.palette {
            let tree = self.palette_tree(p);
            self.overlay_frame = ui::render(&tree, window, self.pointer, &mut self.painter.glyphs, &mut self.overlay);
        } else if let Some(r) = &self.review {
            let tree = self.review_tree(r);
            self.overlay_frame = ui::render(&tree, window, self.pointer, &mut self.painter.glyphs, &mut self.overlay);
        }
        // The dialog over this window, for a snapshot; otherwise it is
        // drawn in a window of its own, by `render_settings`.
        if !self.settings_apart {
            self.settings_frame = Frame::default();
            if let Some(st) = self.settings.as_mut() {
                let tree = st.tree(&settings_cx!(self));
                self.settings_frame = ui::render(&tree, window, self.pointer, &mut self.painter.glyphs, &mut self.overlay);
            }
        }
        self.menu_frame = Frame::default();
        if let Some(tree) = self.menu_tree() {
            self.menu_frame = ui::render(&tree, window, self.pointer, &mut self.painter.glyphs, &mut self.overlay);
        }
        self.notice_frame = Frame::default();
        if !self.focus_mode && !self.notices.is_empty() {
            let tree = self.notices_tree();
            self.notice_frame = ui::render(&tree, window, self.pointer, &mut self.painter.glyphs, &mut self.overlay);
        }

        // 3. GPU: glyphs, one texture per pane, then the window.
        self.upload_atlas(queue, renderer);
        let mut draws = Vec::new();
        // A tab that went out of view lets go of what its panes were
        // drawn into: a window's worth of memory for each of them.
        let showing = self.tabs.get(self.active).map_or(0, |tab| tab.number);
        if showing != self.shown {
            if let Some(tab) = self.tabs.iter_mut().find(|tab| tab.number == self.shown) {
                for (_, _, pane) in tab.tree.leaves_mut() {
                    (pane.surface, pane.drawn, pane.instances) = (None, false, Vec::new());
                }
            }
            self.shown = showing;
        }
        if let Some(tab) = self.tabs.get_mut(self.active) {
            for (_, rect, pane) in tab.tree.leaves_mut() {
                if !pane.drawn {
                    pane.surface = None; // hidden behind a zoomed pane
                    continue;
                }
                let size = (rect.w.max(1.0) as u32, rect.h.max(1.0) as u32);
                let surface = pane.surface.get_or_insert_with(|| renderer.create_pane(device, size));
                renderer.render_pane(device, queue, surface, size, &pane.instances, pane.clear, self.opacity);
            }
            for (_, rect, pane) in tab.tree.leaves() {
                if pane.drawn
                    && let Some(surface) = &pane.surface
                {
                    draws.push(PaneDraw { surface, rect: [rect.x, rect.y, rect.w, rect.h], shader: self.shader_on, cursor: pane.cursor });
                }
            }
        }
        // An effect that moves by itself goes on in the next frame; one
        // that stands still is drawn again only when something changes.
        let motion = renderer.motion();
        self.again |= draws.iter().any(|draw| draw.shader && motion.goes_on(time, draw.cursor.changed_at));
        renderer.compose(device, queue, target, size, &self.chrome, &draws, &self.overlay, time);
    }
}

#[cfg(test)]
mod tests {
    use super::matches;

    #[test]
    fn command_palette_finds_shortcuts_and_keeps_navigation_modal() {
        use super::{Action, EditKey, Mode, Palette, Shell};
        let config = crate::config::Config::default();
        let mut shell = Shell::new(&config, 1.0, std::sync::Arc::new(|| {}));
        let keys = crate::keys::Keymap::new(&config.keys).0;
        shell.bindings = keys.bindings();
        shell.hints = keys.hints();
        shell.palette = Some(Palette::default());
        assert_eq!(shell.entries("tab new")[0].action, Action::NewTab);
        assert_eq!(shell.entries("Ctrl+Shift+C")[0].action, Action::Copy);
        assert_eq!(shell.entries("Ctrl+Shift+C")[0].hint, "Ctrl+Shift+C");
        shell.wheel(-0.5, 0);
        shell.wheel(-0.5, 0);
        assert_eq!(shell.palette_key(EditKey::Enter), Some(Action::CloseCurrentTab));
        shell.paste("ctrl+shift+t");
        assert_eq!(shell.palette_key(EditKey::Enter), Some(Action::NewTab));
        shell.palette = Some(Palette { mode: Mode::Older, ..Default::default() });
        shell.wheel(-3.0, 0);
        shell.palette_page(true);
        assert_eq!(shell.palette.as_ref().unwrap().selected, 0);
    }

    #[test]
    fn tab_overflow_opens_a_filterable_list() {
        use super::{Action, EditKey, Shell, ID_TAB_LIST, ui};
        let config = crate::config::Config { shell: crate::testing::SHELL.into(), ..Default::default() };
        let mut shell = Shell::new(&config, 1.0, std::sync::Arc::new(|| {}));
        for name in ["Docs", "Build", "Logs"] {
            shell.new_tab(None);
            shell.tabs.last_mut().unwrap().name = name.into();
        }
        shell.size = (480, 400);
        let tree = shell.chrome_tree();
        shell.frame = ui::render(&tree, (480.0, 400.0), None, &mut shell.painter.glyphs, &mut Vec::new());
        let more = shell.frame.rect(ID_TAB_LIST).unwrap();
        assert_eq!(shell.action_at(more.x + 5.0, more.y + 5.0), Some(Action::TabList));
        shell.tab_list();
        assert_eq!(shell.entries("@").len(), 3);
        assert_eq!(shell.entries("@2")[0].action, Action::SelectTab(1));
        shell.text("LOG");
        assert_eq!(shell.palette_key(EditKey::Enter), Some(Action::SelectTab(2)));
        shell.text("xxx");
        assert_eq!(shell.palette_key(EditKey::Enter), None);
    }

    #[test]
    fn palette_filter_matches_all_words_in_any_order() {
        assert!(matches("", "New tab"));
        assert!(matches("tab new", "New tab"));
        assert!(matches("SHAD", "Turn shader effect on"));
        assert!(!matches("tab quit", "New tab"));
    }

    /// A shell started as a tab reports where it is, and where it goes.
    fn follows(shell_cmd: &str, cd: &str) {
        use std::time::{Duration, Instant};
        let config = crate::config::Config { shell: shell_cmd.into(), ..Default::default() };
        let mut shell = super::Shell::new(&config, 1.0, std::sync::Arc::new(|| {}));
        shell.new_tab(None);
        let same = |a: &std::path::Path, b: &std::path::Path| a.canonicalize().ok() == b.canonicalize().ok();
        let wait = |shell: &mut super::Shell, want: &std::path::Path| {
            let deadline = Instant::now() + Duration::from_secs(30);
            loop {
                shell.pump();
                if shell.pane_dir().is_some_and(|dir| same(&dir, want)) {
                    return;
                }
                let screen = shell.active_session().and_then(|s| s.term.plain_text().ok()).unwrap_or_default();
                assert!(Instant::now() < deadline, "{shell_cmd} never said it was in {}; it says {:?}; screen:\n{screen}", want.display(), shell.pane_dir());
                std::thread::sleep(Duration::from_millis(50));
            }
        };
        wait(&mut shell, &std::env::current_dir().unwrap());
        let temp = std::env::temp_dir();
        shell.active_session().unwrap().text(&format!("{cd} \"{}\"\r", temp.display()));
        wait(&mut shell, &temp);
    }

    #[test]
    #[cfg(windows)]
    fn cmd_reports_its_directory() {
        follows("cmd.exe", "cd /d");
    }

    #[test]
    #[cfg(windows)]
    fn powershell_reports_its_directory() {
        follows("powershell.exe -NoLogo -NoProfile", "cd");
    }

    /// Whether the program `name` is in a directory of `PATH`.
    #[cfg(unix)]
    fn installed(name: &str) -> bool {
        std::env::var_os("PATH").is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join(name).is_file()))
    }

    #[test]
    #[cfg(unix)]
    fn bash_reports_its_directory() {
        follows("bash", "cd");
    }

    /// A split and a new tab start where the pane in front of them is.
    #[test]
    #[cfg(unix)]
    fn new_panes_start_in_the_directory_of_the_focused_one() {
        use std::time::{Duration, Instant};
        let config = crate::config::Config { shell: "bash".into(), ..Default::default() };
        let mut shell = super::Shell::new(&config, 1.0, std::sync::Arc::new(|| {}));
        shell.new_tab(None);
        let temp = std::env::temp_dir().canonicalize().unwrap();
        // Where the shell itself says it is, not where it was started.
        let wait = |shell: &mut super::Shell| {
            let deadline = Instant::now() + Duration::from_secs(30);
            let said = |shell: &mut super::Shell| shell.active_session().and_then(|s| s.term.pwd()).and_then(|pwd| beacon_vt::directory_of(&pwd));
            while said(shell).and_then(|dir| std::path::Path::new(&dir).canonicalize().ok()).as_ref() != Some(&temp) {
                assert!(Instant::now() < deadline, "the shell says it is in {:?}, not in {}", said(shell), temp.display());
                shell.pump();
                std::thread::sleep(Duration::from_millis(50));
            }
        };
        shell.active_session().unwrap().text(&format!("cd \"{}\"\r", temp.display()));
        wait(&mut shell);
        shell.split(crate::panes::Dir::Right);
        wait(&mut shell);
        shell.new_tab(None);
        assert_eq!(shell.tabs.len(), 2);
        wait(&mut shell);
    }

    /// A shell that marks its prompts lets the view go back to the one a
    /// long command was typed at, and on to the live screen again.
    /// `long` prints more lines than the pane has rows, and then `end-42`
    /// without having it in what is typed.
    fn goes_to_prompts(program: &str, long: &str) {
        use std::time::{Duration, Instant};
        let config = crate::config::Config { shell: program.into(), ..Default::default() };
        let mut shell = super::Shell::new(&config, 1.0, std::sync::Arc::new(|| {}));
        shell.new_tab(None);
        let deadline = Instant::now() + Duration::from_secs(40);
        let wait = |shell: &mut super::Shell, what: &str, done: &dyn Fn(&mut super::Shell) -> bool| {
            while !done(shell) {
                let screen = shell.active_session().and_then(|s| s.term.plain_text().ok()).unwrap_or_default();
                assert!(Instant::now() < deadline, "{program} never {what}; screen:\n{screen}");
                std::thread::sleep(Duration::from_millis(50));
                shell.pump();
            }
        };
        let live = |shell: &mut super::Shell| shell.active_session().unwrap().term.scrollbar().is_some_and(|bar| bar.at_bottom());
        // Said by the shell itself, in a way that names a directory there is.
        wait(&mut shell, "said where it is", &|shell| shell.active_session().unwrap().term.pwd().and_then(|pwd| beacon_vt::directory_of(&pwd)).is_some_and(|dir| std::path::Path::new(&dir).is_dir()));
        shell.active_session().unwrap().text(&format!("{long}\r"));
        wait(&mut shell, "ran the command", &|shell| shell.active_session().unwrap().term.plain_text().is_ok_and(|text| text.contains("end-42")));
        wait(&mut shell, "marked the prompt", &|shell| {
            shell.scroll_prompts(-1);
            !live(shell)
        });
        // The prompt after the command may be yet to come.
        wait(&mut shell, "marked the prompt after the command", &|shell| {
            shell.scroll_prompts(1);
            live(shell)
        });
        // A shell at its prompt leaves the mouse to selecting.
        assert!(!shell.active_session().unwrap().term.mouse_tracking(), "{program} at its prompt holds the mouse");
    }

    #[test]
    #[cfg(unix)]
    fn the_view_goes_to_the_prompts_bash_marks() {
        // Bash marks where a command's output starts from 4.4 on, and
        // its prompts are marked from then on: macOS comes with 3.2.
        let version = std::process::Command::new("bash").args(["-c", "echo $((BASH_VERSINFO[0] * 100 + BASH_VERSINFO[1]))"]).output().ok();
        let version: u32 = version.and_then(|out| String::from_utf8(out.stdout).ok()).and_then(|text| text.trim().parse().ok()).unwrap_or(0);
        if version < 404 {
            eprintln!("bash is {version}: older than 4.4, or not here; its prompts are not marked");
            return;
        }
        goes_to_prompts("bash", "seq 200; echo end-$((40 + 2))");
    }

    /// The scrollbar is dragged, and a press on its track goes there.
    #[test]
    fn the_scrollbar_is_dragged_through_the_scrollback() {
        use beacon_vt::{MouseAction, MouseButton};
        let mut shell = super::Shell::new(&crate::config::Config::default(), 1.0, std::sync::Arc::new(|| {}));
        shell.new_tab(None);
        let rect = super::ui::Rect { x: 0.0, y: 40.0, w: 800.0, h: 408.0 };
        let (id, tab) = (shell.tabs[0].focus, &mut shell.tabs[0]);
        tab.tree.layout(rect, 1.0);
        shell.pane_rect = rect;
        let lines: String = (0..300).map(|n| format!("line {n}\r\n")).collect();
        shell.tabs[0].tree.get_mut(id).unwrap().session.term.write(lines.as_bytes());
        let bar = |shell: &super::Shell| shell.tabs[0].tree.get(id).unwrap().session.term.scrollbar().unwrap();
        let start = bar(&shell);
        assert!(start.at_bottom() && start.total > start.len);
        let left = Some(MouseButton::Left);
        // Taken by its thumb and pulled to the top, then let go.
        let (_, _, y, thumb) = super::bar_places(rect, &start, 1.0);
        shell.pointer = Some((795.0, y + thumb / 2.0));
        assert!(!shell.mouse(MouseAction::Press, left, 0));
        assert_eq!(bar(&shell).offset, start.offset, "taking the thumb moves nothing");
        shell.pointer = Some((795.0, 0.0));
        shell.mouse(MouseAction::Motion, None, 0);
        assert_eq!(bar(&shell).offset, 0);
        shell.pointer = Some((300.0, 900.0));
        shell.mouse(MouseAction::Motion, None, 0);
        assert!(bar(&shell).at_bottom(), "the drag goes on with the pointer off the bar");
        shell.mouse(MouseAction::Release, left, 0);
        assert!(shell.bar_drag.is_none() && !shell.selecting);
        // A press on the track above the thumb goes there.
        shell.pointer = Some((795.0, rect.y + rect.h / 2.0));
        shell.mouse(MouseAction::Press, left, 0);
        shell.mouse(MouseAction::Release, left, 0);
        let half = bar(&shell);
        assert!(half.offset > 0 && half.offset < start.offset, "{half:?}");
        // Beside the bar, a press selects as before.
        shell.pointer = Some((400.0, 200.0));
        shell.mouse(MouseAction::Press, left, 0);
        assert!(shell.selecting && shell.bar_drag.is_none());
    }

    /// A selection drag whose release is not seen as it should be, as on
    /// macOS, does not keep the mouse from the other panes.
    #[test]
    fn a_lost_release_does_not_hold_the_selection() {
        use beacon_vt::{MouseAction, MouseButton};
        let mut shell = super::Shell::new(&crate::config::Config::default(), 1.0, std::sync::Arc::new(|| {}));
        shell.new_tab(None);
        shell.split(super::Dir::Right);
        let rect = super::ui::Rect { x: 0.0, y: 40.0, w: 800.0, h: 408.0 };
        shell.tabs[0].tree.layout(rect, 1.0);
        shell.pane_rect = rect;
        let left = Some(MouseButton::Left);
        let focus = |shell: &super::Shell| shell.tabs[0].focus;
        let right_pane = focus(&shell);
        // Released where the pointer is not known, such as outside the window.
        shell.pointer = Some((100.0, 200.0));
        shell.mouse(MouseAction::Press, left, 0);
        let left_pane = focus(&shell);
        assert!(shell.selecting && left_pane != right_pane);
        shell.pointer = None;
        shell.mouse(MouseAction::Release, left, 0);
        assert!(!shell.selecting, "the release ends the drag");
        // Not released at all: a press in the other pane focuses it and
        // starts a selection there.
        shell.pointer = Some((100.0, 200.0));
        shell.mouse(MouseAction::Press, left, 0);
        shell.pointer = Some((600.0, 200.0));
        shell.mouse(MouseAction::Press, left, 0);
        assert_eq!(focus(&shell), right_pane);
        assert!(shell.selecting);
        shell.mouse(MouseAction::Release, left, 0);
        assert!(!shell.selecting);
    }

    /// Bash on Windows, as Git brings it, where it is installed: as it
    /// is, and asked to be a login shell.
    #[test]
    #[cfg(windows)]
    fn the_view_goes_to_the_prompts_bash_on_windows_marks() {
        let bash = std::path::Path::new(r"C:\Program Files\Git\bin\bash.exe");
        if !bash.is_file() {
            return;
        }
        for flags in ["", " --login -i"] {
            goes_to_prompts(&format!("\"{}\"{flags}", bash.display()), "seq 200; echo end-$((40 + 2))");
        }
    }

    #[test]
    #[cfg(windows)]
    fn the_view_goes_to_the_prompts_cmd_marks() {
        goes_to_prompts("cmd.exe", "(for /l %i in (1,1,200) do @echo %i) & set /a n=40+2 >nul & call echo end-%n%");
    }

    #[test]
    #[cfg(windows)]
    fn the_view_goes_to_the_prompts_powershell_marks() {
        goes_to_prompts("powershell.exe -NoLogo -NoProfile", "1..200; 'end-' + (40 + 2)");
    }

    /// Zsh and fish are tried where they are installed.
    #[test]
    #[cfg(unix)]
    fn zsh_and_fish_report_their_directory() {
        for shell in ["zsh", "fish"] {
            if installed(shell) {
                follows(shell, "cd");
            } else {
                eprintln!("{shell} is not installed, and was not tried");
            }
        }
    }

    #[test]
    fn the_agents_view_goes_through_agents_files_and_lines() {
        use crate::review::{Kind, Line, Report};
        use super::{Action, EditKey};
        let config = crate::config::Config { shell: crate::testing::SHELL.into(), ..Default::default() };
        let mut shell = super::Shell::new(&config, 1.0, std::sync::Arc::new(|| {}));
        shell.size = (1200, 600);
        shell.new_tab(None);
        shell.new_tab(None);
        shell.label_tab(0, "one", beacon_vt::Status::Idle);
        shell.label_tab(1, "two", beacon_vt::Status::Busy);
        shell.tabs[0].session_mut().unwrap().cwd = "/work/one".into();
        shell.tabs[1].session_mut().unwrap().cwd = "/work/two".into();

        // It opens on the agent in view, and has the keyboard and mouse.
        shell.toggle_review();
        assert!(shell.reviewing() && shell.modal());
        assert_eq!(shell.review.as_ref().unwrap().selected, 1);
        // A long difference of three files, as if git had been read.
        let mut lines = Vec::new();
        for file in 0..3 {
            lines.push(Line { kind: Kind::File, text: format!("file{file}.rs") });
            lines.extend((0..99).map(|n| Line { kind: Kind::Added, text: format!("+{n}") }));
        }
        let room = shell.review_room();
        assert!(room > 5 && room < 100);
        shell.review.as_mut().unwrap().reports.insert("/work/two".into(), Report { lines, ..Report::default() });

        let at = |shell: &super::Shell| shell.review.as_ref().unwrap().scroll;
        shell.wheel(-3.0, 0);
        assert_eq!(at(&shell), 3, "the wheel is the view's");
        shell.review_key(EditKey::Right);
        assert_eq!(at(&shell), 100, "to the next file");
        shell.review_key(EditKey::Left);
        assert_eq!(at(&shell), 0);
        shell.review_page(1);
        assert_eq!(at(&shell), room - 2);
        shell.review_key(EditKey::End);
        assert_eq!(at(&shell), 300 - room, "never past the end");
        shell.review_key(EditKey::Home);
        assert_eq!(at(&shell), 0);

        // The arrows go round the agents, each from its top.
        shell.review_scroll(5);
        assert_eq!(shell.review_key(EditKey::Down), None);
        assert_eq!((shell.review.as_ref().unwrap().selected, at(&shell)), (0, 0));
        // Enter goes to the agent's pane and puts the view away.
        assert_eq!(shell.review_key(EditKey::Enter), Some(Action::SelectAgent(0)));
        shell.select_agent(0);
        assert!(!shell.reviewing());
        assert_eq!(shell.active, 0);
        // Escape asks for the view to be put away.
        shell.toggle_review();
        assert_eq!(shell.review_key(EditKey::Escape), Some(Action::Review));
    }

    #[test]
    fn the_agents_view_reads_again_when_an_agent_stops_working() {
        let config = crate::config::Config { shell: crate::testing::SHELL.into(), ..Default::default() };
        let mut shell = super::Shell::new(&config, 1.0, std::sync::Arc::new(|| {}));
        shell.size = (1200, 600);
        shell.new_tab(None);
        shell.label_tab(0, "one", beacon_vt::Status::Busy);
        shell.tabs[0].session_mut().unwrap().cwd = std::env::temp_dir().join("beacon-no-such-repo").display().to_string();
        shell.show_review();
        let reading = |shell: &super::Shell| !shell.review.as_ref().unwrap().pending.is_empty();
        assert!(!reading(&shell));
        // Still working, or starting to: nothing is read.
        shell.review_pump();
        shell.label_tab(0, "one", beacon_vt::Status::Idle);
        shell.review.as_mut().unwrap().statuses = vec![beacon_vt::Status::Idle];
        shell.label_tab(0, "one", beacon_vt::Status::Busy);
        shell.review_pump();
        assert!(!reading(&shell), "an agent starting to work has changed nothing yet");
        // Done, or asking: its changes are read again.
        for stopped in [beacon_vt::Status::Idle, beacon_vt::Status::Busy, beacon_vt::Status::Waiting] {
            shell.label_tab(0, "one", stopped);
            shell.review_pump();
            assert_eq!(reading(&shell), stopped != beacon_vt::Status::Busy, "{stopped:?}");
            shell.show_review();
        }
    }

    #[test]
    fn a_merge_that_does_not_go_through_offers_ways_on() {
        use super::Action;
        use crate::agent::Stuck;
        let config = crate::config::Config { shell: crate::testing::SHELL.into(), ..Default::default() };
        let mut shell = super::Shell::new(&config, 1.0, std::sync::Arc::new(|| {}));
        shell.size = (1200, 600);
        shell.new_tab(None);
        shell.label_tab(0, "fix", beacon_vt::Status::Idle);
        let dir = "/work/app.worktrees/fix".to_string();
        shell.tabs[0].session_mut().unwrap().cwd = dir.clone();
        let labels = |shell: &super::Shell| shell.entries("").iter().map(|e| (e.label.clone(), e.action)).collect::<Vec<_>>();
        let conflict = Stuck::Conflict { branch: "agent/fix".into(), into: "master".into(), files: vec!["a.rs".into(), "b.rs".into()] };

        // With the view shut it is only said.
        shell.stuck(dir.clone(), conflict.clone(), false);
        assert!(shell.palette.is_none() && shell.notices.len() == 1);

        // In the view it is asked about, and leaving it alone comes first.
        shell.toggle_review();
        shell.stuck(dir.clone(), conflict.clone(), false);
        assert_eq!(
            labels(&shell),
            [
                ("Leave it: nothing was changed".to_string(), Action::TogglePalette),
                ("Ask fix to merge master into agent/fix and settle them there".to_string(), Action::SettleByAgent(0)),
                ("Settle them yourself: start the merge, in a new tab on master".to_string(), Action::SettleByHand(0)),
            ]
        );
        // The agent is asked in its own pane, in words of one line, entered.
        shell.settle_by_agent(0);
        assert!(shell.palette.is_none() && shell.stuck.is_none());
        assert!(shell.notices.last().unwrap().lines.join(" ").contains("Asked fix to merge master into agent/fix"));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !shell.tabs[0].session().unwrap().term.plain_text().is_ok_and(|text| text.replace(['\r', '\n'], "").contains("settle the conflicts (a.rs, b.rs)")) {
            assert!(std::time::Instant::now() < deadline, "the request never reached the agent's pane");
            std::thread::sleep(std::time::Duration::from_millis(50));
            shell.pump();
        }
        // Asked once: the answer is not taken twice.
        shell.settle_by_agent(0);
        shell.settle_by_hand(0);
        assert_eq!(shell.notices.len(), 2);

        // One under way is finished or undone.
        let underway = Stuck::Underway { branch: "agent/fix".into(), into: "master".into(), repo: "/work/app".into(), files: vec!["a.rs".into()] };
        shell.stuck(dir.clone(), underway, false);
        assert_eq!(labels(&shell), [("Leave it under way".to_string(), Action::TogglePalette), ("Finish it, once a.rs is settled and added".to_string(), Action::FinishMerge(0)), ("Undo it: put master back as it was".to_string(), Action::AbortMerge(0))]);
        // Anything else is only said.
        shell.palette = None;
        shell.stuck(dir, Stuck::Other("no".into()), false);
        assert!(shell.palette.is_none() && shell.notices.last().unwrap().lines == ["no"]);
    }

    #[test]
    fn merging_and_removing_an_agent_are_asked_about_first() {
        use crate::review::{Counts, Report};
        use super::{Action, EditKey};
        let config = crate::config::Config { shell: crate::testing::SHELL.into(), ..Default::default() };
        let mut shell = super::Shell::new(&config, 1.0, std::sync::Arc::new(|| {}));
        shell.size = (1200, 600);
        shell.new_tab(None);
        shell.label_tab(0, "fix", beacon_vt::Status::Idle);
        shell.tabs[0].session_mut().unwrap().cwd = "/work/app.worktrees/fix".into();
        shell.toggle_review();
        let know = |shell: &mut super::Shell, report: Report| shell.review.as_mut().unwrap().reports.insert("/work/app.worktrees/fix".into(), report);
        let labels = |shell: &super::Shell| shell.entries("").iter().map(|e| (e.label.clone(), e.action)).collect::<Vec<_>>();
        assert_eq!(shell.review_letter("M"), Some(Action::MergeAgent(0)));
        assert_eq!(shell.review_key(EditKey::Delete), Some(Action::RemoveAgent(0)));

        // Before git has been read, and where there is nothing to do, it says so and asks nothing.
        shell.prompt_agent_job(0, false);
        know(&mut shell, Report { branch: "master".into(), into: "master".into(), main: true, ..Report::default() });
        shell.prompt_agent_job(0, true);
        know(&mut shell, Report { branch: "agent/fix".into(), into: "master".into(), uncommitted: 2, ..Report::default() });
        shell.prompt_agent_job(0, false);
        assert!(shell.palette.is_none());
        assert_eq!(shell.notices.len(), 3);
        // Nothing was asked, so nothing can be answered.
        shell.merge_agent(0);
        shell.remove_agent(0, true);
        assert!(!shell.pump() || shell.notices.len() == 3);
        // That pump may have brought in what git really says of the
        // made-up directory, which is no repository: say it again.
        know(&mut shell, Report { branch: "agent/fix".into(), into: "master".into(), uncommitted: 2, ..Report::default() });

        // Removing what was never merged says what is lost.
        shell.prompt_agent_job(0, true);
        assert_eq!(labels(&shell), [("Keep agent fix".to_string(), Action::TogglePalette), ("Remove fix and lose 2 uncommitted changes".to_string(), Action::ConfirmRemoveAgent(0, true))]);
        know(&mut shell, Report { branch: "agent/fix".into(), into: "master".into(), counts: Counts { commits: 3, ..Counts::default() }, uncommitted: 1, ..Report::default() });
        assert_eq!(labels(&shell)[1].0, "Remove fix and lose 3 commits never merged, 1 uncommitted change");
        shell.prompt_agent_job(0, false);
        assert_eq!(labels(&shell), [("Leave agent/fix as it is".to_string(), Action::TogglePalette), ("Merge 3 commits of agent/fix into master; 1 uncommitted change left behind".to_string(), Action::ConfirmMergeAgent(0))]);
        know(&mut shell, Report { branch: "agent/fix".into(), into: "master".into(), ..Report::default() });
        shell.prompt_agent_job(0, true);
        assert_eq!(labels(&shell)[1], ("Remove fix: its pane, its worktree and its branch".to_string(), Action::ConfirmRemoveAgent(0, false)));

        // Its pane closes before its worktree goes; the window keeps a tab.
        shell.leave("/work/app.worktrees/fix");
        assert_eq!((shell.tabs.len(), shell.agents().len()), (1, 0));
    }

    #[test]
    fn the_search_bar_gives_the_keyboard_back_and_stays_open() {
        let config = crate::config::Config { shell: crate::testing::SHELL.into(), ..Default::default() };
        let mut shell = super::Shell::new(&config, 1.0, std::sync::Arc::new(|| {}));
        shell.new_tab(None);
        let bar = |shell: &super::Shell| shell.tabs[0].find().map(|find| find.input.text().to_string());
        shell.open_find();
        shell.text("ab");
        assert_eq!((shell.finding(), bar(&shell).as_deref()), (true, Some("ab")));
        // What a click in the terminal does: typing goes to the shell.
        shell.find_release();
        shell.text("c");
        shell.preedit("d");
        assert_eq!((shell.finding(), bar(&shell).as_deref()), (false, Some("ab")));
        assert_eq!(shell.tabs[0].find().unwrap().input.preedit, "");
        // The steps still work, and Find takes the keyboard again.
        shell.find_step(true);
        shell.open_find();
        shell.text("c");
        assert_eq!((shell.finding(), bar(&shell).as_deref()), (true, Some("abc")));
        shell.find_key(super::EditKey::Escape, false);
        assert_eq!(bar(&shell), None);
    }

    #[test]
    fn the_vi_mode_moves_searches_and_copies_and_nothing_reaches_the_shell() {
        use super::{EditKey, ViKey};
        let config = crate::config::Config { shell: crate::testing::SHELL.into(), ..Default::default() };
        let mut shell = super::Shell::new(&config, 1.0, std::sync::Arc::new(|| {}));
        shell.new_tab(None);
        // (Its shell's own output is not read here: nothing calls `pump`.)
        let text: String = (0..200).map(|i| format!("{i} {}\r\n", if i % 50 == 20 { "error here" } else { "fine" })).collect();
        shell.active_session().unwrap().term.write(text.as_bytes());
        shell.toggle_vi();
        assert!(shell.vi_active());
        // Search towards older text, as typed; then again and back.
        assert_eq!(shell.vi_key(ViKey::Char('?')), None);
        assert!(shell.finding());
        shell.text("error");
        shell.find_key(EditKey::Enter, false);
        assert!(!shell.finding() && shell.vi_active());
        let row = |shell: &mut super::Shell| {
            let s = shell.active_session().unwrap();
            s.vi.as_ref().unwrap().place(&s.term).1
        };
        assert_eq!(row(&mut shell), 170);
        shell.vi_key(ViKey::Char('n'));
        assert_eq!(row(&mut shell), 120);
        shell.vi_key(ViKey::Char('N'));
        assert_eq!(row(&mut shell), 170);
        // Words that are not there keep the bar, and Escape ends the search.
        shell.vi_key(ViKey::Char('/'));
        shell.text("nowhere");
        shell.find_key(EditKey::Enter, false);
        assert!(shell.finding());
        shell.find_key(EditKey::Escape, false);
        assert_eq!((shell.finding(), row(&mut shell)), (false, 170));
        // Selected and copied, which ends the mode at the live screen.
        for c in "ve".chars() {
            shell.text(&c.to_string());
        }
        assert_eq!(shell.vi_key(ViKey::Char('y')).as_deref(), Some("error"));
        assert!(!shell.vi_active() && shell.selection_text().is_none());
        assert!(shell.active_session().unwrap().term.scrollbar().unwrap().at_bottom());
        // A full-screen program ends it, and so does pasting.
        shell.toggle_vi();
        let s = shell.active_session().unwrap();
        super::feed(&mut s.term, &mut s.vi, b"\x1b[?1049h");
        assert!(!shell.vi_active());
        shell.toggle_vi();
        shell.paste("x");
        assert!(!shell.vi_active());
    }

    #[test]
    fn a_tab_takes_a_name_and_a_colour_and_gives_them_up() {
        let config = crate::config::Config { shell: crate::testing::SHELL.into(), ..Default::default() };
        let mut shell = super::Shell::new(&config, 1.0, std::sync::Arc::new(|| {}));
        shell.new_tab(None);
        shell.new_tab(None);
        let (first, second) = (shell.tabs[0].number, shell.tabs[1].number);
        let auto = shell.tabs[0].title();

        // Asked from the menu of a tab that is not the one in view.
        shell.prompt_tab_name(Some(first));
        shell.text("  build ");
        assert_eq!(shell.palette_key(super::EditKey::Enter), Some(super::Action::ApplyTabName));
        shell.apply_tab_name("  build ");
        shell.palette = None;
        assert_eq!((shell.tabs[0].title().as_str(), shell.tabs[1].name.as_str()), ("build", ""));

        // The prompt starts from the name there is; emptied, it offers
        // the automatic one.
        shell.prompt_tab_name(Some(first));
        assert_eq!(shell.palette.as_ref().unwrap().input.text(), "build");
        for _ in 0..5 {
            shell.palette_key(super::EditKey::Backspace);
        }
        assert_eq!(shell.palette_key(super::EditKey::Enter), Some(super::Action::AutoTabName(first)));
        shell.name_tab(first, "");
        shell.palette = None;
        assert_eq!(shell.tabs[0].title(), auto);

        // Without a number it is the tab in view that is asked about.
        shell.prompt_tab_name(None);
        shell.apply_tab_name("logs");
        assert_eq!(shell.tabs[1].title(), "logs");

        shell.color_tab(second, Some(0x2e90fa));
        assert_eq!((shell.tabs[0].color, shell.tabs[1].color), (None, Some(0x2e90fa)));
        shell.color_tab(second, Some(0xff12_3456));
        assert_eq!(shell.tabs[1].color, Some(0x123456), "a colour is three bytes");
        shell.color_tab(second, None);
        assert_eq!(shell.tabs[1].color, None);

        // A tab that is gone takes nothing, and nothing breaks.
        shell.name_tab(999, "nobody");
        shell.color_tab(999, Some(1));
    }

    #[test]
    fn a_check_asked_for_from_the_palette_goes_on_to_the_update() {
        let config = crate::config::Config { shell: crate::testing::SHELL.into(), ..Default::default() };
        let mut shell = super::Shell::new(&config, 1.0, std::sync::Arc::new(|| {}));
        let release = || crate::update::Release { version: crate::update::Version::parse("99.0.0").unwrap(), page: String::new(), assets: Vec::new() };
        // The palette was left open by the command: the question follows.
        shell.toggle_palette();
        shell.checked(Ok(Some(release())), true);
        assert!(shell.palette.as_ref().is_some_and(|p| p.mode == super::Mode::Update));
        // Nothing newer: the palette stays as it was.
        shell.palette = None;
        shell.toggle_palette();
        shell.update = None;
        shell.checked(Ok(None), true);
        assert!(shell.palette.as_ref().is_some_and(|p| p.mode == super::Mode::Commands));
        // A check of Beacon's own opens nothing, nor does one that
        // ends after the palette was put away.
        shell.checked(Ok(Some(release())), false);
        assert!(shell.palette.as_ref().is_some_and(|p| p.mode == super::Mode::Commands));
        shell.palette = None;
        shell.checked(Ok(Some(release())), true);
        assert!(shell.palette.is_none());
    }

    #[test]
    fn the_band_of_hues_goes_round_the_colours() {
        use super::{HUE_STEPS, hue_color, hue_of};
        assert_eq!((hue_color(0.0) >> 16, hue_color(120.0) >> 8 & 0xff, hue_color(240.0) & 0xff), (255, 255, 255));
        assert_eq!(hue_color(0.0), hue_color(360.0));
        // Each step of the band is found again from its colour, which
        // is how the menu marks the one a tab has.
        for n in 0..HUE_STEPS {
            let hue = n as f32 * 360.0 / HUE_STEPS as f32;
            let back = hue_of(hue_color(hue)).unwrap();
            assert!((back - hue).abs() < 1.0, "{hue} came back as {back}");
        }
        assert_eq!((hue_of(0x808080), hue_of(0xffffff)), (None, None));
    }

    #[test]
    fn a_layout_saved_before_tabs_had_names_is_still_read() {
        let old: super::SavedLayout = serde_json::from_str(r#"{"active":0,"tabs":[{"number":3,"focus":7,"shape":{"Leaf":7}}]}"#).unwrap();
        assert_eq!((old.tabs[0].number, old.tabs[0].name.as_str(), old.tabs[0].rgb), (3, "", None));
    }

    #[test]
    fn only_web_and_mail_links_are_opened() {
        use super::openable;
        assert!(openable("https://example.com/a?b=1&c=2"));
        assert!(openable("HTTP://example.com"));
        assert!(openable("mailto:someone@example.com"));
        assert!(!openable("file:///C:/Windows/System32/calc.exe"));
        assert!(!openable("C:\\Windows\\System32\\calc.exe"));
        assert!(!openable("ms-settings:display"));
        assert!(!openable("https://example.com/\" & calc"));
        assert!(!openable("https://example.com/ two"));
    }

    /// A window on the daemon at `pipe`, as the program opens one.
    fn window(pipe: &str, attach: &str) -> super::Shell {
        let config = crate::config::Config { shell: crate::testing::SHELL.into(), ..Default::default() };
        let mut shell = super::Shell::new(&config, 1.0, std::sync::Arc::new(|| {}));
        shell.attach = attach.into();
        shell.connect_sessions(pipe, beacon_mux::Launch { program: "no-such-program".into(), args: Vec::new() });
        if !shell.restore_sessions() {
            shell.new_tab(None);
        }
        shell
    }

    #[test]
    fn a_window_asked_for_a_pane_goes_to_it() {
        use std::time::{Duration, Instant};
        let pipe = crate::testing::pipe("shell-focus");
        let daemon = {
            let pipe = pipe.clone();
            std::thread::spawn(move || beacon_mux::daemon::run(&pipe))
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        while !beacon_mux::listening(&pipe) {
            assert!(Instant::now() < deadline, "no daemon");
            std::thread::sleep(Duration::from_millis(20));
        }
        // Two tabs, the first with two panes; the second tab is in view.
        let mut shell = window(&pipe, "work");
        let asked = shell.tabs[0].session().and_then(|s| s.remote_id()).unwrap();
        shell.split(crate::panes::Dir::Right);
        shell.new_tab(None);
        assert_eq!(shell.active, 1);
        assert_ne!(shell.tabs[0].session().and_then(|s| s.remote_id()), Some(asked), "the new half has the focus");
        shell.tabs[0].zoomed = true;

        let mut script = beacon_mux::Client::connect(&pipe, None, std::sync::Arc::new(|| {})).unwrap();
        assert_eq!(script.focus(asked).unwrap(), [std::process::id()]);
        let deadline = Instant::now() + Duration::from_secs(10);
        while !shell.take_raise() {
            assert!(Instant::now() < deadline, "the window did not come forward");
            shell.pump();
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!((shell.active, shell.tabs[0].session().and_then(|s| s.remote_id())), (0, Some(asked)));
        assert!(!shell.tabs[0].zoomed, "the other half no longer hides it");

        drop(shell);
        script.end_session("work");
        drop(script);
        daemon.join().unwrap().unwrap();
    }

    #[test]
    fn a_pane_taken_elsewhere_leaves_its_window_and_runs_on() {
        use std::time::{Duration, Instant};
        let pipe = crate::testing::pipe("shell-left");
        let daemon = {
            let pipe = pipe.clone();
            std::thread::spawn(move || beacon_mux::daemon::run(&pipe))
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        while !beacon_mux::listening(&pipe) {
            assert!(Instant::now() < deadline, "no daemon");
            std::thread::sleep(Duration::from_millis(20));
        }
        let mut shell = window(&pipe, "work");
        assert_eq!(shell.pane_for_window(), None, "it is alone in its window");
        let stays = shell.tabs[0].session().and_then(|s| s.remote_id()).unwrap();
        shell.split(crate::panes::Dir::Right);
        let goes = shell.pane_for_window().unwrap();
        assert_ne!(goes, stays);

        let mut script = beacon_mux::Client::connect(&pipe, None, std::sync::Arc::new(|| {})).unwrap();
        script.move_pane(goes, beacon_mux::ATTACH_NEW);
        let deadline = Instant::now() + Duration::from_secs(10);
        while shell.tabs[0].tree.len() != 1 {
            assert!(Instant::now() < deadline, "the window kept the pane");
            shell.pump();
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(shell.tabs[0].session().and_then(|s| s.remote_id()), Some(stays), "the other has the focus");
        let now: Vec<_> = script.list().unwrap().into_iter().map(|p| (p.id, p.session)).collect();
        assert_eq!(now, [(stays, "work".to_string()), (goes, "1".to_string())]);

        // A window without bars is there for its pane, and goes with it.
        let mut bare = window(&pipe, "1");
        bare.toggle_focus_mode();
        bare.move_tab("work");
        assert!(bare.tabs.is_empty());
        drop(bare);
        drop(shell);
        script.end_session("work");
        drop(script);
        daemon.join().unwrap().unwrap();
    }

    #[test]
    fn a_session_comes_back_with_new_shells_after_the_daemon_was_gone() {
        use std::time::{Duration, Instant};
        let dir = std::env::temp_dir().join(format!("beacon-back-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let start = |name: &str| {
            let (pipe, keep) = (crate::testing::pipe(&format!("back-{name}")), dir.join(name));
            let daemon = {
                let pipe = pipe.clone();
                std::thread::spawn(move || beacon_mux::daemon::run_keeping(&pipe, Some(&keep)))
            };
            let deadline = Instant::now() + Duration::from_secs(10);
            while !beacon_mux::listening(&pipe) {
                assert!(Instant::now() < deadline, "no daemon");
                std::thread::sleep(Duration::from_millis(20));
            }
            (pipe, daemon)
        };
        let end = |pipe: &str, daemon: std::thread::JoinHandle<std::io::Result<()>>| {
            let mut script = beacon_mux::Client::connect(pipe, None, std::sync::Arc::new(|| {})).unwrap();
            for session in script.sessions().unwrap() {
                script.end_session(&session.name);
            }
            drop(script);
            daemon.join().unwrap().unwrap();
        };
        let (there, gone) = (std::env::temp_dir().canonicalize().unwrap(), dir.join("gone"));
        std::fs::create_dir_all(&gone).unwrap();

        // Two tabs, the first split, with a name on it and one on a shell.
        let (pipe, daemon) = start("one");
        let mut shell = window(&pipe, "work");
        shell.tabs[0].name = "api".into();
        shell.split(crate::panes::Dir::Down);
        let (id, pane) = shell.spawn_pane_in(None, Some(&there), "fix-login").unwrap();
        shell.push_tab(id, pane);
        let (id, pane) = shell.spawn_pane_in(None, Some(&gone), "").unwrap();
        shell.push_tab(id, pane);
        shell.active = 1;
        shell.save_layout();
        // The computer goes down: what is left is what was written by then.
        let file = |name: &str| std::fs::read_dir(dir.join(name)).ok().and_then(|mut all| all.next()).map(|file| file.unwrap().path());
        let deadline = Instant::now() + Duration::from_secs(10);
        while !file("one").and_then(|path| std::fs::read_to_string(path).ok()).is_some_and(|text| text.contains("fix-login") && text.contains("gone") && text.contains("api")) {
            assert!(Instant::now() < deadline, "the session was not written down");
            std::thread::sleep(Duration::from_millis(50));
        }
        let path = file("one").unwrap();
        std::fs::create_dir_all(dir.join("two")).unwrap();
        std::fs::copy(&path, dir.join("two").join(path.file_name().unwrap())).unwrap();
        drop(shell);
        end(&pipe, daemon);
        assert!(!std::fs::read_to_string(&path).unwrap().contains("work"), "ended on purpose, it does not come back");
        std::fs::remove_dir(&gone).unwrap();

        // The next daemon has the session, and no shells until a window comes.
        let (pipe, daemon) = start("two");
        let mut script = beacon_mux::Client::connect(&pipe, None, std::sync::Arc::new(|| {})).unwrap();
        let have = script.sessions().unwrap();
        assert_eq!(have.iter().map(|s| (s.name.as_str(), s.panes, s.lost)).collect::<Vec<_>>(), [("work", 0, 4)]);
        let mut shell = window(&pipe, beacon_mux::ATTACH_AUTO);
        assert_eq!(shell.session_name(), Some("work"));
        assert_eq!(shell.tabs.iter().map(|tab| tab.tree.leaves().len()).collect::<Vec<_>>(), [2, 1, 1]);
        assert_eq!((shell.active, shell.tabs[0].name.as_str()), (1, "api"));
        let of = |n: usize| shell.tabs[n].session().map(|s| (s.label.clone(), s.cwd.clone())).unwrap();
        assert_eq!(of(1), ("fix-login".into(), there.display().to_string()));
        assert_eq!(of(2), (String::new(), String::new()), "its directory is gone");
        let said = shell.notices.iter().map(|n| n.lines.concat()).collect::<String>();
        assert!(said.contains("is back as it was") && said.contains("gone"), "{said}");
        // Once the window has said how they stand, they are shells like others.
        shell.save_layout();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let have = script.sessions().unwrap();
            if have.iter().map(|s| (s.name.as_str(), s.panes, s.lost)).collect::<Vec<_>>() == [("work", 4, 0)] {
                break;
            }
            assert!(Instant::now() < deadline, "{have:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
        drop((shell, script));
        end(&pipe, daemon);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_window_waits_for_a_machine_that_went_away() {
        use std::time::{Duration, Instant};
        let pipe = crate::testing::pipe("machine");
        let daemon = {
            let pipe = pipe.clone();
            std::thread::spawn(move || beacon_mux::daemon::run(&pipe))
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        while !beacon_mux::listening(&pipe) {
            assert!(Instant::now() < deadline, "no daemon");
            std::thread::sleep(Duration::from_millis(20));
        }
        let mut shell = window(&pipe, "work");
        shell.split(crate::panes::Dir::Right);
        shell.save_layout();
        // As if that daemon were another machine's (one ssh is never asked for).
        shell.mux_at.as_mut().unwrap().0 = "ssh:-".into();
        assert_eq!(shell.machine(), Some("-"));
        shell.prompt_agent();
        shell.toggle_review();
        assert!(shell.palette.is_none() && !shell.reviewing(), "its files are not this computer's");
        shell.notices.clear();
        // The connection ends: the panes stay as they were, and there is
        // no shell to be had until it is back.
        let real = shell.mux.take().unwrap();
        drop(real);
        let (gone_tx, tabs) = (shell.jobs.0.clone(), shell.tabs.len());
        shell.lost_machine();
        assert_eq!((shell.tabs.len(), shell.tabs[0].tree.leaves().len(), shell.notices.len()), (tabs, 2, 1));
        shell.new_tab(None);
        assert_eq!((shell.tabs.len(), shell.notices.len()), (tabs, 2));
        assert!(!shell.refresh_sessions());
        let client = loop {
            match beacon_mux::Client::connect_as(&pipe, None, "work", std::sync::Arc::new(|| {})) {
                Ok(client) => break client,
                Err(e) => assert!(Instant::now() < deadline, "{e}"),
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        gone_tx.send(super::Job::Reached(Box::new(Ok(client)))).unwrap();
        shell.pump();
        assert_eq!((shell.session_name(), shell.tabs.len(), shell.tabs[0].tree.leaves().len()), (Some("work"), tabs, 2));
        drop(shell);
        beacon_mux::Client::connect(&pipe, None, std::sync::Arc::new(|| {})).unwrap().end_session("work");
        daemon.join().unwrap().unwrap();
    }

    #[test]
    fn a_window_follows_its_shells_to_another_daemon() {
        use std::time::{Duration, Instant};
        // Two daemons of this process: the shells cannot go from one to
        // the other here (tests/handover.rs has that), so each has its own.
        let started = ["from", "to"].map(|name| {
            let pipe = crate::testing::pipe(&format!("follow-{name}"));
            let daemon = {
                let pipe = pipe.clone();
                std::thread::spawn(move || beacon_mux::daemon::run(&pipe))
            };
            let deadline = Instant::now() + Duration::from_secs(10);
            while !beacon_mux::listening(&pipe) {
                assert!(Instant::now() < deadline, "no daemon");
                std::thread::sleep(Duration::from_millis(20));
            }
            (pipe, daemon)
        });
        let mut there = window(&started[1].0, "work");
        there.split(crate::panes::Dir::Right);
        there.save_layout();
        drop(there);
        let mut shell = window(&started[0].0, "work");
        assert_eq!(shell.tabs[0].tree.leaves().len(), 1);
        shell.mux = None;
        assert!(shell.follow_daemon(&started[1].0));
        assert_eq!((shell.session_name(), shell.tabs.len(), shell.tabs[0].tree.leaves().len()), (Some("work"), 1, 2));
        assert_eq!(shell.mux_at.as_ref().unwrap().0, started[1].0, "other sessions are looked for there as well");
        assert!(shell.notices.is_empty());
        drop(shell);
        for (pipe, daemon) in started {
            let script = beacon_mux::Client::connect(&pipe, None, std::sync::Arc::new(|| {})).unwrap();
            script.end_session("work");
            drop(script);
            daemon.join().unwrap().unwrap();
        }
    }

    #[test]
    fn each_window_gets_a_session_and_can_go_to_another() {
        use std::time::{Duration, Instant};
        let pipe = crate::testing::pipe("shell-test");
        let daemon = {
            let pipe = pipe.clone();
            std::thread::spawn(move || beacon_mux::daemon::run(&pipe))
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut script = loop {
            match beacon_mux::Client::connect(&pipe, None, std::sync::Arc::new(|| {})) {
                Ok(client) => break client,
                Err(e) => assert!(Instant::now() < deadline, "no daemon: {e}"),
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        // What the daemon has, once it has caught up with windows coming and going.
        let mut settled = |want: &[(&str, u32, u32)]| {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                let have = script.sessions().unwrap();
                if have.iter().map(|s| (s.name.as_str(), s.panes, s.windows)).collect::<Vec<_>>() == want {
                    return;
                }
                assert!(Instant::now() < deadline, "wanted {want:?}, the daemon has {have:?}");
                std::thread::sleep(Duration::from_millis(20));
            }
        };

        // Two windows: a session each, a tab each.
        let mut first = window(&pipe, beacon_mux::ATTACH_AUTO);
        first.paste("used"); // or it would go with its window
        let mut second = window(&pipe, beacon_mux::ATTACH_AUTO);
        assert_eq!((first.session_name(), first.tabs.len()), (Some("1"), 1));
        assert_eq!((second.session_name(), second.tabs.len()), (Some("2"), 1));
        settled(&[("1", 1, 1), ("2", 1, 1)]);

        // What a pane does is known as the window comes, and one that waits
        // since before does not ring for it.
        let mux = second.mux.take().unwrap();
        use beacon_vt::{Status, status::{Activity, Progress}};
        let activity = Activity { progress: Some(Progress::Percent(37)), ..Default::default() };
        let was = beacon_mux::PaneInfo { id: 999, cols: 80, rows: 24, status: Status::Waiting, activity, ..Default::default() };
        second.adopt_tabs(&mux, vec![was], Default::default(), Vec::new());
        second.mux = Some(mux);
        let tab = second.tabs.pop().unwrap();
        assert_eq!((tab.status(), tab.progress()), (Status::Waiting, Some(("37%".to_string(), false))));
        assert!(tab.tree.leaves().iter().all(|(.., pane)| pane.rang));
        second.active = 0;

        // The list tells them apart, and offers the rest.
        second.prompt_sessions();
        let labels = |shell: &super::Shell, query: &str| shell.entries(query).iter().map(|e| (e.label.clone(), e.hint.clone())).collect::<Vec<_>>();
        let left_ago_words = || [59, 300, 3600, 3 * 86_400].map(super::left_ago);
        let listed = labels(&second, "");
        assert_eq!(left_ago_words(), ["left just now", "left 5 min ago", "left 1 hour ago", "left 3 days ago"]);
        assert_eq!(listed[0], ("1".to_string(), "open in another window".to_string()));
        assert_eq!(listed[1], ("2".to_string(), "this window".to_string()));
        assert_eq!(listed.iter().map(|l| l.0.as_str()).skip(2).collect::<Vec<_>>(), ["New session"]);
        // Each says how many shells it has, and each row is its session's.
        let rows = second.entries("");
        assert!(rows[0].detail.starts_with("1 shell"), "{}", rows[0].detail);
        assert_eq!((rows[0].session, rows[1].session, rows[2].session), (Some(0), Some(1), None));
        // Delete asks to end the one marked, and F2 to rename it; neither once something is typed.
        assert_eq!(second.palette_key(super::EditKey::Delete), Some(super::Action::EndSession(0)));
        assert_eq!(second.palette_rename(), Some(super::Action::RenameListed(0)));
        second.text("1");
        assert_eq!(second.palette_key(super::EditKey::Delete), None);
        second.palette_key(super::EditKey::Backspace);
        assert_eq!(labels(&second, "work").iter().map(|l| l.0.as_str()).collect::<Vec<_>>(), ["New session \u{201c}work\u{201d}"], "a name no session has starts one");
        // Ending asks first, and keeping is the answer under the hand.
        second.prompt_end(0);
        assert_eq!(labels(&second, "").iter().map(|l| l.0.as_str()).collect::<Vec<_>>(), ["Keep session 1 running", "End session 1 and its shell"]);
        assert_eq!(second.entries("")[0].action, super::Action::TogglePalette);
        second.prompt_end(1);
        assert_eq!(labels(&second, "")[1].0, "End session 2 and its shell, and close this window");
        second.palette = None;

        // A new session in the second window: the one it showed keeps its shell.
        second.split(crate::panes::Dir::Right);
        second.pump();
        second.switch_session("work");
        assert_eq!((second.session_name(), second.tabs.len()), (Some("work"), 1));
        settled(&[("1", 1, 1), ("2", 2, 0), ("work", 1, 1)]);
        // Going back finds the tab as it was left, split in two.
        second.switch_session("2");
        assert_eq!((second.session_name(), second.tabs.len()), (Some("2"), 1));
        assert_eq!(second.tabs[0].tree.leaves().len(), 2, "the split came back");
        settled(&[("1", 1, 1), ("2", 2, 1), ("work", 1, 0)]);

        // A name: taken ones are refused, with a notice.
        second.rename_session("1");
        assert_eq!((second.session_name(), second.notices.len()), (Some("2"), 1));
        second.rename_session(" notes ");
        assert_eq!(second.session_name(), Some("notes"));
        settled(&[("1", 1, 1), ("notes", 2, 1), ("work", 1, 0)]);
        // Another session, picked from the list, is renamed without this window changing its own.
        second.prompt_sessions();
        second.prompt_rename_listed(2);
        assert_eq!(second.entries("spare")[0].label, "Rename session work to \u{201c}spare\u{201d}");
        second.rename_session("spare");
        second.palette = None;
        assert_eq!(second.session_name(), Some("notes"));
        settled(&[("1", 1, 1), ("notes", 2, 1), ("spare", 1, 0)]);
        second.rename_session("notes");
        assert_eq!(second.notices.len(), 1, "its own name again is no change");

        // From one session to the next that no window shows, and back to the last.
        second.step_session(1);
        let said = || second.notices.iter().map(|n| n.lines.concat()).collect::<Vec<_>>();
        assert_eq!(second.session_name(), Some("spare"), "past session 1, which the first window shows; notices: {:?}", said());
        second.last_session();
        assert_eq!(second.session_name(), Some("notes"));
        // Once the daemon knows spare has no window again.
        settled(&[("1", 1, 1), ("notes", 2, 1), ("spare", 1, 0)]);
        second.step_session(-1);
        assert_eq!(second.session_name(), Some("spare"));
        second.last_session();
        assert_eq!((second.session_name(), second.tabs[0].tree.leaves().len()), (Some("notes"), 2));
        // A session is shown by one window: asking for the first window's says so, and changes nothing.
        second.switch_session("1");
        assert_eq!((second.session_name(), second.notices.len()), (Some("notes"), 2));
        assert!(second.notices[1].lines.concat().contains("open in another window"));
        // A tab moves to another session with its shell.
        second.new_tab(None);
        second.prompt_move();
        assert_eq!(second.entries("").iter().map(|e| e.label.as_str()).collect::<Vec<_>>(), ["Move this tab to 1", "Move this tab to spare"]);
        assert_eq!(second.entries("fresh").last().unwrap().action, super::Action::MoveTabNew);
        second.palette = None;
        second.move_tab("spare");
        assert_eq!(second.tabs.len(), 1);
        settled(&[("1", 1, 1), ("notes", 2, 1), ("spare", 2, 0)]);
        // A layout from the config file: a session that starts with its tabs.
        second.config.layout = vec![crate::config::LayoutConfig { name: "api".into(), tabs: vec![crate::config::LayoutTab { dir: Some(std::env::temp_dir()), command: None }, crate::config::LayoutTab::default()] }];
        second.prompt_sessions();
        let start = second.entries("").into_iter().find(|e| e.label == "Start api").expect("the layout is offered");
        assert_eq!((start.hint.as_str(), start.action), ("layout  \u{b7}  2 tabs", super::Action::StartLayout(0)));
        second.palette = None;
        second.start_layout(0);
        assert_eq!((second.session_name(), second.tabs.len()), (Some("api"), 2));
        settled(&[("1", 1, 1), ("notes", 2, 0), ("spare", 2, 0), ("api", 2, 1)]);
        second.prompt_sessions();
        assert!(!second.entries("").iter().any(|e| e.label == "Start api"), "started, it is a session like the others");
        second.palette = None;
        second.last_session();
        assert_eq!(second.session_name(), Some("notes"));
        settled(&[("1", 1, 1), ("notes", 2, 1), ("spare", 2, 0), ("api", 2, 0)]);

        // Closing a window leaves its session; the next window takes the
        // one left last, not one that a window is showing.
        drop(first);
        settled(&[("1", 1, 0), ("notes", 2, 1), ("spare", 2, 0), ("api", 2, 0)]);
        let third = window(&pipe, beacon_mux::ATTACH_AUTO);
        assert_eq!((third.session_name(), third.tabs.len()), (Some("1"), 1));

        // Ending everything ends the daemon.
        drop((second, third));
        for name in ["1", "notes", "spare", "api"] {
            script.end_session(name);
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        while !script.sessions().unwrap_or_default().is_empty() {
            assert!(Instant::now() < deadline, "the sessions did not end");
            std::thread::sleep(Duration::from_millis(20));
        }
        drop(script);
        daemon.join().unwrap().unwrap();
    }
}
