//! Safe wrapper over libghostty-vt.
//!
//! All types here are `!Send`/`!Sync`: a terminal and everything derived
//! from it live on one thread (the pane's IO thread).

pub use beacon_vt_sys as sys;

pub mod status;
pub use status::Status;
mod find;
pub use find::{Link, Search, Span, address_around};
pub mod vi;

use std::{ffi::c_void, fmt, ptr};

/// An error code returned by libghostty-vt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Error(pub i32);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self.0 {
            sys::GHOSTTY_OUT_OF_MEMORY => "out of memory",
            sys::GHOSTTY_INVALID_VALUE => "invalid value",
            sys::GHOSTTY_OUT_OF_SPACE => "out of space",
            sys::GHOSTTY_NO_VALUE => "no value",
            sys::GHOSTTY_UNSUPPORTED => "unsupported",
            _ => "error",
        };
        write!(f, "libghostty-vt: {name} ({})", self.0)
    }
}
impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

fn check(r: sys::GhosttyResult) -> Result<()> {
    if r == sys::GHOSTTY_SUCCESS { Ok(()) } else { Err(Error(r)) }
}

/// 8-bit RGB colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl From<sys::GhosttyColorRgb> for Rgb {
    fn from(c: sys::GhosttyColorRgb) -> Self {
        Rgb { r: c.r, g: c.g, b: c.b }
    }
}

/// Output format for [`Terminal::format`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Plain,
    /// VT sequences that recreate the screen (used as attach fallback).
    Vt,
    Html,
}

/// The path in what a shell reported as its directory: the address
/// without `file://` and the host, its `%xx` escapes undone, and on
/// Windows without the slash before a drive letter.
pub fn directory_of(pwd: &str) -> Option<String> {
    let path = match pwd.strip_prefix("file://") {
        Some(rest) => &rest[rest.find('/')?..],
        None => pwd,
    };
    let mut bytes = Vec::with_capacity(path.len());
    let mut rest = path.as_bytes();
    while let Some((&b, tail)) = rest.split_first() {
        let hex = (b == b'%' && tail.len() >= 2).then(|| std::str::from_utf8(&tail[..2]).ok().and_then(|h| u8::from_str_radix(h, 16).ok())).flatten();
        bytes.push(hex.unwrap_or(b));
        rest = if hex.is_some() { &tail[2..] } else { tail };
    }
    let path = String::from_utf8(bytes).ok()?;
    let drive = |p: &str| p.len() >= 2 && p.as_bytes()[0].is_ascii_alphabetic() && p.as_bytes()[1] == b':';
    let path = match path.strip_prefix('/') {
        Some(rest) if drive(rest) => rest.to_string(),
        _ => path,
    };
    (!path.is_empty()).then_some(path)
}

/// A terminal: parser plus screen state.
pub struct Terminal {
    raw: sys::GhosttyTerminal,
    gesture: Option<Gesture>,
}

/// Library state that turns pointer presses and drags into a selection,
/// with one reusable event object per event type.
struct Gesture {
    g: sys::GhosttySelectionGesture,
    press: sys::GhosttySelectionGestureEvent,
    drag: sys::GhosttySelectionGestureEvent,
    release: sys::GhosttySelectionGestureEvent,
    tick: sys::GhosttySelectionGestureEvent,
}

/// Presses closer together than this, in time and distance, count as a
/// double or triple click.
const REPEAT_INTERVAL_NS: u64 = 500_000_000;
const REPEAT_DISTANCE_PX: f64 = 8.0;

/// Where the pointer is during a selection gesture.
#[derive(Clone, Copy, Debug)]
pub struct SelectPoint {
    /// Viewport cell under the pointer.
    pub col: u16,
    pub row: u16,
    /// Pointer position in pane pixels.
    pub x: f32,
    pub y: f32,
}

/// Pane layout needed to interpret a selection drag.
#[derive(Clone, Copy, Debug)]
pub struct SelectGeometry {
    pub columns: u32,
    pub cell_width: u32,
    pub padding_left: u32,
    pub height: u32,
}

impl Terminal {
    pub fn new(cols: u16, rows: u16) -> Result<Self> {
        let mut raw: sys::GhosttyTerminal = ptr::null_mut();
        check(unsafe { sys::ghostty_terminal_new(ptr::null(), &mut raw, cols, rows) })?;
        Ok(Terminal { raw, gesture: None })
    }

    fn set<T>(&mut self, option: sys::GhosttyTerminalOption, value: &T) {
        unsafe { sys::ghostty_terminal_set(self.raw, option, value as *const T as *const c_void) };
    }

    /// Keep at most `lines` of what has scrolled off the top; none for 0.
    /// The terminal's own default is about one screenful per thousand
    /// columns of text, far less than anyone expects, so set this.
    /// Lowering it drops the oldest lines at once.
    pub fn set_scrollback(&mut self, lines: usize) {
        // History is bounded by lines alone: the byte limit is lifted.
        let bytes: usize = if lines == 0 { 0 } else { usize::MAX };
        self.set(sys::GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_BYTES, &bytes);
        self.set(sys::GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_LINES, &lines);
    }

    /// The cursor a program gets when it asks for none in particular,
    /// which is also put in place now.
    pub fn set_default_cursor(&mut self, shape: CursorShape, blink: bool) {
        let style: sys::GhosttyCursorStyle = match shape {
            CursorShape::Block | CursorShape::Hollow => sys::GHOSTTY_CURSOR_STYLE_BLOCK,
            CursorShape::Bar => sys::GHOSTTY_CURSOR_STYLE_BAR,
            CursorShape::Underline => sys::GHOSTTY_CURSOR_STYLE_UNDERLINE,
        };
        self.set(sys::GHOSTTY_TERMINAL_OPT_DEFAULT_CURSOR_STYLE, &style);
        self.set(sys::GHOSTTY_TERMINAL_OPT_DEFAULT_CURSOR_BLINK, &blink);
        self.write(b"\x1b[0 q");
    }

    /// Feed bytes from the PTY.
    pub fn write(&mut self, bytes: &[u8]) {
        unsafe { sys::ghostty_terminal_vt_write(self.raw, bytes.as_ptr(), bytes.len()) }
    }

    pub fn resize(&mut self, cols: u16, rows: u16, cell_w_px: u32, cell_h_px: u32) -> Result<()> {
        check(unsafe { sys::ghostty_terminal_resize(self.raw, cols, rows, cell_w_px, cell_h_px) })
    }

    /// Render the terminal contents in the given format.
    pub fn format(&self, format: Format) -> Result<Vec<u8>> {
        self.format_range(format, None)
    }

    /// Terminal output that, written to a fresh terminal of the same
    /// size, rebuilds this one: its text and styles plus modes, cursor,
    /// scrolling region, tab stops, keyboard flags and the rest.
    pub fn format_state(&self) -> Result<Vec<u8>> {
        self.format_with(Format::Vt, None, Some(sys::GHOSTTY_FORMATTER_EXTRAS_ALL as sys::GhosttyFormatterExtras))
    }

    fn format_range(&self, format: Format, selection: Option<&sys::GhosttySelection>) -> Result<Vec<u8>> {
        self.format_with(format, selection, None)
    }

