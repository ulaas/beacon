//! Finding things in a terminal: a search through the screen and its
//! history, and the link under a cell.

use crate::{Error, Result, Terminal, sys, vi::Place};
use std::ffi::c_void;
use std::ptr;
use std::time::{Duration, Instant};

/// A run of cells in one row of the viewport, both ends included.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub row: u16,
    pub start: u16,
    pub end: u16,
}

/// A search for a string through a terminal's screen and history.
/// Letters of the English alphabet match in either case.
///
/// It must only be used with the terminal it was made for.
pub struct Search {
    raw: sys::GhosttySearch,
}

impl Search {
    pub fn new(term: &Terminal) -> Result<Self> {
        let mut raw: sys::GhosttySearch = ptr::null_mut();
        let code = unsafe { sys::ghostty_search_new(ptr::null(), &mut raw, term.raw) };
        if code != sys::GHOSTTY_SUCCESS { Err(Error(code)) } else { Ok(Search { raw }) }
    }

    /// What to look for; empty for nothing. A new string starts over.
    pub fn set_needle(&mut self, needle: &str) {
        let value = sys::GhosttyString { ptr: needle.as_ptr(), len: needle.len() };
        unsafe { sys::ghostty_search_set(self.raw, sys::GHOSTTY_SEARCH_OPT_NEEDLE, &value as *const _ as *const c_void) };
    }

    /// Look at what the terminal has now and search on for up to
    /// `budget`. Returns whether the search has seen everything; when
    /// not, call again. Call it again too after the terminal changes.
    pub fn advance(&mut self, budget: Duration) -> bool {
        let until = Instant::now() + budget;
        loop {
            unsafe { sys::ghostty_search_feed(self.raw) };
            let mut status = sys::GHOSTTY_SEARCH_STATUS_RUNNING;
            while status == sys::GHOSTTY_SEARCH_STATUS_RUNNING {
                if unsafe { sys::ghostty_search_tick(self.raw, &mut status) } != sys::GHOSTTY_SUCCESS {
                    return true;
                }
                if Instant::now() >= until {
                    return status == sys::GHOSTTY_SEARCH_STATUS_COMPLETE;
                }
            }
            if status == sys::GHOSTTY_SEARCH_STATUS_COMPLETE {
                return true;
            }
        }
    }

    fn get<T>(&self, what: sys::GhosttySearchData, out: &mut T) -> bool {
        unsafe { sys::ghostty_search_get(self.raw, what, out as *mut T as *mut c_void) == sys::GHOSTTY_SUCCESS }
    }

    /// How many matches have been found so far.
    pub fn total(&self) -> usize {
        let mut n = 0usize;
        self.get(sys::GHOSTTY_SEARCH_DATA_TOTAL_MATCHES, &mut n);
        n
    }

    /// Which match is selected, counting from the newest as 0.
    pub fn selected(&self) -> Option<usize> {
        let mut n = 0usize;
        self.get(sys::GHOSTTY_SEARCH_DATA_SELECTED_INDEX, &mut n).then_some(n)
    }

    /// Select the next match towards older text, wrapping at the oldest,
    /// and bring it into view. False when there are no matches.
    pub fn older(&mut self) -> bool {
        unsafe { sys::ghostty_search_select_next(self.raw) == sys::GHOSTTY_SUCCESS }
    }

    /// As [`Search::older`], towards newer text.
    pub fn newer(&mut self) -> bool {
        unsafe { sys::ghostty_search_select_prev(self.raw) == sys::GHOSTTY_SUCCESS }
    }

    /// Where the selected match starts, in the screen with its history.
    fn selected_place(&self, term: &Terminal) -> Option<Place> {
        let mut selected = sys::GhosttySelection::default();
        if !self.get(sys::GHOSTTY_SEARCH_DATA_SELECTED_MATCH, &mut selected) {
            return None;
        }
        let (a, b) = (term.screen_place(&selected.start)?, term.screen_place(&selected.end)?);
        Some(if (a.1, a.0) <= (b.1, b.0) { a } else { b })
    }

