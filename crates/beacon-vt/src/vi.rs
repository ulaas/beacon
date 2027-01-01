//! The vi mode of a terminal: a cursor moved by keys through the screen
//! and its history, to select and to copy.
//!
//! The cursor and the other end of the selection stay with their text
//! while the program goes on writing, and while the terminal is resized.

use crate::{Terminal, sys};
use std::ffi::c_void;
use std::ptr;

/// A cell of the screen with its history: column, and row from the oldest.
pub type Place = (u16, u32);

/// A key, as far as the mode knows keys. Characters are those typed, so
/// they go by the keyboard's layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViKey {
    Char(char),
    Ctrl(char),
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    PageUp,
    PageDown,
    Enter,
    Escape,
}

/// The letters that do something in the mode together with Ctrl.
pub const CTRL_KEYS: &str = "udfbeyvc[";

/// What is to be done after a key, beyond what the mode did itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViAnswer {
    Stay,
    /// Copy what is selected, and leave the mode.
    Copy,
    Leave,
    /// Ask for words to search for.
    Find,
    /// Go to another match, towards older text or newer.
    Match { older: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViSelect {
    Characters,
    Lines,
    Block,
}

/// A place the library keeps with its text.
struct Tracked(sys::GhosttyTrackedGridRef);

impl Tracked {
    fn new(term: &Terminal, at: Place) -> Option<Self> {
        let mut raw: sys::GhosttyTrackedGridRef = ptr::null_mut();
        (unsafe { sys::ghostty_terminal_grid_ref_track(term.raw, screen_point(at), &mut raw) } == sys::GHOSTTY_SUCCESS).then_some(Tracked(raw))
    }

    /// Where it is now. None when its text is gone.
    fn place(&self) -> Option<Place> {
        let mut out = sys::GhosttyPointCoordinate { x: 0, y: 0 };
        (unsafe { sys::ghostty_tracked_grid_ref_point(self.0, sys::GHOSTTY_POINT_TAG_SCREEN, &mut out) } == sys::GHOSTTY_SUCCESS).then_some((out.x, out.y))
    }
}

impl Drop for Tracked {
    fn drop(&mut self) {
        // (Allowed after the terminal is gone, too.)
        unsafe { sys::ghostty_tracked_grid_ref_free(self.0) };
    }
}

fn screen_point(at: Place) -> sys::GhosttyPoint {
    let mut point: sys::GhosttyPoint = unsafe { std::mem::zeroed() };
    point.tag = sys::GHOSTTY_POINT_TAG_SCREEN;
    point.value.coordinate = sys::GhosttyPointCoordinate { x: at.0, y: at.1 };
    point
}

/// How many rows one line is followed over, each way.
const WRAPS_MOST: u32 = 500;

/// A line with the rows it wraps over: its characters and their cells.
struct Line {
    first: u32,
    last: u32,
    cells: Vec<(char, Place)>,
}

impl Line {
    /// The character at a cell, or the one that covers it.
    fn index(&self, at: Place) -> usize {
        self.cells.iter().rposition(|(_, (x, y))| (*y, *x) <= (at.1, at.0)).unwrap_or(0)
    }

    fn first_text(&self) -> Option<usize> {
        self.cells.iter().position(|(c, _)| *c != ' ')
    }

    fn last_text(&self) -> Option<usize> {
        self.cells.iter().rposition(|(c, _)| *c != ' ')
    }

    fn start(&self) -> Place {
        (0, self.first)
    }
}

/// The sort of character: words are made of one sort. `big`: anything
/// that is no blank.
fn sort(c: char, big: bool) -> u8 {
    match c {
        ' ' => 0,
        _ if big || c.is_alphanumeric() || c == '_' => 1,
        _ => 2,
    }
}

impl Terminal {
    fn screen_ref(&self, at: Place) -> Option<sys::GhosttyGridRef> {
        let mut r: sys::GhosttyGridRef = unsafe { std::mem::zeroed() };
        (unsafe { sys::ghostty_terminal_grid_ref(self.raw, screen_point(at), &mut r) } == sys::GHOSTTY_SUCCESS).then_some(r)
    }

    pub(crate) fn screen_place(&self, at: &sys::GhosttyGridRef) -> Option<Place> {
        let mut out = sys::GhosttyPointCoordinate { x: 0, y: 0 };
        (unsafe { sys::ghostty_terminal_point_from_grid_ref(self.raw, at, sys::GHOSTTY_POINT_TAG_SCREEN, &mut out) } == sys::GHOSTTY_SUCCESS).then_some((out.x, out.y))
    }

    fn columns(&self) -> u16 {
        let mut cols = 0u16;
        self.get(sys::GHOSTTY_TERMINAL_DATA_COLS, &mut cols);
        cols.max(1)
    }

    /// Rows in all, the first one in view, and how many are in view.
    fn rows_in_view(&self) -> (u32, u32, u32) {
        self.scrollbar().map_or((1, 0, 1), |bar| (bar.total.max(1) as u32, bar.offset as u32, bar.len.max(1) as u32))
    }

    /// Where the program's own cursor is.
    fn live_cursor(&self) -> Place {
        let (mut x, mut y, mut rows) = (0u16, 0u16, 0u16);
        self.get(sys::GHOSTTY_TERMINAL_DATA_CURSOR_X, &mut x);
        self.get(sys::GHOSTTY_TERMINAL_DATA_CURSOR_Y, &mut y);
        self.get(sys::GHOSTTY_TERMINAL_DATA_ROWS, &mut rows);
        (x, self.rows_in_view().0.saturating_sub(rows as u32) + y as u32)
    }

    fn wraps(&self, y: u32) -> bool {
        self.screen_ref((0, y)).is_some_and(|at| self.wraps_at(&at))
    }

    fn blank(&self, y: u32) -> bool {
        (0..self.columns()).all(|x| self.screen_ref((x, y)).is_none_or(|at| self.char_at(&at).is_none_or(|(c, _)| c == ' ')))
    }

    /// The last row there is something in, or that the program is at.
    fn last_row(&self) -> u32 {
        let (live, mut y) = (self.live_cursor().1, self.rows_in_view().0 - 1);
        while y > live && self.blank(y) {
            y -= 1;
        }
        y
    }

    /// The line a row belongs to.
    fn line(&self, y: u32) -> Line {
        let (mut first, mut last, total) = (y, y, self.rows_in_view().0);
        while first > 0 && y - first < WRAPS_MOST && self.wraps(first - 1) {
            first -= 1;
        }
        while last + 1 < total && last - y < WRAPS_MOST && self.wraps(last) {
            last += 1;
        }
        let places = (first..=last).flat_map(|y| (0..self.columns()).map(move |x| (x, y)));
        let cells = places.filter_map(|at| Some((self.screen_ref(at).map_or(Some((' ', false)), |r| self.char_at(&r))?.0, at))).collect();
        Line { first, last, cells }
    }

    fn select(&mut self, from: Place, to: Place, rectangle: bool) {
        let (Some(start), Some(end)) = (self.screen_ref(from), self.screen_ref(to)) else { return };
        let selection = sys::GhosttySelection { start, end, rectangle };
        unsafe { sys::ghostty_terminal_set(self.raw, sys::GHOSTTY_TERMINAL_OPT_SELECTION, &selection as *const _ as *const c_void) };
    }
}

/// The mode, for as long as it is on. To be used with one terminal only.
pub struct Vi {
    at: Option<Tracked>,
    /// The end of the selection that stays.
    anchor: Option<(Tracked, ViSelect)>,
    /// Whether the mode was begun on the alternate screen.
    alternate: bool,
    /// The number typed before a key, 0 for none.
    count: u32,
    /// The first of two keys, waiting for the second.
    pending: Option<char>,
    /// The last of `f`, `F`, `t` and `T`, and its character.
    sought: Option<(char, char)>,
    /// Whether the search goes towards older text.
    older: bool,
}

impl Vi {
    /// Begin where the program's cursor is, or at the foot of the view
    /// where that is out of sight.
    pub fn new(term: &Terminal) -> Self {
        let (_, top, len) = term.rows_in_view();
        let (x, y) = term.live_cursor();
        let at = if (top..top + len).contains(&y) { (x, y) } else { (0, top + len - 1) };
        Vi { at: Tracked::new(term, at), anchor: None, alternate: term.alt_screen(), count: 0, pending: None, sought: None, older: true }
    }

    /// Whether the screen the mode was begun on still shows.
    pub fn holds(&self, term: &Terminal) -> bool {
        self.alternate == term.alt_screen()
    }

    pub fn place(&self, term: &Terminal) -> Place {
        self.at.as_ref().and_then(Tracked::place).unwrap_or_else(|| term.live_cursor())
    }

    /// The cell of the view the cursor is at, if it is in sight.
    pub fn cell(&self, term: &Terminal) -> Option<(u16, u16)> {
        let ((x, y), (_, top, len)) = (self.place(term), term.rows_in_view());
        (top..top + len).contains(&y).then(|| (x, (y - top) as u16))
    }

    pub fn selecting(&self) -> Option<ViSelect> {
        self.anchor.as_ref().map(|(_, how)| *how)
    }

    /// What was typed of a command that is not complete.
    pub fn typed(&self) -> String {
        let count = if self.count > 0 { self.count.to_string() } else { String::new() };
        count + &self.pending.map(String::from).unwrap_or_default()
    }

    /// Which way the search goes.
    pub fn older(&self) -> bool {
        self.older
    }

    pub fn set_older(&mut self, older: bool) {
        self.older = older;
    }

    /// Let the terminal change, with the text in view staying where it is.
    pub fn hold(&self, term: &mut Terminal, change: impl FnOnce(&mut Terminal)) {
        let height = |term: &Terminal| self.at.as_ref().and_then(Tracked::place).map(|(_, y)| y as isize - term.rows_in_view().1 as isize);
        let before = height(term);
        change(term);
        if let (Some(before), Some(after)) = (before, height(term))
            && before != after
            && self.holds(term)
        {
            term.scroll_rows(after - before);
        }
    }

    /// Bring the cursor into view.
    pub fn follow(&self, term: &mut Terminal) {
        let (y, (_, top, len)) = (self.place(term).1, term.rows_in_view());
        if y < top {
            term.scroll_rows(-((top - y) as isize));
        } else if y >= top + len {
            term.scroll_rows((y + 1 - top - len) as isize);
        }
    }

    /// Put the cursor at a place, the selection's moving end with it.
    pub fn go(&mut self, term: &mut Terminal, (x, y): Place) {
        let (mut x, y) = (x.min(term.columns() - 1), y.min(term.last_row()));
        // A wide character is at its first cell.
        if x > 0 && term.screen_ref((x, y)).is_some_and(|at| term.char_at(&at).is_none()) {
            x -= 1;
        }
        self.at = Tracked::new(term, (x, y));
        self.follow(term);
        self.show(term);
    }

    /// The pointer was pressed at a cell of the view.
    pub fn click(&mut self, term: &mut Terminal, col: u16, row: u16) {
        self.anchor = None;
        let top = term.rows_in_view().1;
        self.go(term, (col, top + row as u32));
    }

    /// Select from the end that stays to the cursor.
    fn show(&self, term: &mut Terminal) {
        let Some((anchor, how)) = &self.anchor else { return };
        let Some(from) = anchor.place() else { return };
        let to = self.place(term);
        let (mut a, mut b) = if (from.1, from.0) <= (to.1, to.0) { (from, to) } else { (to, from) };
        match how {
            ViSelect::Block => return term.select(from, to, true),
            ViSelect::Lines => (a, b) = (term.line(a.1).start(), (term.columns() - 1, term.line(b.1).last)),
            ViSelect::Characters => {
                // (Both cells of a wide character.)
                if term.screen_ref(b).and_then(|at| term.char_at(&at)).is_some_and(|(_, wide)| wide) {
                    b.0 = (b.0 + 1).min(term.columns() - 1);
                }
            }
        }
        term.select(a, b, false);
    }

    fn select(&mut self, term: &mut Terminal, how: ViSelect) {
        if self.selecting() == Some(how) {
            self.anchor = None;
            return term.clear_selection();
        }
        self.anchor = match self.anchor.take() {
            Some((anchor, _)) => Some((anchor, how)),
            None => Tracked::new(term, self.place(term)).map(|at| (at, how)),
        };
        self.show(term);
    }

    /// A key was pressed.
    pub fn press(&mut self, term: &mut Terminal, key: ViKey) -> ViAnswer {
        // The view may have been moved away from the cursor since.
        let (_, top, len) = term.rows_in_view();
        let (x, mut y) = self.place(term);
        if !(top..top + len).contains(&y) && key != ViKey::Escape {
            y = y.clamp(top, top + len - 1);
            self.go(term, (x, y));
            (_, y) = self.place(term);
        }
        if let ViKey::Char(digit @ '0'..='9') = key
            && self.pending.is_none()
            && (digit != '0' || self.count > 0)
        {
            self.count = (self.count * 10 + digit as u32 - '0' as u32).min(9999);
            return ViAnswer::Stay;
        }
        let (typed, pending) = (std::mem::take(&mut self.count), self.pending.take());
        let count = typed.max(1);
        if let Some(first) = pending {
            if let ViKey::Char(second) = key {
                return self.press_second(term, first, second, count);
            }
            if key == ViKey::Escape {
                return ViAnswer::Stay;
            }
        }
        let half = (len / 2).max(1);
        let page = len.saturating_sub(2).max(1);
        match key {
            ViKey::Char('h') | ViKey::Left => self.go(term, sideways(term, (x, y), count, false)),
            ViKey::Char('l' | ' ') | ViKey::Right => self.go(term, sideways(term, (x, y), count, true)),
            ViKey::Char('k') | ViKey::Up => self.go(term, (x, y.saturating_sub(count))),
            ViKey::Char('j') | ViKey::Down => self.go(term, (x, y + count)),
            ViKey::Enter if term.has_selection() => return ViAnswer::Copy,
            ViKey::Enter => {
                let next = (y + count).min(term.last_row());
                let line = term.line(next);
                let at = line.cells.iter().find(|(c, at)| at.1 == next && *c != ' ').map_or((0, next), |(_, at)| *at);
                self.go(term, at);
            }
            ViKey::Char('0') | ViKey::Home => {
                let at = term.line(y).start();
                self.go(term, at);
            }
            ViKey::Char('^') => {
                let line = term.line(y);
                self.go(term, line.first_text().map_or(line.start(), |i| line.cells[i].1));
            }
            ViKey::Char('$') | ViKey::End => {
                let line = term.line((y + count - 1).min(term.last_row()));
                self.go(term, line.last_text().map_or(line.start(), |i| line.cells[i].1));
            }
            ViKey::Char(c @ ('w' | 'W' | 'b' | 'B' | 'e' | 'E')) => {
                let (big, mut at) = (c.is_ascii_uppercase(), (x, y));
                for _ in 0..count {
                    let next = match c.to_ascii_lowercase() {
                        'w' => word_after(term, at, big),
                        'b' => word_before(term, at, big),
                        _ => word_end(term, at, big),
                    };
                    if next == at {
                        break;
                    }
                    at = next;
                }
                self.go(term, at);
            }
            ViKey::Char('{') => {
                let mut to = y;
                for _ in 0..count {
                    while to > 0 && term.blank(to) {
                        to -= 1;
                    }
                    while to > 0 && !term.blank(to) {
                        to -= 1;
                    }
                }
                self.go(term, (0, to));
            }
            ViKey::Char('}') => {
                let (mut to, last) = (y, term.last_row());
                for _ in 0..count {
                    while to < last && term.blank(to) {
                        to += 1;
                    }
                    while to < last && !term.blank(to) {
                        to += 1;
                    }
                }
                self.go(term, (0, to));
            }
            ViKey::Char('G') => {
                let last = term.last_row();
                self.go(term, (0, last));
            }
            ViKey::Char('H') => self.go(term, (x, top + (count - 1).min(len - 1))),
            ViKey::Char('M') => self.go(term, (x, top + (len - 1) / 2)),
            ViKey::Char('L') => self.go(term, (x, top + (len - 1).saturating_sub(count - 1))),
            ViKey::Ctrl('u') => self.turn(term, -((half * count) as isize)),
            ViKey::Ctrl('d') => self.turn(term, (half * count) as isize),
            ViKey::Ctrl('b') | ViKey::PageUp => self.turn(term, -((page * count) as isize)),
            ViKey::Ctrl('f') | ViKey::PageDown => self.turn(term, (page * count) as isize),
            ViKey::Ctrl(way @ ('e' | 'y')) => {
                term.scroll_rows(if way == 'e' { count as isize } else { -(count as isize) });
                let top = term.rows_in_view().1;
                self.go(term, (x, y.clamp(top, top + len - 1)));
            }
            ViKey::Char(first @ ('g' | 'z' | 'f' | 'F' | 't' | 'T')) => {
                (self.pending, self.count) = (Some(first), typed);
            }
            ViKey::Char(way @ (';' | ',')) => {
                if let Some((how, c)) = self.sought {
                    let turned = if how.is_ascii_lowercase() { how.to_ascii_uppercase() } else { how.to_ascii_lowercase() };
                    self.seek(term, if way == ';' { how } else { turned }, c, count, true);
                }
            }
            ViKey::Char('v') => self.select(term, ViSelect::Characters),
            ViKey::Char('V') => self.select(term, ViSelect::Lines),
            ViKey::Ctrl('v') => self.select(term, ViSelect::Block),
            ViKey::Char('o') => {
                if let Some((anchor, _)) = &mut self.anchor
                    && let (Some(at), Some(to)) = (&mut self.at, anchor.place())
                {
                    std::mem::swap(at, anchor);
                    self.go(term, to);
                }
            }
            ViKey::Char('y') if term.has_selection() => return ViAnswer::Copy,
            ViKey::Char('y') => (self.pending, self.count) = (Some('y'), typed),
            ViKey::Char('Y') => return self.copy_lines(term, count),
            ViKey::Char(way @ ('/' | '?')) => {
                self.older = way == '?';
                return ViAnswer::Find;
            }
            ViKey::Char('n') => return ViAnswer::Match { older: self.older },
            ViKey::Char('N') => return ViAnswer::Match { older: !self.older },
            ViKey::Ctrl('c') if term.has_selection() => return ViAnswer::Copy,
            ViKey::Escape | ViKey::Ctrl('[') if typed > 0 => {}
            ViKey::Escape | ViKey::Ctrl('[') if term.has_selection() => {
                self.anchor = None;
                term.clear_selection();
            }
            ViKey::Escape | ViKey::Ctrl('[' | 'c') | ViKey::Char('q' | 'i') => return ViAnswer::Leave,
            ViKey::Char(_) | ViKey::Ctrl(_) => {}
        }
        ViAnswer::Stay
    }

    /// The second key of two.
    fn press_second(&mut self, term: &mut Terminal, first: char, second: char, count: u32) -> ViAnswer {
        let (_, top, len) = term.rows_in_view();
        let (_, y) = self.place(term);
        match (first, second) {
            ('g', 'g') => self.go(term, (0, 0)),
            ('z', 't' | 'z' | 'b') => {
                let above = match second {
                    't' => 0,
                    'z' => len / 2,
                    _ => len - 1,
                };
                term.scroll_rows(y as isize - above as isize - top as isize);
            }
            ('y', 'y') => return self.copy_lines(term, count),
            ('f' | 'F' | 't' | 'T', c) => {
                self.sought = Some((first, c));
                self.seek(term, first, c, count, false);
            }
            _ => {}
        }
        ViAnswer::Stay
    }

    fn copy_lines(&mut self, term: &mut Terminal, count: u32) -> ViAnswer {
        let (x, y) = self.place(term);
        self.anchor = Tracked::new(term, (x, y)).map(|at| (at, ViSelect::Lines));
        self.go(term, (x, y + count - 1));
        ViAnswer::Copy
    }

    /// Move the view and the cursor with it.
    fn turn(&mut self, term: &mut Terminal, rows: isize) {
        let (x, y) = self.place(term);
        term.scroll_rows(rows);
        self.go(term, (x, (y as isize + rows).max(0) as u32));
    }

    /// Go to a character of the line, or beside it (`t`, `T`). `again`:
    /// one right beside the cursor is passed by.
    fn seek(&mut self, term: &mut Terminal, how: char, c: char, count: u32, again: bool) {
        let at = self.place(term);
        let line = term.line(at.1);
        let (here, beside) = (line.index(at), matches!(how, 't' | 'T'));
        let skip = usize::from(beside && again);
        let nth = count as usize - 1;
        let found = if how.is_ascii_lowercase() {
            let from = here + 1 + skip;
            (from..line.cells.len()).filter(|i| line.cells[*i].0 == c).nth(nth).map(|i| if beside { i - 1 } else { i })
        } else {
            (0..here.saturating_sub(skip)).rev().filter(|i| line.cells[*i].0 == c).nth(nth).map(|i| if beside { i + 1 } else { i })
        };
        if let Some(i) = found {
            self.go(term, line.cells[i].1);
        }
    }
}

/// So many characters to the side, over the rows a line wraps across.
fn sideways(term: &Terminal, at: Place, count: u32, right: bool) -> Place {
    let line = term.line(at.1);
    let (here, count) = (line.index(at), count as usize);
    let to = if right { (here + count).min(line.cells.len().saturating_sub(1)) } else { here.saturating_sub(count) };
    line.cells.get(to).map_or(at, |(_, at)| *at)
}

/// The start of the next word. A blank line counts as one.
fn word_after(term: &Terminal, at: Place, big: bool) -> Place {
    let (mut line, last) = (term.line(at.1), term.last_row());
    let (mut i, len) = (line.index(at), line.cells.len());
    let here = line.cells.get(i).map_or(0, |(c, _)| sort(*c, big));
    while i < len && here != 0 && sort(line.cells[i].0, big) == here {
        i += 1;
    }
    while i < len && line.cells[i].0 == ' ' {
        i += 1;
    }
    if i < len {
        return line.cells[i].1;
    }
    if line.last >= last {
        return line.last_text().map_or(at, |i| line.cells[i].1);
    }
    line = term.line(line.last + 1);
    line.first_text().map_or(line.start(), |i| line.cells[i].1)
}

/// The start of this word, or of the one before.
fn word_before(term: &Terminal, at: Place, big: bool) -> Place {
    let mut line = term.line(at.1);
    let mut end = line.index(at);
    loop {
        if let Some(mut i) = line.cells[..end.min(line.cells.len())].iter().rposition(|(c, _)| *c != ' ') {
            let here = sort(line.cells[i].0, big);
            while i > 0 && sort(line.cells[i - 1].0, big) == here {
                i -= 1;
            }
            return line.cells[i].1;
        }
        if line.first == 0 {
            return (0, 0);
        }
        line = term.line(line.first - 1);
        if line.last_text().is_none() {
            return line.start();
        }
        end = line.cells.len();
    }
}

/// The end of this word, or of the next one.
fn word_end(term: &Terminal, at: Place, big: bool) -> Place {
    let (mut line, last) = (term.line(at.1), term.last_row());
    let mut from = line.index(at) + 1;
    loop {
        if let Some(mut i) = (from..line.cells.len()).find(|i| line.cells[*i].0 != ' ') {
            let here = sort(line.cells[i].0, big);
            while i + 1 < line.cells.len() && sort(line.cells[i + 1].0, big) == here {
                i += 1;
            }
            return line.cells[i].1;
        }
        if line.last >= last {
            return at;
        }
        (line, from) = (term.line(line.last + 1), 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Search;
    use std::time::Duration;

    fn term(cols: u16, rows: u16, text: &str) -> Terminal {
        let mut term = Terminal::new(cols, rows).unwrap();
        term.set_scrollback(1000);
        term.write(text.replace('\n', "\r\n").as_bytes());
        term
    }

    fn keys(vi: &mut Vi, term: &mut Terminal, keys: &str) -> ViAnswer {
        keys.chars().fold(ViAnswer::Stay, |_, c| vi.press(term, ViKey::Char(c)))
    }

    #[test]
    fn the_cursor_goes_by_words_lines_and_characters() {
        let mut t = term(40, 6, "let x_1 = foo(bar);\n\n  second line here\nlast");
        let mut vi = Vi::new(&t);
        assert_eq!(vi.place(&t), (4, 3), "where the program's cursor is");
        let steps = [
            ("gg", (0, 0)),
            ("w", (4, 0)),
            ("w", (8, 0)),
            ("2w", (13, 0)),
            ("e", (16, 0)),
            ("b", (14, 0)),
            ("0", (0, 0)),
            ("3W", (10, 0)),
            ("E", (18, 0)),
            ("w", (0, 1)),
            ("w", (2, 2)),
            ("b", (0, 1)),
            ("b", (17, 0)),
            ("j$", (0, 1)),
            ("j$", (17, 2)),
            ("^", (2, 2)),
            ("fe", (3, 2)),
            (";", (12, 2)),
            (",", (3, 2)),
            ("te", (11, 2)),
            (";", (14, 2)),
            ("Fs", (2, 2)),
            ("10l", (12, 2)),
            ("h", (11, 2)),
            ("G", (0, 3)),
            ("j", (0, 3)),
            ("5w", (3, 3)),
            ("{", (0, 1)),
            ("{", (0, 0)),
            ("}", (0, 1)),
            ("}", (0, 3)),
            ("H", (0, 0)),
        ];
        for (typed, at) in steps {
            keys(&mut vi, &mut t, typed);
            assert_eq!(vi.place(&t), at, "after {typed}");
        }
        // A command is given up with Escape, and the mode stays.
        keys(&mut vi, &mut t, "12");
        assert_eq!(vi.typed(), "12");
        assert_eq!(vi.press(&mut t, ViKey::Escape), ViAnswer::Stay);
        keys(&mut vi, &mut t, "f");
        assert_eq!(vi.press(&mut t, ViKey::Escape), ViAnswer::Stay);
        assert_eq!(vi.press(&mut t, ViKey::Escape), ViAnswer::Leave);
    }

    #[test]
    fn what_is_selected_is_copied_by_characters_lines_and_blocks() {
        let mut t = term(20, 6, "one two\nthree four\nfive six");
        let mut vi = Vi::new(&t);
        keys(&mut vi, &mut t, "ggwvj");
        assert_eq!(t.selection_text().as_deref(), Some("two\nthree"));
        // The ends change places: the other one moves now.
        keys(&mut vi, &mut t, "o0");
        assert_eq!(t.selection_text().as_deref(), Some("one two\nthree"));
        keys(&mut vi, &mut t, "V");
        assert_eq!(t.selection_text().unwrap().trim_end(), "one two\nthree four");
        assert_eq!(vi.press(&mut t, ViKey::Ctrl('v')), ViAnswer::Stay);
        assert_eq!(vi.selecting(), Some(ViSelect::Block));
        assert_eq!(t.selection_text().as_deref(), Some("one t\nthree"));
        assert_eq!(keys(&mut vi, &mut t, "y"), ViAnswer::Copy);
        assert_eq!(vi.press(&mut t, ViKey::Escape), ViAnswer::Stay);
        assert!(!t.has_selection() && vi.selecting().is_none());
        assert_eq!(keys(&mut vi, &mut t, "G2kyy"), ViAnswer::Copy);
        assert_eq!(t.selection_text().unwrap().trim_end(), "one two");
        vi.press(&mut t, ViKey::Escape);
        assert_eq!(keys(&mut vi, &mut t, "2Y"), ViAnswer::Copy);
        assert_eq!(t.selection_text().unwrap().trim_end(), "one two\nthree four");
    }

    #[test]
    fn wrapped_lines_are_one_and_wide_characters_whole() {
        let mut t = term(10, 6, "0123456789abcdef 東京 x\nend");
        let mut vi = Vi::new(&t);
        keys(&mut vi, &mut t, "gg$");
        assert_eq!(vi.place(&t), (3, 2));
        keys(&mut vi, &mut t, "b");
        assert_eq!(vi.place(&t), (7, 1), "on the first of the two cells");
        keys(&mut vi, &mut t, "vl");
        assert_eq!(t.selection_text().as_deref(), Some("東京"));
        keys(&mut vi, &mut t, "V");
        assert_eq!(t.selection_text().unwrap().trim_end(), "0123456789abcdef 東京 x");
        keys(&mut vi, &mut t, "V0");
        assert_eq!(vi.place(&t), (0, 0));
        keys(&mut vi, &mut t, "10l");
        assert_eq!(vi.place(&t), (0, 1));
    }

    #[test]
    fn the_view_follows_the_cursor_and_stands_still_for_output() {
        let text: String = (0..50).map(|i| format!("line {i}\n")).collect();
        let mut t = term(20, 5, &text);
        let mut vi = Vi::new(&t);
        keys(&mut vi, &mut t, "gg");
        assert_eq!((vi.cell(&t), t.scrollbar().unwrap().offset), (Some((0, 0)), 0));
        vi.press(&mut t, ViKey::Ctrl('d'));
        vi.press(&mut t, ViKey::Ctrl('f'));
        assert_eq!((vi.place(&t), t.scrollbar().unwrap().offset), ((0, 5), 5));
        keys(&mut vi, &mut t, "zb");
        assert_eq!(t.scrollbar().unwrap().offset, 1);
        // Scrolled away by other means, it goes on from what is in view.
        t.scroll_rows(20);
        assert_eq!(vi.cell(&t), None);
        keys(&mut vi, &mut t, "l");
        assert_eq!(vi.cell(&t), Some((1, 0)));

        // At the live screen, with more coming than there is room for.
        keys(&mut vi, &mut t, "GkV");
        let (cell, chosen) = (vi.cell(&t), t.selection_text());
        assert_eq!(chosen.as_deref().map(str::trim_end), Some("line 49"));
        for i in 50..3000 {
            vi.hold(&mut t, |t| t.write(format!("line {i}\r\n").as_bytes()));
            if i == 60 {
                assert_eq!(vi.cell(&t), cell, "its text stands still");
                assert_eq!(t.selection_text(), chosen);
            }
        }
        // Its text is gone by now: it goes on with what there is.
        keys(&mut vi, &mut t, "k");
        assert!(vi.cell(&t).is_some());
        // Another screen is none of the mode's.
        assert!(vi.holds(&t));
        t.write(b"\x1b[?1049h");
        assert!(!vi.holds(&t));
    }

    #[test]
    fn the_match_beside_the_cursor_is_gone_to() {
        let text: String = (0..30).map(|i| format!("{i} {}\n", if i % 10 == 5 { "error" } else { "fine" })).collect();
        let mut t = term(20, 5, &text);
        let mut search = Search::new(&t).unwrap();
        search.set_needle("error");
        assert_eq!(search.beside(&t, (0, 0), true), None, "nothing is found yet");
        while !search.advance(Duration::from_millis(50)) {}
        let mut vi = Vi::new(&t);
        let mut go = |vi: &mut Vi, t: &mut Terminal, older| {
            let to = search.beside(t, vi.place(t), older).unwrap();
            vi.go(t, to);
            to.1
        };
        assert_eq!([go(&mut vi, &mut t, true), go(&mut vi, &mut t, true), go(&mut vi, &mut t, true)], [25, 15, 5]);
        assert_eq!(go(&mut vi, &mut t, true), 25, "round again from the newest");
        assert_eq!(go(&mut vi, &mut t, false), 5);
        // From wherever the cursor is, not from the match gone to last.
        keys(&mut vi, &mut t, "G");
        assert_eq!(go(&mut vi, &mut t, true), 25);
        keys(&mut vi, &mut t, "gg");
        assert_eq!(go(&mut vi, &mut t, false), 5);
        assert_eq!(vi.cell(&t).map(|(x, _)| x), Some(2));
    }
}