    fn format_with(&self, format: Format, selection: Option<&sys::GhosttySelection>, extras: Option<sys::GhosttyFormatterExtras>) -> Result<Vec<u8>> {
        let mut f: sys::GhosttyFormatter = ptr::null_mut();
        check(unsafe { sys::ghostty_formatter_terminal_new(ptr::null(), &mut f, self.raw) })?;
        let emit: sys::GhosttyFormatterFormat = match format {
            Format::Plain => sys::GHOSTTY_FORMATTER_FORMAT_PLAIN,
            Format::Vt => sys::GHOSTTY_FORMATTER_FORMAT_VT,
            Format::Html => sys::GHOSTTY_FORMATTER_FORMAT_HTML,
        };
        let result = (|| {
            check(unsafe {
                sys::ghostty_formatter_set(
                    f,
                    sys::GHOSTTY_FORMATTER_OPT_EMIT,
                    &emit as *const _ as *const c_void,
                )
            })?;
            if let Some(extras) = extras {
                check(unsafe { sys::ghostty_formatter_set(f, sys::GHOSTTY_FORMATTER_OPT_EXTRAS, &extras as *const _ as *const c_void) })?;
                // Empty rows at the end count: without them all that is
                // above would come to stand lower than it did, and the
                // cursor on top of some of it.
                let trim = false;
                check(unsafe { sys::ghostty_formatter_set(f, sys::GHOSTTY_FORMATTER_OPT_TRIM, &trim as *const _ as *const c_void) })?;
            }
            if let Some(sel) = selection {
                // A line the terminal wrapped is one line, as the program
                // wrote it; a block is taken row by row.
                let unwrap = !sel.rectangle;
                check(unsafe { sys::ghostty_formatter_set(f, sys::GHOSTTY_FORMATTER_OPT_UNWRAP, &unwrap as *const _ as *const c_void) })?;
                check(unsafe { sys::ghostty_formatter_set(f, sys::GHOSTTY_FORMATTER_OPT_SELECTION, sel as *const _ as *const c_void) })?;
            }
            let (mut p, mut len) = (ptr::null_mut::<u8>(), 0usize);
            check(unsafe { sys::ghostty_formatter_format_alloc(f, ptr::null(), &mut p, &mut len) })?;
            let out = if p.is_null() {
                Vec::new()
            } else {
                let v = unsafe { std::slice::from_raw_parts(p, len) }.to_vec();
                unsafe { sys::ghostty_free(ptr::null(), p, len) };
                v
            };
            Ok(out)
        })();
        unsafe { sys::ghostty_formatter_free(f) };
        result
    }

    /// The window title set by the running program (OSC 0/2), if any.
    pub fn title(&self) -> Option<String> {
        let mut out = sys::GhosttyString { ptr: ptr::null(), len: 0 };
        let r = unsafe { sys::ghostty_terminal_get(self.raw, sys::GHOSTTY_TERMINAL_DATA_TITLE, &mut out as *mut _ as *mut c_void) };
        if r != sys::GHOSTTY_SUCCESS || out.ptr.is_null() || out.len == 0 {
            return None;
        }
        let bytes = unsafe { std::slice::from_raw_parts(out.ptr, out.len) };
        Some(String::from_utf8_lossy(bytes).into_owned())
    }