    /// Select the match nearest to a place towards older text, or newer,
    /// of those found so far, and bring it into view; from the other end
    /// where there is none that way. Returns where it starts.
    pub fn beside(&mut self, term: &Terminal, from: Place, older: bool) -> Option<Place> {
        let total = self.total();
        if total == 0 || (self.selected().is_none() && !self.older()) {
            return None;
        }
        let order = |(x, y): Place| (y, x);
        // (Counted from the newest. Past the last one it would go round.)
        let mut index = self.selected()?;
        let mut at = self.selected_place(term)?;
        if older {
            while index > 0 && order(at) < order(from) {
                self.newer();
                (index, at) = (self.selected()?, self.selected_place(term)?);
            }
            while index + 1 < total && order(at) >= order(from) {
                self.older();
                (index, at) = (self.selected()?, self.selected_place(term)?);
            }
            if order(at) >= order(from) {
                self.older();
            }
        } else {
            while index + 1 < total && order(at) > order(from) {
                self.older();
                (index, at) = (self.selected()?, self.selected_place(term)?);
            }
            while index > 0 && order(at) <= order(from) {
                self.newer();
                (index, at) = (self.selected()?, self.selected_place(term)?);
            }
            if order(at) <= order(from) {
                self.newer();
            }
        }
        self.selected_place(term)
    }

    /// The matches showing in the viewport, as runs of cells, and those
    /// of them that belong to the selected match. Call after
    /// [`Search::advance`], before the terminal changes again.
    pub fn spans(&self, term: &Terminal, cols: u16, rows: u16) -> (Vec<Span>, Vec<Span>) {
        let mut all = Vec::new();
        let mut buffer = sys::GhosttySelectionBuffer { ptr: ptr::null_mut(), cap: 0, len: 0 };
        self.get(sys::GHOSTTY_SEARCH_DATA_VIEWPORT_MATCHES, &mut buffer);
        let mut matches = vec![sys::GhosttySelection::default(); buffer.len];
        if !matches.is_empty() {
            buffer = sys::GhosttySelectionBuffer { ptr: matches.as_mut_ptr(), cap: matches.len(), len: 0 };
            if self.get(sys::GHOSTTY_SEARCH_DATA_VIEWPORT_MATCHES, &mut buffer) {
                for m in &matches[..buffer.len.min(matches.len())] {
                    term.selection_spans(m, cols, rows, &mut all);
                }
            }
        }
        let mut chosen = Vec::new();
        let mut selected = sys::GhosttySelection::default();
        if self.get(sys::GHOSTTY_SEARCH_DATA_SELECTED_MATCH, &mut selected) {
            term.selection_spans(&selected, cols, rows, &mut chosen);
        }
        (all, chosen)
    }
}

impl Drop for Search {
    fn drop(&mut self) {
        unsafe { sys::ghostty_search_free(self.raw) };
    }
}

/// A link in the viewport: where it leads and the cells it covers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub uri: String,
    pub spans: Vec<Span>,
}

impl Terminal {
    fn viewport_point(&self, at: &sys::GhosttyGridRef) -> Option<(u16, u16)> {
        let mut out = sys::GhosttyPointCoordinate { x: 0, y: 0 };
        (unsafe { sys::ghostty_terminal_point_from_grid_ref(self.raw, at, sys::GHOSTTY_POINT_TAG_VIEWPORT, &mut out) } == sys::GHOSTTY_SUCCESS).then_some((out.x, out.y as u16))
    }

    /// The part of a run of text that shows in the viewport, row by row.
    fn selection_spans(&self, sel: &sys::GhosttySelection, cols: u16, rows: u16, out: &mut Vec<Span>) {
        if cols == 0 || rows == 0 {
            return;
        }
        // An end outside the viewport is above it or below it; which,
        // the other end tells: a match is short next to the screen.
        let (a, b) = (self.viewport_point(&sel.start), self.viewport_point(&sel.end));
        let (mut a, mut b) = match (a, b) {
            (Some(a), Some(b)) => (a, b),
            (Some(a), None) if a.1 >= rows / 2 => (a, (cols - 1, rows - 1)),
            (Some(a), None) => ((0, 0), a),
            (None, Some(b)) if b.1 >= rows / 2 => (b, (cols - 1, rows - 1)),
            (None, Some(b)) => ((0, 0), b),
            (None, None) => return,
        };
        if (a.1, a.0) > (b.1, b.0) {
            std::mem::swap(&mut a, &mut b);
        }
        for row in a.1..=b.1.min(rows - 1) {
            let start = if row == a.1 { a.0 } else { 0 };
            let end = if row == b.1 { b.0 } else { cols - 1 };
            out.push(Span { row, start, end: end.min(cols - 1) });
        }
    }