    /// The directory the shell says it is in (OSC 7), as it said it:
    /// usually a `file://host/path` address. See [`directory_of`].
    pub fn pwd(&self) -> Option<String> {
        let mut out = sys::GhosttyString { ptr: ptr::null(), len: 0 };
        if !self.get(sys::GHOSTTY_TERMINAL_DATA_PWD, &mut out) || out.ptr.is_null() || out.len == 0 {
            return None;
        }
        Some(String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(out.ptr, out.len) }).into_owned())
    }

    fn get<T>(&self, what: sys::GhosttyTerminalData, out: &mut T) -> bool {
        unsafe { sys::ghostty_terminal_get(self.raw, what, out as *mut T as *mut c_void) == sys::GHOSTTY_SUCCESS }
    }

    fn selection(&self) -> Option<sys::GhosttySelection> {
        let mut sel: sys::GhosttySelection = unsafe { std::mem::zeroed() };
        self.get(sys::GHOSTTY_TERMINAL_DATA_SELECTION, &mut sel).then_some(sel)
    }

    pub fn has_selection(&self) -> bool {
        self.selection().is_some()
    }

    /// The selected text, if there is a selection.
    pub fn selection_text(&self) -> Option<String> {
        let sel = self.selection()?;
        let bytes = self.format_range(Format::Plain, Some(&sel)).ok()?;
        Some(String::from_utf8_lossy(&bytes).into_owned())
    }

    pub fn clear_selection(&mut self) {
        unsafe { sys::ghostty_terminal_set(self.raw, sys::GHOSTTY_TERMINAL_OPT_SELECTION, ptr::null()) };
    }

    fn gesture(&mut self) -> Result<&Gesture> {
        if self.gesture.is_none() {
            let mut g = Gesture { g: ptr::null_mut(), press: ptr::null_mut(), drag: ptr::null_mut(), release: ptr::null_mut(), tick: ptr::null_mut() };
            unsafe {
                check(sys::ghostty_selection_gesture_new(ptr::null(), &mut g.g))?;
                // If one of these fails the others leak; that only happens when out of memory.
                check(sys::ghostty_selection_gesture_event_new(ptr::null(), &mut g.press, sys::GHOSTTY_SELECTION_GESTURE_EVENT_TYPE_PRESS))?;
                check(sys::ghostty_selection_gesture_event_new(ptr::null(), &mut g.drag, sys::GHOSTTY_SELECTION_GESTURE_EVENT_TYPE_DRAG))?;
                check(sys::ghostty_selection_gesture_event_new(ptr::null(), &mut g.release, sys::GHOSTTY_SELECTION_GESTURE_EVENT_TYPE_RELEASE))?;
                check(sys::ghostty_selection_gesture_event_new(ptr::null(), &mut g.tick, sys::GHOSTTY_SELECTION_GESTURE_EVENT_TYPE_AUTOSCROLL_TICK))?;
            }
            self.gesture = Some(g);
        }
        Ok(self.gesture.as_ref().unwrap())
    }

    fn viewport_ref(&self, col: u16, row: u16) -> Option<sys::GhosttyGridRef> {
        let mut point: sys::GhosttyPoint = unsafe { std::mem::zeroed() };
        point.tag = sys::GHOSTTY_POINT_TAG_VIEWPORT;
        point.value.coordinate = sys::GhosttyPointCoordinate { x: col, y: row as u32 };
        let mut r: sys::GhosttyGridRef = unsafe { std::mem::zeroed() };
        (unsafe { sys::ghostty_terminal_grid_ref(self.raw, point, &mut r) } == sys::GHOSTTY_SUCCESS).then_some(r)
    }

    /// Run a gesture event and make its result the active selection.
    /// Returns whether the event produced a selection.
    fn apply_gesture(&mut self, ev: sys::GhosttySelectionGestureEvent, g: sys::GhosttySelectionGesture) -> bool {
        let mut sel: sys::GhosttySelection = unsafe { std::mem::zeroed() };
        if unsafe { sys::ghostty_selection_gesture_event(g, self.raw, ev, &mut sel) } != sys::GHOSTTY_SUCCESS {
            return false;
        }
        unsafe { sys::ghostty_terminal_set(self.raw, sys::GHOSTTY_TERMINAL_OPT_SELECTION, &sel as *const _ as *const c_void) };
        true
    }

    /// The left button went down at `at`. `time_ns` is a monotonic clock,
    /// used to recognise double clicks (word) and triple clicks (line). A
    /// plain single click clears the selection.
    pub fn select_press(&mut self, at: SelectPoint, time_ns: u64) {
        let Some(r) = self.viewport_ref(at.col, at.row) else { return };
        let Ok(&Gesture { g, press, .. }) = self.gesture() else { return };
        let pos = sys::GhosttySurfacePosition { x: at.x as f64, y: at.y as f64 };
        unsafe {
            sys::ghostty_selection_gesture_event_set(press, sys::GHOSTTY_SELECTION_GESTURE_EVENT_OPT_REF, &r as *const _ as *const c_void);
            sys::ghostty_selection_gesture_event_set(press, sys::GHOSTTY_SELECTION_GESTURE_EVENT_OPT_POSITION, &pos as *const _ as *const c_void);
            sys::ghostty_selection_gesture_event_set(press, sys::GHOSTTY_SELECTION_GESTURE_EVENT_OPT_TIME_NS, &time_ns as *const _ as *const c_void);
            sys::ghostty_selection_gesture_event_set(press, sys::GHOSTTY_SELECTION_GESTURE_EVENT_OPT_REPEAT_INTERVAL_NS, &REPEAT_INTERVAL_NS as *const _ as *const c_void);
            sys::ghostty_selection_gesture_event_set(press, sys::GHOSTTY_SELECTION_GESTURE_EVENT_OPT_REPEAT_DISTANCE, &REPEAT_DISTANCE_PX as *const _ as *const c_void);
        }
        if !self.apply_gesture(press, g) {
            self.clear_selection();
        }
    }

    /// The pointer moved to `at` with the left button held.
    pub fn select_drag(&mut self, at: SelectPoint, geometry: SelectGeometry, rectangle: bool) {
        let Some(r) = self.viewport_ref(at.col, at.row) else { return };
        let Ok(&Gesture { g, drag, .. }) = self.gesture() else { return };
        let pos = sys::GhosttySurfacePosition { x: at.x as f64, y: at.y as f64 };
        let geo = sys::GhosttySelectionGestureGeometry { columns: geometry.columns, cell_width: geometry.cell_width, padding_left: geometry.padding_left, screen_height: geometry.height };
        unsafe {
            sys::ghostty_selection_gesture_event_set(drag, sys::GHOSTTY_SELECTION_GESTURE_EVENT_OPT_REF, &r as *const _ as *const c_void);
            sys::ghostty_selection_gesture_event_set(drag, sys::GHOSTTY_SELECTION_GESTURE_EVENT_OPT_POSITION, &pos as *const _ as *const c_void);
            sys::ghostty_selection_gesture_event_set(drag, sys::GHOSTTY_SELECTION_GESTURE_EVENT_OPT_GEOMETRY, &geo as *const _ as *const c_void);
            sys::ghostty_selection_gesture_event_set(drag, sys::GHOSTTY_SELECTION_GESTURE_EVENT_OPT_RECTANGLE, &rectangle as *const _ as *const c_void);
        }
        self.apply_gesture(drag, g);
    }

    /// The left button was released.
    pub fn select_release(&mut self, at: SelectPoint) {
        let r = self.viewport_ref(at.col, at.row);
        let Ok(&Gesture { g, release, .. }) = self.gesture() else { return };
        let value = r.as_ref().map_or(ptr::null(), |r| r as *const _ as *const c_void);
        unsafe { sys::ghostty_selection_gesture_event_set(release, sys::GHOSTTY_SELECTION_GESTURE_EVENT_OPT_REF, value) };
        self.apply_gesture(release, g);
    }

    /// While a drag holds the pointer above or below the pane: -1 to
    /// scroll up, 1 to scroll down, 0 otherwise.
    pub fn select_autoscroll(&mut self) -> i8 {
        let raw = self.raw;
        let Some(g) = &self.gesture else { return 0 };
        let mut dir: sys::GhosttySelectionGestureAutoscroll = sys::GHOSTTY_SELECTION_GESTURE_AUTOSCROLL_NONE;
        unsafe { sys::ghostty_selection_gesture_get(g.g, raw, sys::GHOSTTY_SELECTION_GESTURE_DATA_AUTOSCROLL, &mut dir as *mut _ as *mut c_void) };
        match dir {
            sys::GHOSTTY_SELECTION_GESTURE_AUTOSCROLL_UP => -1,
            sys::GHOSTTY_SELECTION_GESTURE_AUTOSCROLL_DOWN => 1,
            _ => 0,
        }
    }

    /// Scroll one row in the autoscroll direction and extend the drag.
    pub fn select_autoscroll_tick(&mut self, at: SelectPoint, geometry: SelectGeometry) {
        let Ok(&Gesture { g, tick, .. }) = self.gesture() else { return };
        let coord = sys::GhosttyPointCoordinate { x: at.col, y: at.row as u32 };
        let pos = sys::GhosttySurfacePosition { x: at.x as f64, y: at.y as f64 };
        let geo = sys::GhosttySelectionGestureGeometry { columns: geometry.columns, cell_width: geometry.cell_width, padding_left: geometry.padding_left, screen_height: geometry.height };
        unsafe {
            sys::ghostty_selection_gesture_event_set(tick, sys::GHOSTTY_SELECTION_GESTURE_EVENT_OPT_VIEWPORT, &coord as *const _ as *const c_void);
            sys::ghostty_selection_gesture_event_set(tick, sys::GHOSTTY_SELECTION_GESTURE_EVENT_OPT_POSITION, &pos as *const _ as *const c_void);
            sys::ghostty_selection_gesture_event_set(tick, sys::GHOSTTY_SELECTION_GESTURE_EVENT_OPT_GEOMETRY, &geo as *const _ as *const c_void);
        }
        self.apply_gesture(tick, g);
    }

    /// Scroll the viewport through the scrollback. Negative is up.
    pub fn scroll_rows(&mut self, delta: isize) {
        let mut b = sys::GhosttyTerminalScrollViewport { tag: sys::GHOSTTY_TERMINAL_SCROLL_VIEWPORT_DELTA, ..Default::default() };
        b.value.delta = delta;
        unsafe { sys::ghostty_terminal_scroll_viewport(self.raw, b) };
    }

    /// Scroll the viewport by prompts, where the shell marks them
    /// (OSC 133): negative towards older ones. Without marks, or with no
    /// prompt that way, nothing moves.
    pub fn scroll_prompts(&mut self, delta: isize) {
        let mut b = sys::GhosttyTerminalScrollViewport { tag: sys::GHOSTTY_TERMINAL_SCROLL_VIEWPORT_DELTA_PROMPT, ..Default::default() };
        b.value.delta_prompt = delta;
        unsafe { sys::ghostty_terminal_scroll_viewport(self.raw, b) };
    }

    /// Return the viewport to the live screen.
    pub fn scroll_to_bottom(&mut self) {
        let b = sys::GhosttyTerminalScrollViewport { tag: sys::GHOSTTY_TERMINAL_SCROLL_VIEWPORT_BOTTOM, ..Default::default() };
        unsafe { sys::ghostty_terminal_scroll_viewport(self.raw, b) };
    }

    /// Scroll position: rows in total, the viewport's first row, and the
    /// viewport's height in rows.
    pub fn scrollbar(&self) -> Option<Scrollbar> {
        let mut sb = sys::GhosttyTerminalScrollbar { total: 0, offset: 0, len: 0 };
        self.get(sys::GHOSTTY_TERMINAL_DATA_SCROLLBAR, &mut sb).then_some(Scrollbar { total: sb.total, offset: sb.offset, len: sb.len })
    }

    /// Whether a DEC private mode (`CSI ? n h`) is set.
    pub fn dec_mode(&self, number: u16) -> bool {
        let mut q = sys::GhosttyTerminalModeConfig { mode: number & 0x7fff, value: false };
        self.get(sys::GHOSTTY_TERMINAL_DATA_MODE, &mut q) && q.value
    }

    /// Whether the running program asked for mouse events.
    pub fn mouse_tracking(&self) -> bool {
        let mut on = false;
        self.get(sys::GHOSTTY_TERMINAL_DATA_MOUSE_TRACKING, &mut on) && on
    }

    /// Whether the alternate screen (full-screen programs) is showing.
    pub fn alt_screen(&self) -> bool {
        let mut screen: sys::GhosttyTerminalScreen = sys::GHOSTTY_TERMINAL_SCREEN_PRIMARY;
        self.get(sys::GHOSTTY_TERMINAL_DATA_ACTIVE_SCREEN, &mut screen) && screen == sys::GHOSTTY_TERMINAL_SCREEN_ALTERNATE
    }

    /// Bytes to send to the program for pasted `text`: unsafe control
    /// bytes are stripped, and the text is wrapped in bracketed-paste
    /// markers when the program enabled them.
    pub fn encode_paste(&self, text: &str) -> Vec<u8> {
        let bracketed = self.dec_mode(2004);
        let mut data = text.as_bytes().to_vec();
        let mut out = vec![0u8; data.len() + 16];
        let mut written = 0usize;
        let mut r = unsafe { sys::ghostty_paste_encode(data.as_mut_ptr().cast(), data.len(), bracketed, out.as_mut_ptr(), out.len(), &mut written) };
        if r == sys::GHOSTTY_OUT_OF_SPACE {
            out.resize(written, 0);
            r = unsafe { sys::ghostty_paste_encode(data.as_mut_ptr().cast(), data.len(), bracketed, out.as_mut_ptr(), out.len(), &mut written) };
        }
        if r != sys::GHOSTTY_SUCCESS {
            return Vec::new();
        }
        out.truncate(written);
        out
    }

    pub fn plain_text(&self) -> Result<String> {
        Ok(String::from_utf8_lossy(&self.format(Format::Plain)?).into_owned())
    }

    pub fn as_raw(&self) -> sys::GhosttyTerminal {
        self.raw
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        if let Some(g) = self.gesture.take() {
            unsafe {
                sys::ghostty_selection_gesture_free(g.g, self.raw);
                for ev in [g.press, g.drag, g.release, g.tick] {
                    sys::ghostty_selection_gesture_event_free(ev);
                }
            }
        }
        unsafe { sys::ghostty_terminal_free(self.raw) }
    }
}

/// How much of the frame changed in the last [`RenderState::update`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dirty {
    Clean,
    Partial,
    Full,
}

/// Underline style of a cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Underline {
    #[default]
    None,
    Single,
    Double,
    Curly,
    Dotted,
    Dashed,
}

/// Text attributes of a cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CellStyle {
    pub bold: bool,
    pub italic: bool,
    pub faint: bool,
    pub inverse: bool,
    pub invisible: bool,
    pub strikethrough: bool,
    pub overline: bool,
    pub underline: Underline,
    /// Explicit underline colour, given as RGB or as a place in the palette.
    pub underline_color: Option<Rgb>,
}

impl CellStyle {
    /// `palette` is asked for the colour of a place in it.
    fn from_raw(s: &sys::GhosttyStyle, palette: impl FnOnce(u8) -> Option<Rgb>) -> Self {
        let f = s.flags;
        let has = |bit: u16| f & (1 << bit) != 0;
        let underline = match ((f >> 8) & 0x7) as sys::GhosttySgrUnderline {
            sys::GHOSTTY_SGR_UNDERLINE_SINGLE => Underline::Single,
            sys::GHOSTTY_SGR_UNDERLINE_DOUBLE => Underline::Double,
            sys::GHOSTTY_SGR_UNDERLINE_CURLY => Underline::Curly,
            sys::GHOSTTY_SGR_UNDERLINE_DOTTED => Underline::Dotted,
            sys::GHOSTTY_SGR_UNDERLINE_DASHED => Underline::Dashed,
            _ => Underline::None,
        };
        // SAFETY: the tag says which field of the union was written.
        let underline_color = match s.underline_color.tag as sys::GhosttyStyleColorTag {
            sys::GHOSTTY_STYLE_COLOR_RGB => Some(unsafe { s.underline_color.value.rgb }.into()),
            sys::GHOSTTY_STYLE_COLOR_PALETTE => palette(unsafe { s.underline_color.value.palette }),
            _ => None,
        };
        CellStyle {
            bold: has(0),
            italic: has(1),
            faint: has(2),
            inverse: has(4),
            invisible: has(5),
            strikethrough: has(6),
            overline: has(7),
            underline,
            underline_color,
        }
    }
}

/// One cell as seen by a renderer.
#[derive(Debug)]
pub struct Cell<'a> {
    pub style: CellStyle,
    pub x: u16,
    pub y: u16,
    /// The grapheme cluster, empty for a blank cell.
    pub text: &'a str,
    /// `None` means "use the default colour".
    pub fg: Option<Rgb>,
    pub bg: Option<Rgb>,
    /// Whether the cell is inside the active selection.
    pub selected: bool,
}

/// A copy of everything needed to draw one frame.
pub struct RenderState {
    raw: sys::GhosttyRenderState,
    rows: sys::GhosttyRenderStateRowIterator,
    cells: sys::GhosttyRenderStateRowCells,
    scratch: Vec<u8>,
    /// The frame's palette, read when a cell first needs it.
    palette: Option<Box<[sys::GhosttyColorRgb; 256]>>,
}

impl RenderState {
    pub fn new() -> Result<Self> {
        let mut raw: sys::GhosttyRenderState = ptr::null_mut();
        check(unsafe { sys::ghostty_render_state_new(ptr::null(), &mut raw) })?;
        let mut s = RenderState { raw, rows: ptr::null_mut(), cells: ptr::null_mut(), scratch: vec![0; 64], palette: None };
        check(unsafe { sys::ghostty_render_state_row_iterator_new(ptr::null(), &mut s.rows) })?;
        check(unsafe { sys::ghostty_render_state_row_cells_new(ptr::null(), &mut s.cells) })?;
        Ok(s)
    }

    /// Capture the terminal's current frame.
    pub fn update(&mut self, term: &Terminal) -> Result<()> {
        self.palette = None;
        check(unsafe { sys::ghostty_render_state_update(self.raw, term.raw) })
    }

    fn get<T>(&self, what: sys::GhosttyRenderStateData, out: &mut T) -> Result<()> {
        check(unsafe { sys::ghostty_render_state_get(self.raw, what, out as *mut T as *mut c_void) })
    }

    pub fn size(&self) -> Result<(u16, u16)> {
        let (mut c, mut r) = (0u16, 0u16);
        self.get(sys::GHOSTTY_RENDER_STATE_DATA_COLS, &mut c)?;
        self.get(sys::GHOSTTY_RENDER_STATE_DATA_ROWS, &mut r)?;
        Ok((c, r))
    }

    pub fn dirty(&self) -> Result<Dirty> {
        let mut d: sys::GhosttyRenderStateDirty = 0;
        self.get(sys::GHOSTTY_RENDER_STATE_DATA_DIRTY, &mut d)?;
        Ok(match d {
            sys::GHOSTTY_RENDER_STATE_DIRTY_FALSE => Dirty::Clean,
            sys::GHOSTTY_RENDER_STATE_DIRTY_PARTIAL => Dirty::Partial,
            _ => Dirty::Full,
        })
    }

    /// Default (background, foreground) colours of the captured frame.
    pub fn default_colors(&self) -> Result<(Rgb, Rgb)> {
        let mut bg = sys::GhosttyColorRgb::default();
        let mut fg = sys::GhosttyColorRgb::default();
        self.get(sys::GHOSTTY_RENDER_STATE_DATA_COLOR_BACKGROUND, &mut bg)?;
        self.get(sys::GHOSTTY_RENDER_STATE_DATA_COLOR_FOREGROUND, &mut fg)?;
        Ok((bg.into(), fg.into()))
    }

    /// Cursor position in the viewport, if it is visible there.
    pub fn cursor(&self) -> Result<Option<(u16, u16)>> {
        let (mut visible, mut in_view) = (false, false);
        self.get(sys::GHOSTTY_RENDER_STATE_DATA_CURSOR_VISIBLE, &mut visible)?;
        self.get(sys::GHOSTTY_RENDER_STATE_DATA_CURSOR_VIEWPORT_HAS_VALUE, &mut in_view)?;
        if !visible || !in_view {
            return Ok(None);
        }
        let (mut x, mut y) = (0u16, 0u16);
        self.get(sys::GHOSTTY_RENDER_STATE_DATA_CURSOR_VIEWPORT_X, &mut x)?;
        self.get(sys::GHOSTTY_RENDER_STATE_DATA_CURSOR_VIEWPORT_Y, &mut y)?;
        Ok(Some((x, y)))
    }

    /// The cursor's shape, and whether it blinks.
    pub fn cursor_look(&self) -> Result<(CursorShape, bool)> {
        let (mut style, mut blinking): (sys::GhosttyCursorStyle, bool) = (sys::GHOSTTY_CURSOR_STYLE_BLOCK, false);
        self.get(sys::GHOSTTY_RENDER_STATE_DATA_CURSOR_VISUAL_STYLE, &mut style)?;
        self.get(sys::GHOSTTY_RENDER_STATE_DATA_CURSOR_BLINKING, &mut blinking)?;
        let shape = match style {
            sys::GHOSTTY_CURSOR_STYLE_BAR => CursorShape::Bar,
            sys::GHOSTTY_CURSOR_STYLE_UNDERLINE => CursorShape::Underline,
            sys::GHOSTTY_CURSOR_STYLE_BLOCK_HOLLOW => CursorShape::Hollow,
            _ => CursorShape::Block,
        };
        Ok((shape, blinking))
    }