    /// The first character of the cell at a place in the viewport, a
    /// space for an empty cell, and whether it is two cells wide. None
    /// for a cell that only keeps the place of a wide character beside
    /// it: it holds no text of its own.
    fn cell_char(&self, x: u16, y: u16) -> Option<(char, bool)> {
        self.viewport_ref(x, y).map_or(Some((' ', false)), |at| self.char_at(&at))
    }

    pub(crate) fn char_at(&self, at: &sys::GhosttyGridRef) -> Option<(char, bool)> {
        let (mut cell, mut wide): (sys::GhosttyCell, sys::GhosttyCellWide) = (0, sys::GHOSTTY_CELL_WIDE_NARROW);
        // SAFETY: both are written as the types they are read as here.
        unsafe {
            if sys::ghostty_grid_ref_cell(at, &mut cell) == sys::GHOSTTY_SUCCESS {
                sys::ghostty_cell_get(cell, sys::GHOSTTY_CELL_DATA_WIDE, &mut wide as *mut _ as *mut c_void);
            }
        }
        if wide == sys::GHOSTTY_CELL_WIDE_SPACER_TAIL || wide == sys::GHOSTTY_CELL_WIDE_SPACER_HEAD {
            return None;
        }
        let (mut buf, mut n) = ([0u32; 8], 0usize);
        unsafe { sys::ghostty_grid_ref_graphemes(at, buf.as_mut_ptr(), buf.len(), &mut n) };
        let c = if n == 0 { ' ' } else { char::from_u32(buf[0]).filter(|c| !c.is_control()).unwrap_or(' ') };
        Some((c, wide == sys::GHOSTTY_CELL_WIDE_WIDE))
    }

    /// Where the cell's link leads, for a link a program marked as one.
    fn marked_link(&self, x: u16, y: u16) -> Option<String> {
        let at = self.viewport_ref(x, y)?;
        let mut len = 0usize;
        if unsafe { sys::ghostty_grid_ref_hyperlink_uri(&at, ptr::null_mut(), 0, &mut len) } != sys::GHOSTTY_OUT_OF_SPACE || len == 0 {
            return None;
        }
        let mut uri = vec![0u8; len];
        (unsafe { sys::ghostty_grid_ref_hyperlink_uri(&at, uri.as_mut_ptr(), uri.len(), &mut len) } == sys::GHOSTTY_SUCCESS).then(|| String::from_utf8_lossy(&uri[..len.min(uri.len())]).into_owned())
    }

    /// Whether the line of row `y` of the viewport goes on in the next row.
    fn row_wraps(&self, y: u16) -> bool {
        self.viewport_ref(0, y).is_some_and(|at| self.wraps_at(&at))
    }

    pub(crate) fn wraps_at(&self, at: &sys::GhosttyGridRef) -> bool {
        let (mut row, mut wraps): (sys::GhosttyRow, bool) = (0, false);
        unsafe {
            sys::ghostty_grid_ref_row(at, &mut row) == sys::GHOSTTY_SUCCESS && sys::ghostty_row_get(row, sys::GHOSTTY_ROW_DATA_WRAP, &mut wraps as *mut bool as *mut c_void) == sys::GHOSTTY_SUCCESS && wraps
        }
    }