    /// Visit every cell of the captured frame, row by row.
    pub fn for_each_cell(&mut self, mut f: impl FnMut(Cell<'_>)) -> Result<()> {
        let mut rows = self.rows;
        self.get(sys::GHOSTTY_RENDER_STATE_DATA_ROW_ITERATOR, &mut rows)?;
        let mut y = 0u16;
        while unsafe { sys::ghostty_render_state_row_iterator_next(self.rows) } {
            let mut cells = self.cells;
            check(unsafe {
                sys::ghostty_render_state_row_get(
                    self.rows,
                    sys::GHOSTTY_RENDER_STATE_ROW_DATA_CELLS,
                    &mut cells as *mut _ as *mut c_void,
                )
            })?;
            // One query per row tells which columns are selected.
            let mut range = sys::GhosttyRenderStateRowSelection { size: std::mem::size_of::<sys::GhosttyRenderStateRowSelection>(), start_x: 0, end_x: 0 };
            let has_selection = unsafe { sys::ghostty_render_state_row_get(self.rows, sys::GHOSTTY_RENDER_STATE_ROW_DATA_SELECTION, &mut range as *mut _ as *mut c_void) } == sys::GHOSTTY_SUCCESS;
            let mut x = 0u16;
            while unsafe { sys::ghostty_render_state_row_cells_next(self.cells) } {
                let len = self.cell_text()?;
                let fg = self.cell_color(sys::GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_FG_COLOR)?;
                let bg = self.cell_color(sys::GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_BG_COLOR)?;
                let style = self.cell_style()?;
                let text = std::str::from_utf8(&self.scratch[..len]).unwrap_or("\u{FFFD}");
                let selected = has_selection && x >= range.start_x && x <= range.end_x;
                f(Cell { style, x, y, text, fg, bg, selected });
                x += 1;
            }
            y += 1;
        }
        Ok(())
    }

    fn cell_style(&mut self) -> Result<CellStyle> {
        let mut styled = false;
        check(unsafe {
            sys::ghostty_render_state_row_cells_get(
                self.cells,
                sys::GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_HAS_STYLING,
                &mut styled as *mut _ as *mut c_void,
            )
        })?;
        if !styled {
            return Ok(CellStyle::default());
        }
        let mut raw = sys::GhosttyStyle::default();
        check(unsafe {
            sys::ghostty_render_state_row_cells_get(
                self.cells,
                sys::GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_STYLE,
                &mut raw as *mut _ as *mut c_void,
            )
        })?;
        let (state, kept) = (self.raw, &mut self.palette);
        Ok(CellStyle::from_raw(&raw, |index| {
            if kept.is_none() {
                let mut colors = Box::new([sys::GhosttyColorRgb::default(); 256]);
                // SAFETY: the palette is written as 256 colours, which is the room there is.
                let read = unsafe { sys::ghostty_render_state_get(state, sys::GHOSTTY_RENDER_STATE_DATA_COLOR_PALETTE, colors.as_mut_ptr() as *mut c_void) };
                *kept = (read == sys::GHOSTTY_SUCCESS).then_some(colors);
            }
            kept.as_ref().map(|colors| colors[index as usize].into())
        }))
    }

    fn cell_text(&mut self) -> Result<usize> {
        loop {
            let mut buf = sys::GhosttyBuffer {
                ptr: self.scratch.as_mut_ptr(),
                cap: self.scratch.len(),
                len: 0,
            };
            let r = unsafe {
                sys::ghostty_render_state_row_cells_get(
                    self.cells,
                    sys::GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_GRAPHEMES_UTF8,
                    &mut buf as *mut _ as *mut c_void,
                )
            };
            if r == sys::GHOSTTY_OUT_OF_SPACE {
                self.scratch.resize(buf.len.max(self.scratch.len() * 2), 0);
                continue;
            }
            check(r)?;
            return Ok(buf.len);
        }
    }

    fn cell_color(&self, what: sys::GhosttyRenderStateRowCellsData) -> Result<Option<Rgb>> {
        let mut c = sys::GhosttyColorRgb::default();
        let r = unsafe {
            sys::ghostty_render_state_row_cells_get(self.cells, what, &mut c as *mut _ as *mut c_void)
        };
        if r == sys::GHOSTTY_NO_VALUE {
            return Ok(None);
        }
        check(r)?;
        Ok(Some(c.into()))
    }
}

impl Drop for RenderState {
    fn drop(&mut self) {
        unsafe {
            sys::ghostty_render_state_row_cells_free(self.cells);
            sys::ghostty_render_state_row_iterator_free(self.rows);
            sys::ghostty_render_state_free(self.raw);
        }
    }
}

/// Whether a key went down, auto-repeated, or came up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyAction {
    Press,
    Repeat,
    Release,
}

/// Modifier bits for [`KeyInput`].
pub mod mods {
    pub const SHIFT: u16 = 1;
    pub const CTRL: u16 = 2;
    pub const ALT: u16 = 4;
    pub const SUPER: u16 = 8;
}

/// A key event in libghostty's terms.
#[derive(Debug, Clone, Copy)]
pub struct KeyInput<'a> {
    /// Physical key (`sys::GHOSTTY_KEY_*`).
    pub key: sys::GhosttyKey,
    pub action: KeyAction,
    pub mods: u16,
    /// Modifiers already used up to produce `text` (usually Shift).
    pub consumed_mods: u16,
    /// Text the key produced, without control characters.
    pub text: Option<&'a str>,
    /// The key's character with no modifiers held, or 0.
    pub unshifted: char,
}

/// Turns key events into the bytes the running program expects, following
/// the terminal's current modes (cursor keys, Kitty keyboard protocol, ...).
/// How the cursor is drawn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CursorShape {
    #[default]
    Block,
    Bar,
    Underline,
    /// The outline of a block.
    Hollow,
}

/// Scrollback position, in rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Scrollbar {
    pub total: u64,
    pub offset: u64,
    pub len: u64,
}