    /// The link at a cell of the viewport, `cols` wide and `rows` high:
    /// one a program marked (OSC 8), or an address written out in the
    /// text, which may run over wrapped rows.
    pub fn link_at(&self, x: u16, y: u16, cols: u16, rows: u16) -> Option<Link> {
        if x >= cols || y >= rows {
            return None;
        }
        if let Some(uri) = self.marked_link(x, y) {
            // The cells around it in the row that lead to the same place.
            let same = |x: u16| self.marked_link(x, y).as_deref() == Some(uri.as_str());
            let (mut start, mut end) = (x, x);
            while start > 0 && same(start - 1) {
                start -= 1;
            }
            while end + 1 < cols && same(end + 1) {
                end += 1;
            }
            return Some(Link { uri, spans: vec![Span { row: y, start, end }] });
        }
        // The whole line the cell is in, over the rows it wraps across.
        let (mut first, mut last) = (y, y);
        while first > 0 && self.row_wraps(first - 1) {
            first -= 1;
        }
        while last + 1 < rows && self.row_wraps(last) {
            last += 1;
        }
        // Its characters, and for each the cell it is in and the last cell
        // it covers: a wide one takes two cells, and the second has no
        // character, so cells and characters do not count alike.
        let (mut line, mut places) = (Vec::new(), Vec::new());
        for (col, row) in (first..=last).flat_map(|row| (0..cols).map(move |col| (col, row))) {
            if let Some((c, wide)) = self.cell_char(col, row) {
                line.push(c);
                places.push((col, row, if wide { (col + 1).min(cols - 1) } else { col }));
            }
        }
        // The character at the cell, or the one whose second cell it is.
        let at = places.iter().rposition(|&(col, row, _)| (row, col) <= (y, x))?;
        let (from, to) = address_around(&line, at)?;
        let (a, b) = ((places[from].0, places[from].1), (places[to - 1].2, places[to - 1].1));
        let spans = (a.1..=b.1).map(|row| Span { row, start: if row == a.1 { a.0 } else { 0 }, end: if row == b.1 { b.0 } else { cols - 1 } }).collect();
        Some(Link { uri: line[from..to].iter().collect(), spans })
    }
}

/// The kinds of address recognised in plain text.
const SCHEMES: [&str; 4] = ["https://", "http://", "ftp://", "mailto:"];

/// The address in `line` that covers the character at `at`: where it
/// starts and where it ends (exclusive).
pub fn address_around(line: &[char], at: usize) -> Option<(usize, usize)> {
    let starts_with = |i: usize, scheme: &str| scheme.chars().enumerate().all(|(k, c)| line.get(i + k).is_some_and(|l| l.eq_ignore_ascii_case(&c)));
    let inside = |c: char| !c.is_whitespace() && !c.is_control() && !"\"<>`{}|\\^".contains(c);
    for from in (0..=at.min(line.len().saturating_sub(1))).rev() {
        if !line.get(from).copied().is_some_and(inside) {
            break; // a gap between here and the cell: no address reaches it
        }
        let Some(scheme) = SCHEMES.iter().find(|s| starts_with(from, s)) else { continue };
        // A scheme is a word of its own, not the tail of one.
        if from > 0 && line[from - 1].is_alphanumeric() {
            continue;
        }
        let mut to = from + scheme.len();
        while to < line.len() && inside(line[to]) {
            to += 1;
        }
        // Punctuation that ends the sentence, not the address; and a
        // closing bracket with no opening one inside it.
        while let Some(&tail) = line[..to].last() {
            let unopened = |open: char, close: char| tail == close && line[from..to].iter().filter(|c| **c == open).count() < line[from..to].iter().filter(|c| **c == close).count();
            if ".,;:!?'".contains(tail) || unopened('(', ')') || unopened('[', ']') {
                to -= 1;
            } else {
                break;
            }
        }
        return (to > from + scheme.len() && at < to).then_some((from, to));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn address(text: &str, at: usize) -> Option<String> {
        let line: Vec<char> = text.chars().collect();
        address_around(&line, at).map(|(a, b)| line[a..b].iter().collect())
    }

    #[test]
    fn addresses_are_found_around_a_character() {
        let text = "see https://example.com/a?b=1, or (http://x.org/wiki/A_(b)). Mail mailto:me@x.org!";
        assert_eq!(address(text, 10).as_deref(), Some("https://example.com/a?b=1"));
        assert_eq!(address(text, 4).as_deref(), Some("https://example.com/a?b=1"), "on its first letter");
        assert_eq!(address(text, 28).as_deref(), Some("https://example.com/a?b=1"), "on its last");
        assert_eq!(address(text, 29), None, "the comma after it");
        assert_eq!(address(text, 1), None);
        assert_eq!(address(text, 40).as_deref(), Some("http://x.org/wiki/A_(b)"), "brackets of its own stay, the sentence's go");
        assert_eq!(address(text, 70).as_deref(), Some("mailto:me@x.org"));
        assert_eq!(address("HTTPS://Example.com", 3).as_deref(), Some("HTTPS://Example.com"));
        assert_eq!(address("https://", 2), None, "a scheme alone leads nowhere");
        assert_eq!(address("xhttp://a.b", 4), None, "the tail of another word");
        assert_eq!(address("", 0), None);
    }

    #[test]
    fn links_are_found_in_the_viewport() {
        let mut term = Terminal::new(20, 5).unwrap();
        term.write(b"go to https://example.com/long/path now\r\n");
        term.write(b"\x1b]8;;https://hidden.example/\x1b\\click here\x1b]8;;\x1b\\ plain\r\n");
        // The address starts at column 6 of row 0 and wraps into row 1.
        let link = term.link_at(8, 0, 20, 5).unwrap();
        assert_eq!(link.uri, "https://example.com/long/path");
        assert_eq!(link.spans, [Span { row: 0, start: 6, end: 19 }, Span { row: 1, start: 0, end: 14 }]);
        assert_eq!(term.link_at(3, 1, 20, 5).unwrap(), link, "from its second row too");
        assert_eq!(term.link_at(2, 0, 20, 5), None);
        assert_eq!(term.link_at(17, 1, 20, 5), None, "the word after it");
        // A link a program marked: its text says nothing of where it leads.
        let marked = term.link_at(4, 2, 20, 5).unwrap();
        assert_eq!((marked.uri.as_str(), marked.spans.as_slice()), ("https://hidden.example/", &[Span { row: 2, start: 0, end: 9 }][..]));
        assert_eq!(term.link_at(12, 2, 20, 5), None);
    }

    #[test]
    fn a_link_goes_on_through_wide_characters() {
        let mut term = Terminal::new(40, 3).unwrap();
        term.write("a https://ja.wikipedia.org/wiki/東京 b".as_bytes());
        // 30 narrow characters from column 2, then two of two cells each.
        let whole = Link { uri: "https://ja.wikipedia.org/wiki/東京".into(), spans: vec![Span { row: 0, start: 2, end: 35 }] };
        assert_eq!(term.link_at(5, 0, 40, 3).as_ref(), Some(&whole));
        assert_eq!(term.link_at(32, 0, 40, 3).as_ref(), Some(&whole), "on a wide character");
        assert_eq!(term.link_at(33, 0, 40, 3).as_ref(), Some(&whole), "and on its second cell");
        assert_eq!(term.link_at(35, 0, 40, 3).as_ref(), Some(&whole), "to the last cell of the last");
        assert_eq!(term.link_at(36, 0, 40, 3), None);
        assert_eq!(term.link_at(37, 0, 40, 3), None, "the word after it");
    }

    #[test]
    fn a_search_finds_text_in_the_screen_and_the_history() {
        let mut term = Terminal::new(30, 4).unwrap();
        term.set_scrollback(1000);
        for n in 0..40 {
            term.write(format!("line {n} {}\r\n", if n % 10 == 3 { "Needle here" } else { "nothing" }).as_bytes());
        }
        term.write(b"a needle at the end");
        let mut search = Search::new(&term).unwrap();
        search.set_needle("needle");
        while !search.advance(Duration::from_millis(50)) {}
        assert_eq!(search.total(), 5, "four in the history, any case, and one on the screen");
        assert_eq!(search.selected(), None);
        // On the screen: the last line, and nothing selected yet.
        assert_eq!(search.spans(&term, 30, 4), (vec![Span { row: 3, start: 2, end: 7 }], vec![]));
        // The first step selects the newest; the next goes into history and scrolls there.
        assert!(search.older());
        assert_eq!(search.selected(), Some(0));
        assert_eq!(search.spans(&term, 30, 4).1, [Span { row: 3, start: 2, end: 7 }]);
        assert!(search.older());
        search.advance(Duration::from_millis(50));
        assert_eq!(search.selected(), Some(1));
        assert!(!term.scrollbar().unwrap().at_bottom(), "the view went up to the match");
        let (all, chosen) = search.spans(&term, 30, 4);
        assert_eq!(chosen.len(), 1);
        assert_eq!((chosen[0].start, chosen[0].end), (8, 13), "Needle in 'line 33 Needle here'");
        assert!(all.contains(&chosen[0]));
        // And back, wrapping round from the newest to the oldest.
        assert!(search.newer());
        assert!(search.newer());
        assert_eq!(search.selected(), Some(4));
        // A new string starts over; an empty one finds nothing.
        search.set_needle("no such thing");
        while !search.advance(Duration::from_millis(50)) {}
        assert_eq!((search.total(), search.older()), (0, false));
        search.set_needle("");
        assert!(search.advance(Duration::from_millis(50)));
        assert_eq!(search.total(), 0);
    }
}