impl Scrollbar {
    /// Whether the viewport shows the live screen.
    pub fn at_bottom(&self) -> bool {
        self.offset + self.len >= self.total
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseAction {
    Press,
    Release,
    Motion,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
    WheelUp,
    WheelDown,
}

/// A mouse event in pane pixels (origin at the pane's top-left corner).
#[derive(Clone, Copy, Debug)]
pub struct MouseInput {
    pub action: MouseAction,
    pub button: Option<MouseButton>,
    pub mods: u16,
    pub x: f32,
    pub y: f32,
    /// Whether any button is held down (for drag reporting).
    pub any_pressed: bool,
}

/// Pane size, cell size and padding, in pixels.
#[derive(Clone, Copy, Debug)]
pub struct MouseGeometry {
    pub width: u32,
    pub height: u32,
    pub cell_width: u32,
    pub cell_height: u32,
    pub padding: u32,
}

/// Turns mouse events into the bytes a program asked for via mouse
/// tracking modes. Keeps the last reported cell to avoid duplicate motion.
pub struct MouseEncoder {
    enc: sys::GhosttyMouseEncoder,
    ev: sys::GhosttyMouseEvent,
}

impl MouseEncoder {
    pub fn new() -> Result<Self> {
        let mut enc: sys::GhosttyMouseEncoder = ptr::null_mut();
        check(unsafe { sys::ghostty_mouse_encoder_new(ptr::null(), &mut enc) })?;
        let mut ev: sys::GhosttyMouseEvent = ptr::null_mut();
        if let Err(e) = check(unsafe { sys::ghostty_mouse_event_new(ptr::null(), &mut ev) }) {
            unsafe { sys::ghostty_mouse_encoder_free(enc) };
            return Err(e);
        }
        let track = true;
        unsafe { sys::ghostty_mouse_encoder_set(enc, sys::GHOSTTY_MOUSE_ENCODER_OPT_TRACK_LAST_CELL, &track as *const bool as *const c_void) };
        Ok(MouseEncoder { enc, ev })
    }

    /// Append the encoding of `input` to `out`. Appends nothing when the
    /// program is not tracking this kind of event.
    pub fn encode(&mut self, term: &Terminal, geometry: MouseGeometry, input: &MouseInput, out: &mut Vec<u8>) -> Result<()> {
        let action = match input.action {
            MouseAction::Press => sys::GHOSTTY_MOUSE_ACTION_PRESS,
            MouseAction::Release => sys::GHOSTTY_MOUSE_ACTION_RELEASE,
            MouseAction::Motion => sys::GHOSTTY_MOUSE_ACTION_MOTION,
        };
        let size = sys::GhosttyMouseEncoderSize {
            size: std::mem::size_of::<sys::GhosttyMouseEncoderSize>(),
            screen_width: geometry.width,
            screen_height: geometry.height,
            cell_width: geometry.cell_width,
            cell_height: geometry.cell_height,
            padding_top: geometry.padding,
            padding_bottom: geometry.padding,
            padding_right: geometry.padding,
            padding_left: geometry.padding,
        };
        unsafe {
            check(sys::ghostty_mouse_encoder_set_from_terminal(self.enc, term.raw))?;
            check(sys::ghostty_mouse_encoder_set(self.enc, sys::GHOSTTY_MOUSE_ENCODER_OPT_SIZE, &size as *const _ as *const c_void))?;
            check(sys::ghostty_mouse_encoder_set(self.enc, sys::GHOSTTY_MOUSE_ENCODER_OPT_ANY_BUTTON_PRESSED, &input.any_pressed as *const bool as *const c_void))?;
            check(sys::ghostty_mouse_event_set_action(self.ev, action))?;
            match input.button {
                None => check(sys::ghostty_mouse_event_clear_button(self.ev))?,
                Some(b) => check(sys::ghostty_mouse_event_set_button(
                    self.ev,
                    match b {
                        MouseButton::Left => sys::GHOSTTY_MOUSE_BUTTON_LEFT,
                        MouseButton::Right => sys::GHOSTTY_MOUSE_BUTTON_RIGHT,
                        MouseButton::Middle => sys::GHOSTTY_MOUSE_BUTTON_MIDDLE,
                        MouseButton::WheelUp => sys::GHOSTTY_MOUSE_BUTTON_FOUR,
                        MouseButton::WheelDown => sys::GHOSTTY_MOUSE_BUTTON_FIVE,
                    },
                ))?,
            }
            check(sys::ghostty_mouse_event_set_mods(self.ev, input.mods as sys::GhosttyMods))?;
            check(sys::ghostty_mouse_event_set_position(self.ev, sys::GhosttyMousePosition { x: input.x, y: input.y }))?;
        }
        let mut buf = [0u8; 64];
        let mut written = 0usize;
        check(unsafe { sys::ghostty_mouse_encoder_encode(self.enc, self.ev, buf.as_mut_ptr(), buf.len(), &mut written) })?;
        out.extend_from_slice(&buf[..written.min(buf.len())]);
        Ok(())
    }
}

impl Drop for MouseEncoder {
    fn drop(&mut self) {
        unsafe {
            sys::ghostty_mouse_event_free(self.ev);
            sys::ghostty_mouse_encoder_free(self.enc);
        }
    }
}

pub struct KeyEncoder {
    enc: sys::GhosttyKeyEncoder,
    ev: sys::GhosttyKeyEvent,
}

impl KeyEncoder {
    pub fn new() -> Result<Self> {
        let mut enc: sys::GhosttyKeyEncoder = ptr::null_mut();
        check(unsafe { sys::ghostty_key_encoder_new(ptr::null(), &mut enc) })?;
        let mut ev: sys::GhosttyKeyEvent = ptr::null_mut();
        if let Err(e) = check(unsafe { sys::ghostty_key_event_new(ptr::null(), &mut ev) }) {
            unsafe { sys::ghostty_key_encoder_free(enc) };
            return Err(e);
        }
        Ok(KeyEncoder { enc, ev })
    }

    /// Append the encoding of `input` to `out`. Appends nothing if the key
    /// produces no bytes in the terminal's current modes.
    pub fn encode(&mut self, term: &Terminal, input: &KeyInput<'_>, out: &mut Vec<u8>) -> Result<()> {
        let result = self.encode_event(term, input, out);
        // The event keeps a pointer to the text, not a copy, and outlives
        // it: whatever happened, it must not be left holding it.
        unsafe { sys::ghostty_key_event_set_utf8(self.ev, sys::GhosttyString { ptr: ptr::null(), len: 0 }) };
        result
    }

    fn encode_event(&mut self, term: &Terminal, input: &KeyInput<'_>, out: &mut Vec<u8>) -> Result<()> {
        let action = match input.action {
            KeyAction::Press => sys::GHOSTTY_KEY_ACTION_PRESS,
            KeyAction::Repeat => sys::GHOSTTY_KEY_ACTION_REPEAT,
            KeyAction::Release => sys::GHOSTTY_KEY_ACTION_RELEASE,
        };
        let text = input.text.unwrap_or("");
        unsafe {
            check(sys::ghostty_key_encoder_set_from_terminal(self.enc, term.raw))?;
            check(sys::ghostty_key_event_set_action(self.ev, action))?;
            check(sys::ghostty_key_event_set_key(self.ev, input.key))?;
            check(sys::ghostty_key_event_set_mods(self.ev, input.mods as sys::GhosttyMods))?;
            check(sys::ghostty_key_event_set_consumed_mods(self.ev, input.consumed_mods as sys::GhosttyMods))?;
            check(sys::ghostty_key_event_set_composing(self.ev, false))?;
            check(sys::ghostty_key_event_set_utf8(self.ev, sys::GhosttyString { ptr: text.as_ptr(), len: text.len() }))?;
            check(sys::ghostty_key_event_set_unshifted_codepoint(self.ev, input.unshifted as u32))?;
        }
        let mut buf = [0u8; 128];
        let mut heap = Vec::new();
        let mut written = 0usize;
        let mut r = unsafe { sys::ghostty_key_encoder_encode(self.enc, self.ev, buf.as_mut_ptr(), buf.len(), &mut written) };
        if r == sys::GHOSTTY_OUT_OF_SPACE {
            heap.resize(written.max(1024), 0);
            r = unsafe { sys::ghostty_key_encoder_encode(self.enc, self.ev, heap.as_mut_ptr(), heap.len(), &mut written) };
            check(r)?;
            out.extend_from_slice(&heap[..written]);
            return Ok(());
        }
        check(r)?;
        out.extend_from_slice(&buf[..written]);
        Ok(())
    }
}

impl Drop for KeyEncoder {
    fn drop(&mut self) {
        unsafe {
            sys::ghostty_key_event_free(self.ev);
            sys::ghostty_key_encoder_free(self.enc);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_formats() {
        let mut t = Terminal::new(40, 5).unwrap();
        t.write(b"hello \x1b[31mred\x1b[0m\r\nsecond line");
        let text = t.plain_text().unwrap();
        assert_eq!(text, "hello red\nsecond line");
    }

    #[test]
    fn render_state_exposes_cells_and_colors() {
        let mut t = Terminal::new(20, 3).unwrap();
        t.write("a\x1b[38;2;10;20;30mb\x1b[48;2;1;2;3mç\x1b[0m".as_bytes());
        let mut rs = RenderState::new().unwrap();
        rs.update(&t).unwrap();
        assert_eq!(rs.size().unwrap(), (20, 3));
        assert_ne!(rs.dirty().unwrap(), Dirty::Clean);
        let mut seen = Vec::new();
        rs.for_each_cell(|c| {
            if !c.text.is_empty() {
                seen.push((c.x, c.y, c.text.to_string(), c.fg, c.bg));
            }
        })
        .unwrap();
        assert_eq!(seen.len(), 3);
        assert_eq!(seen[0], (0, 0, "a".into(), None, None));
        assert_eq!(seen[1].3, Some(Rgb { r: 10, g: 20, b: 30 }));
        assert_eq!(seen[2].2, "ç");
        assert_eq!(seen[2].4, Some(Rgb { r: 1, g: 2, b: 3 }));
    }

    #[test]
    fn an_underline_takes_its_colour_from_rgb_or_from_the_palette() {
        let mut t = Terminal::new(20, 3).unwrap();
        // The palette's 196 is pure red in the 6x6x6 cube.
        t.write(b"\x1b[4;58:5:196ma\x1b[58:2::1:2:3mb\x1b[59mc\x1b[0md");
        let mut rs = RenderState::new().unwrap();
        rs.update(&t).unwrap();
        let mut seen = Vec::new();
        rs.for_each_cell(|c| {
            if !c.text.is_empty() {
                seen.push((c.style.underline, c.style.underline_color));
            }
        })
        .unwrap();
        assert_eq!(seen, [(Underline::Single, Some(Rgb { r: 255, g: 0, b: 0 })), (Underline::Single, Some(Rgb { r: 1, g: 2, b: 3 })), (Underline::Single, None), (Underline::None, None)]);
    }

    #[test]
    fn history_is_kept_up_to_the_lines_asked_for() {
        let history = |limit: Option<usize>| {
            let mut t = Terminal::new(80, 24).unwrap();
            if let Some(lines) = limit {
                t.set_scrollback(lines);
            }
            for n in 0..20000 {
                t.write(format!("line {n} of some typical output here\r\n").as_bytes());
            }
            let sb = t.scrollbar().unwrap();
            (sb.total - sb.len, t)
        };
        assert!(history(None).0 < 2000, "left alone, little is kept");
        let (kept, mut t) = history(Some(5000));
        assert!((4000..=5000).contains(&kept), "the lines asked for, less what is left of a page: {kept}");
        assert!(t.plain_text().unwrap().contains("line 19999 "));
        // Lowering the limit drops the oldest lines at once.
        t.set_scrollback(100);
        let sb = t.scrollbar().unwrap();
        assert!(sb.total - sb.len < 2000, "{sb:?}");
        assert_eq!(history(Some(0)).0, 0, "none at all for 0");
        assert!(history(Some(1_000_000)).0 >= 19000, "everything while under the limit");
    }

    #[test]
    fn the_cursor_takes_the_default_shape_until_a_program_asks_for_one() {
        let mut t = Terminal::new(20, 4).unwrap();
        let mut frame = RenderState::new().unwrap();
        let mut look = |t: &Terminal| {
            frame.update(t).unwrap();
            frame.cursor_look().unwrap()
        };
        assert_eq!(look(&t), (CursorShape::Block, false));
        t.set_default_cursor(CursorShape::Bar, true);
        assert_eq!(look(&t), (CursorShape::Bar, true));
        t.write(b"\x1b[4 q"); // a steady underline, as an editor might ask
        assert_eq!(look(&t), (CursorShape::Underline, false));
        t.write(b"\x1b[0 q"); // and back to whatever the default is
        assert_eq!(look(&t), (CursorShape::Bar, true));
    }

    #[test]
    fn scrollback_moves_the_viewport() {
        let mut t = Terminal::new(20, 4).unwrap();
        for i in 0..30 {
            t.write(format!("line {i}\r\n").as_bytes());
        }
        let live = t.scrollbar().unwrap();
        assert!(live.at_bottom() && live.total > live.len, "{live:?}");
        t.scroll_rows(-5);
        let up = t.scrollbar().unwrap();
        assert_eq!(up.offset + 5, live.offset);
        assert!(!up.at_bottom());
        t.scroll_to_bottom();
        assert!(t.scrollbar().unwrap().at_bottom());
    }

    #[test]
    fn paste_is_bracketed_only_when_requested() {
        let mut t = Terminal::new(20, 4).unwrap();
        assert_eq!(t.encode_paste("a\nb"), b"a\rb");
        assert_eq!(t.encode_paste("x\x1b[31my"), b"x [31my", "escape is neutralised");
        t.write(b"\x1b[?2004h");
        assert!(t.dec_mode(2004));
        assert_eq!(t.encode_paste("hi"), b"\x1b[200~hi\x1b[201~");
    }

    #[test]
    fn mouse_is_reported_only_when_tracked() {
        let mut t = Terminal::new(80, 24).unwrap();
        let mut enc = MouseEncoder::new().unwrap();
        let geo = MouseGeometry { width: 800, height: 480, cell_width: 10, cell_height: 20, padding: 0 };
        let click = MouseInput { action: MouseAction::Press, button: Some(MouseButton::Left), mods: 0, x: 25.0, y: 45.0, any_pressed: true };
        let mut out = Vec::new();
        enc.encode(&t, geo, &click, &mut out).unwrap();
        assert!(out.is_empty() && !t.mouse_tracking());
        t.write(b"\x1b[?1000h\x1b[?1006h");
        assert!(t.mouse_tracking());
        enc.encode(&t, geo, &click, &mut out).unwrap();
        assert_eq!(out, b"\x1b[<0;3;3M", "SGR press at column 3, row 3");
        out.clear();
        let wheel = MouseInput { action: MouseAction::Press, button: Some(MouseButton::WheelUp), ..click };
        enc.encode(&t, geo, &wheel, &mut out).unwrap();
        assert_eq!(out, b"\x1b[<64;3;3M");
        assert!(!t.alt_screen());
        t.write(b"\x1b[?1049h");
        assert!(t.alt_screen());
    }

    #[test]
    fn gestures_select_and_copy_text() {
        let mut t = Terminal::new(40, 5).unwrap();
        t.write(b"hello brave world\r\nsecond line here");
        let geo = SelectGeometry { columns: 40, cell_width: 10, padding_left: 0, height: 100 };
        // A cell joins the selection by which side of it the pointer is on,
        // so presses land near a cell's left edge and drags end near its right.
        let point = |col: u16, row: u16, dx: f32| SelectPoint { col, row, x: col as f32 * 10.0 + dx, y: row as f32 * 20.0 + 10.0 };
        let at = |col: u16, row: u16| point(col, row, 2.0);
        assert!(!t.has_selection());

        // Drag across "brave".
        t.select_press(at(6, 0), 1_000_000_000);
        t.select_drag(point(10, 0, 8.0), geo, false);
        t.select_release(point(10, 0, 8.0));
        assert_eq!(t.selection_text().as_deref(), Some("brave"));

        // The render state reports the same columns as selected.
        let mut rs = RenderState::new().unwrap();
        rs.update(&t).unwrap();
        let mut selected = Vec::new();
        rs.for_each_cell(|c| {
            if c.selected {
                selected.push((c.x, c.y));
            }
        })
        .unwrap();
        assert_eq!(selected, (6..=10).map(|x| (x, 0)).collect::<Vec<_>>());

        // Double click selects a word, a later single click clears.
        t.select_press(at(8, 1), 5_000_000_000);
        t.select_release(at(8, 1));
        t.select_press(at(8, 1), 5_100_000_000);
        t.select_release(at(8, 1));
        assert_eq!(t.selection_text().as_deref(), Some("line"));
        t.select_press(at(1, 3), 9_000_000_000);
        t.select_release(at(1, 3));
        assert!(!t.has_selection());
    }

    #[test]
    fn the_view_goes_from_prompt_to_prompt() {
        // The marks as bash sends them, and as it does under ble.sh.
        for start in ["\x1b]133;A;redraw=last\x07", "\x1b]133;P;k=i\x07"] {
            let mut term = Terminal::new(20, 5).unwrap();
            term.set_scrollback(1000);
            let top = |term: &Terminal| term.scrollbar().unwrap().offset;
            // Without marks nothing moves.
            term.write(b"no marks yet\r\n");
            term.scroll_prompts(-1);
            assert_eq!(top(&term), 0);
            // Three commands of ten lines each: prompts at rows 1, 12 and 23, and a last one at 34.
            for n in 0..3 {
                term.write(format!("{start}$ \x1b]133;B\x07cmd{n}\r\n\x1b]133;C\x07").as_bytes());
                for line in 0..10 {
                    term.write(format!("output {line}\r\n").as_bytes());
                }
            }
            term.write(format!("{start}$ \x1b]133;B\x07").as_bytes());
            let live = top(&term);
            assert_eq!(live, 30, "{start:?}");
            term.scroll_prompts(-1);
            assert_eq!(top(&term), 23, "{start:?}");
            term.scroll_prompts(-1);
            assert_eq!(top(&term), 12);
            term.scroll_prompts(-5);
            assert_eq!(top(&term), 1, "no further than the oldest");
            term.scroll_prompts(1);
            assert_eq!(top(&term), 12);
            term.scroll_prompts(5);
            assert_eq!(top(&term), live, "no further than the live screen");
        }
    }

    #[test]
    fn title_follows_osc() {
        let mut t = Terminal::new(20, 2).unwrap();
        assert_eq!(t.title(), None);
        t.write(b"\x1b]2;build: ok\x07");
        assert_eq!(t.title().as_deref(), Some("build: ok"));
    }

    #[test]
    fn styles_are_reported() {
        let mut t = Terminal::new(20, 2).unwrap();
        t.write(b"\x1b[1;3mA\x1b[0;4:3mB\x1b[0;7;9mC\x1b[0mD");
        let mut rs = RenderState::new().unwrap();
        rs.update(&t).unwrap();
        let mut styles = Vec::new();
        rs.for_each_cell(|c| {
            if !c.text.is_empty() {
                styles.push(c.style);
            }
        })
        .unwrap();
        assert!(styles[0].bold && styles[0].italic);
        assert_eq!(styles[1].underline, Underline::Curly);
        assert!(styles[2].inverse && styles[2].strikethrough);
        assert_eq!(styles[3], CellStyle::default());
    }

    fn enc(term: &Terminal, key: sys::GhosttyKey, mods: u16, text: Option<&str>, unshifted: char) -> Vec<u8> {
        let mut e = KeyEncoder::new().unwrap();
        let mut out = Vec::new();
        let input = KeyInput { key, action: KeyAction::Press, mods, consumed_mods: 0, text, unshifted };
        e.encode(term, &input, &mut out).unwrap();
        out
    }

    #[test]
    fn the_key_event_lets_go_of_the_text_once_encoded() {
        let t = Terminal::new(20, 3).unwrap();
        let mut e = KeyEncoder::new().unwrap();
        let mut out = Vec::new();
        let text = String::from("a");
        e.encode(&t, &KeyInput { action: KeyAction::Press, key: sys::GHOSTTY_KEY_A, mods: 0, consumed_mods: 0, text: Some(&text), unshifted: 'a' }, &mut out).unwrap();
        drop(text);
        assert_eq!(out, b"a");
        assert_eq!(unsafe { sys::ghostty_key_event_get_utf8(e.ev) }.len, 0);
    }

    #[test]
    fn keys_follow_terminal_modes() {
        let mut t = Terminal::new(20, 2).unwrap();
        assert_eq!(enc(&t, sys::GHOSTTY_KEY_A, 0, Some("a"), 'a'), b"a");
        assert_eq!(enc(&t, sys::GHOSTTY_KEY_C, mods::CTRL, None, 'c'), b"\x03");
        assert_eq!(enc(&t, sys::GHOSTTY_KEY_ENTER, 0, None, '\0'), b"\r");
        assert_eq!(enc(&t, sys::GHOSTTY_KEY_ARROW_UP, 0, None, '\0'), b"\x1b[A");
        // Application cursor keys (DECCKM) change the arrow encoding.
        t.write(b"\x1b[?1h");
        assert_eq!(enc(&t, sys::GHOSTTY_KEY_ARROW_UP, 0, None, '\0'), b"\x1bOA");
        // Kitty keyboard protocol: Ctrl+C becomes a CSI u sequence.
        t.write(b"\x1b[?1l\x1b[>1u");
        assert_eq!(enc(&t, sys::GHOSTTY_KEY_C, mods::CTRL, None, 'c'), b"\x1b[99;5u");
    }

    #[test]
    fn vt_replay_reproduces_screen() {
        let mut a = Terminal::new(30, 4).unwrap();
        a.write(b"\x1b[1;32mgreen\x1b[0m plain\r\nline2");
        let replay = a.format(Format::Vt).unwrap();
        let mut b = Terminal::new(30, 4).unwrap();
        b.write(&replay);
        assert_eq!(a.plain_text().unwrap(), b.plain_text().unwrap());
    }

    #[test]
    fn the_shell_s_directory_is_read_from_what_it_reports() {
        let mut term = Terminal::new(20, 4).unwrap();
        assert_eq!(term.pwd(), None);
        term.write(b"\x1b]7;file://host/C:/Users/me/my%20work\x1b\\");
        assert_eq!(term.pwd().as_deref(), Some("file://host/C:/Users/me/my%20work"));
        assert_eq!(directory_of("file://host/C:/Users/me/my%20work").as_deref(), Some("C:/Users/me/my work"));
        assert_eq!(directory_of("file:///home/me/src").as_deref(), Some("/home/me/src"));
        assert_eq!(directory_of("file://host").as_deref(), None, "no path in it");
        assert_eq!(directory_of(r"C:\work\app").as_deref(), Some(r"C:\work\app"), "a plain path is taken as it is");
        assert_eq!(directory_of("/tmp/100%").as_deref(), Some("/tmp/100%"), "a stray % stays");
    }

    #[test]
    fn format_state_rebuilds_a_terminal_including_scrollback() {
        let mut a = Terminal::new(40, 6).unwrap();
        for n in 1..=30 {
            a.write(format!("line {n}\r\n").as_bytes());
        }
        a.write(b"\x1b[1;31mred\x1b[0m tail");
        let mut b = Terminal::new(40, 6).unwrap();
        b.write(&a.format_state().unwrap());
        assert_eq!(b.plain_text().unwrap(), a.plain_text().unwrap(), "same text, scrollback included");
        let (sa, sb) = (a.scrollbar().unwrap(), b.scrollbar().unwrap());
        assert_eq!((sb.total, sb.len), (sa.total, sa.len), "same amount of scrollback");
    }
}

#[cfg(test)]
mod rebuilt {
    use super::Terminal;

    #[test]
    fn a_rebuilt_terminal_goes_on_where_the_first_one_was() {
        // Full or not, with the last row empty, begun, or the cursor
        // elsewhere, and with lines that wrap, some of them just now.
        for (rows, text) in [(5, "0\r\n1\r\n2\r\n3\r\n4\r\n5\r\n6\r\n"), (5, "0\r\n1\r\n2\r\n3\r\n4\r\n5\r\n6"), (5, "0\r\n1\r\n"), (5, "0\r\n1\r\n2\r\n3\r\n4\r\n5\r\n\r\n\r\n"), (5, "0\r\n1\r\n2\r\n3\r\n4\r\n5\r\n\x1b[2;3H"), (5, "0\r\n1\r\n2\r\n3\r\n4\r\n5\x1b[J\x1b[3;1H\x1b[J"), (5, "\r\n\r\n"), (5, "a line of more than twenty letters\r\n\x1b[44mand another that wraps\x1b[0m\r\n\r\n"), (5, "twenty letters there"), (5, "0\r\n1\r\n2\r\n3\r\n4\r\ntwenty letters there")] {
            for more in ["next\r\nand next", "\x1b[Hup\x1b[5;1Hdown\r\n\r\nend"] {
                let mut first = Terminal::new(20, rows).unwrap();
                first.set_scrollback(1000);
                first.write(text.as_bytes());
                let mut second = Terminal::new(20, rows).unwrap();
                second.set_scrollback(1000);
                second.write(&first.format_state().unwrap());
                first.write(more.as_bytes());
                second.write(more.as_bytes());
                assert_eq!(second.plain_text().unwrap(), first.plain_text().unwrap(), "after {text:?} and {more:?}");
            }
        }
    }
}
