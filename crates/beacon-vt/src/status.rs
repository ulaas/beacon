//! What a pane is doing, worked out from the bytes its program writes
//! and the input it is given: busy, idle, or waiting for the user.
//!
//! Three signals are used, best first:
//!   * shell integration marks (OSC 133): a command started or ended;
//!   * a bell, or a desktop notification request (OSC 9, OSC 777): the
//!     program wants attention, as agents do when they need an answer;
//!   * failing those, whether output arrived recently.
//!
//! Beside that, what programs say of their work is kept as an
//! [`Activity`]: how far it is (OSC 9;4), what they asked for attention
//! with, and the exit code of the last command (OSC 133;D).

use std::time::{Duration, Instant};

/// Output this recent means busy, when there are no shell marks.
const QUIET: Duration = Duration::from_millis(1200);
/// Output this soon after typing is taken for the echo of the typing.
const ECHO: Duration = Duration::from_millis(250);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum Status {
    /// At rest: a prompt, or a program that has gone quiet.
    #[default]
    Idle = 0,
    /// A command is running or output is arriving.
    Busy = 1,
    /// The program asked for attention and has had no input since.
    Waiting = 2,
}

impl Status {
    pub fn from_u8(v: u8) -> Status {
        match v {
            1 => Status::Busy,
            2 => Status::Waiting,
            _ => Status::Idle,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Status::Idle => "idle",
            Status::Busy => "busy",
            Status::Waiting => "waiting",
        }
    }
}

/// How far a program says its work is (OSC 9;4), in hundredths.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Progress {
    Percent(u8),
    /// It works, and cannot say how far it is.
    Unknown,
    Paused(u8),
    Failed(u8),
}

impl Progress {
    /// The state as one word, and how far it is where that is known.
    pub fn parts(self) -> (&'static str, Option<u8>) {
        match self {
            Progress::Percent(n) => ("normal", Some(n)),
            Progress::Unknown => ("unknown", None),
            Progress::Paused(n) => ("paused", Some(n)),
            Progress::Failed(n) => ("error", Some(n)),
        }
    }

    /// From what follows `9;4;`: the state's number, then how far it is.
    fn parse(state: Option<&[u8]>, percent: Option<&[u8]>) -> Option<Progress> {
        let n = percent.and_then(|p| std::str::from_utf8(p).ok()?.parse::<u32>().ok()).unwrap_or(0).min(100) as u8;
        match state? {
            b"1" => Some(Progress::Percent(n)),
            b"2" => Some(Progress::Failed(n)),
            b"3" => Some(Progress::Unknown),
            b"4" => Some(Progress::Paused(n)),
            _ => None,
        }
    }
}

/// What the programs in a pane say of their work.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Activity {
    pub progress: Option<Progress>,
    /// What the program asked for attention with, until it is answered;
    /// empty for a plain bell.
    pub message: String,
    /// The exit code of the last command, where the shell tells it; none
    /// while a command runs.
    pub exit: Option<i32>,
}

/// The longest message kept, in characters.
const MESSAGE_MAX: usize = 200;
/// How much of an OSC string is kept: enough for such a message.
const OSC_MAX: usize = 1024;

/// A notification's words on one line, without control characters.
fn message(text: &[u8]) -> String {
    let text = String::from_utf8_lossy(text);
    let plain: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).take(MESSAGE_MAX).collect();
    plain.trim().to_string()
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Scan {
    #[default]
    Ground,
    Escape,
    /// In an OSC string; `true` after an ESC that may begin its terminator.
    Osc(bool),
    /// In a DCS, APC, PM or SOS string, whose content is not looked at.
    Text(bool),
}

#[derive(Debug, Default)]
pub struct Tracker {
    scan: Scan,
    /// The start of the OSC string being read: enough to tell which it is.
    osc: Vec<u8>,
    /// Shell marks have been seen, so they are trusted over timing.
    marks: bool,
    running: bool,
    attention: bool,
    activity: Activity,
    last_output: Option<Instant>,
    last_typed: Option<Instant>,
}

impl Tracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// What it has found out so far, to go on from in another process:
    /// whether the shell marks its prompts, whether a command runs, and
    /// whether the user is wanted.
    pub fn found(&self) -> (bool, bool, bool) {
        (self.marks, self.running, self.attention)
    }

    /// One that goes on from what another has [`Tracker::found`].
    pub fn going_on((marks, running, attention): (bool, bool, bool), activity: Activity) -> Self {
        Tracker { marks, running, attention, activity, ..Self::default() }
    }

    pub fn activity(&self) -> &Activity {
        &self.activity
    }

    /// A command begins: what was said of the one before is over.
    fn begin(&mut self) {
        self.running = true;
        (self.activity.exit, self.activity.progress) = (None, None);
    }

    fn notified(&mut self, text: &[u8]) {
        self.attention = true;
        self.activity.message = message(text);
    }

    fn osc_end(&mut self) {
        let text = std::mem::take(&mut self.osc);
        let mut parts = text.split(|b| *b == b';');
        match (parts.next(), parts.next()) {
            (Some(b"133"), Some(mark)) => match mark.first() {
                Some(b'A') => (self.marks, self.running, self.activity.progress) = (true, false, None),
                Some(b'D') => {
                    // Shells repeat the last code at a prompt where nothing
                    // was run, the first one too: that is no command's end.
                    if self.running {
                        let code = parts.next().and_then(|code| std::str::from_utf8(code).ok()?.parse::<i64>().ok());
                        self.activity.exit = code.map(|code| code as i32);
                    }
                    (self.marks, self.running, self.activity.progress) = (true, false, None);
                }
                Some(b'C') => {
                    self.marks = true;
                    self.begin();
                }
                _ => {}
            },
            // OSC 9;4 reports progress and 9;9 a directory; every other
            // OSC 9 is a notification.
            (Some(b"9"), Some(b"4")) => self.activity.progress = Progress::parse(parts.next(), parts.next()),
            (Some(b"9"), Some(b"9")) => {}
            (Some(b"9"), Some(_)) => self.notified(&text[2..]),
            (Some(b"777"), Some(b"notify")) => {
                let words: Vec<&[u8]> = parts.filter(|part| !part.is_empty()).collect();
                self.notified(&words.join(&b": "[..]));
            }
            _ => {}
        }
    }

    /// The program wrote `bytes`.
    pub fn output(&mut self, bytes: &[u8], now: Instant) {
        for &b in bytes {
            self.scan = match (self.scan, b) {
                (Scan::Ground, 0x07) => {
                    // A bell beside a notification leaves its words.
                    self.attention = true;
                    Scan::Ground
                }
                (Scan::Ground, 0x1b) => Scan::Escape,
                (Scan::Ground, _) => Scan::Ground,
                (Scan::Escape, b']') => {
                    self.osc.clear();
                    Scan::Osc(false)
                }
                (Scan::Escape, b'P' | b'_' | b'^' | b'X') => Scan::Text(false),
                (Scan::Escape, 0x1b) => Scan::Escape,
                (Scan::Escape, _) => Scan::Ground,
                (Scan::Osc(_), 0x07) | (Scan::Osc(true), b'\\') => {
                    self.osc_end();
                    Scan::Ground
                }
                (Scan::Osc(_), 0x1b) => Scan::Osc(true),
                (Scan::Osc(_), _) => {
                    if self.osc.len() < OSC_MAX {
                        self.osc.push(b);
                    }
                    Scan::Osc(false)
                }
                (Scan::Text(_), 0x07) | (Scan::Text(true), b'\\') => Scan::Ground,
                (Scan::Text(_), 0x1b) => Scan::Text(true),
                (Scan::Text(_), _) => Scan::Text(false),
            };
        }
        let echo = self.last_typed.is_some_and(|t| now.saturating_duration_since(t) < ECHO);
        if !bytes.is_empty() && !echo {
            self.last_output = Some(now);
        }
    }

    /// The user (or a script) sent `bytes` to the program.
    pub fn input(&mut self, bytes: &[u8], now: Instant) {
        if bytes.is_empty() {
            return;
        }
        self.attention = false;
        self.activity.message.clear();
        // Typing echoes; a line that was entered starts something.
        let entered = bytes.iter().any(|b| matches!(b, b'\r' | b'\n'));
        self.last_typed = (!entered).then_some(now);
        // PowerShell and cmd mark their prompts, and not where a command
        // starts: that is where a line is entered at a prompt. The next
        // prompt ends it, at once when the line was empty.
        if entered && self.marks && !self.running {
            self.begin();
        }
    }

    pub fn status(&self, now: Instant) -> Status {
        if self.attention {
            Status::Waiting
        } else if self.marks {
            if self.running { Status::Busy } else { Status::Idle }
        } else if self.last_output.is_some_and(|t| now.saturating_duration_since(t) < QUIET) {
            Status::Busy
        } else {
            Status::Idle
        }
    }

    /// When the status may change with no further output or input.
    pub fn deadline(&self, now: Instant) -> Option<Instant> {
        (self.status(now) == Status::Busy && !self.marks).then(|| self.last_output.map(|t| t + QUIET)).flatten()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn output_means_busy_until_it_goes_quiet() {
        let (mut t, t0) = (Tracker::new(), Instant::now());
        assert_eq!(t.status(t0), Status::Idle);
        t.output(b"compiling...\r\n", t0);
        assert_eq!(t.status(t0 + ms(500)), Status::Busy);
        assert_eq!(t.deadline(t0), Some(t0 + QUIET));
        assert_eq!(t.status(t0 + ms(1300)), Status::Idle);
        assert_eq!(t.deadline(t0 + ms(1300)), None);
    }

    #[test]
    fn the_echo_of_typing_is_not_activity_but_an_entered_line_is() {
        let (mut t, t0) = (Tracker::new(), Instant::now());
        t.input(b"l", t0);
        t.output(b"l", t0 + ms(20));
        assert_eq!(t.status(t0 + ms(30)), Status::Idle);
        t.input(b"s\r", t0 + ms(100));
        t.output(b"\r\nfile.txt\r\n", t0 + ms(120));
        assert_eq!(t.status(t0 + ms(200)), Status::Busy);
    }

    #[test]
    fn a_bell_or_notification_waits_for_input() {
        let (mut t, t0) = (Tracker::new(), Instant::now());
        t.output(b"Proceed? \x07", t0);
        assert_eq!(t.status(t0), Status::Waiting);
        assert_eq!(t.status(t0 + ms(60_000)), Status::Waiting, "however long it takes");
        t.input(b"y\r", t0 + ms(60_000));
        assert_eq!(t.status(t0 + ms(62_000)), Status::Idle);

        for notification in [&b"\x1b]9;Build finished\x07"[..], b"\x1b]777;notify;Agent;Needs you\x1b\\"] {
            let mut t = Tracker::new();
            t.output(notification, t0);
            assert_eq!(t.status(t0), Status::Waiting);
        }
    }

    #[test]
    fn bells_that_end_strings_and_progress_reports_are_not_attention() {
        let (mut t, t0) = (Tracker::new(), Instant::now());
        t.output(b"\x1b]0;a title\x07\x1b]2;another\x1b\\\x1b]9;4;1;50\x07\x1bPsixel\x07data\x1b\\", t0);
        assert_eq!(t.status(t0 + ms(2000)), Status::Idle);
    }

    #[test]
    fn shell_marks_decide_when_present_even_split_across_writes() {
        let (mut t, t0) = (Tracker::new(), Instant::now());
        t.output(b"\x1b]133;A\x07$ ", t0);
        assert_eq!(t.status(t0), Status::Idle, "at a prompt, though output just arrived");
        t.output(b"\x1b]13", t0);
        t.output(b"3;C\x1b", t0);
        t.output(b"\\", t0);
        assert_eq!(t.status(t0 + ms(60_000)), Status::Busy, "a silent command is still running");
        assert_eq!(t.deadline(t0), None);
        t.output(b"\x1b]133;D;0\x07", t0 + ms(60_000));
        assert_eq!(t.status(t0 + ms(60_000)), Status::Idle);
    }

    #[test]
    fn a_line_entered_at_a_marked_prompt_runs_until_the_next_prompt() {
        // As PowerShell and cmd do it: prompts are marked, commands not.
        let (mut t, t0) = (Tracker::new(), Instant::now());
        t.output(b"\x1b]133;A;redraw=0\x07PS> ", t0);
        t.input(b"build", t0);
        assert_eq!(t.status(t0), Status::Idle, "typing is not running");
        t.input(b"\r", t0);
        assert_eq!(t.status(t0 + ms(60_000)), Status::Busy, "a silent command is still running");
        t.output(b"\x1b]133;D;3\x07\x1b]133;A;redraw=0\x07PS> ", t0 + ms(60_000));
        assert_eq!((t.status(t0 + ms(60_000)), t.activity().exit), (Status::Idle, Some(3)));
    }

    #[test]
    fn exit_codes_are_those_of_commands() {
        let (mut t, t0) = (Tracker::new(), Instant::now());
        t.output(b"\x1b]133;D;0\x07\x1b]133;A\x07$ ", t0);
        assert_eq!(t.activity().exit, None, "nothing has run before the first prompt");
        t.output(b"\x1b]133;C\x07\x1b]9;4;1;40\x07", t0);
        assert_eq!(t.activity().progress, Some(Progress::Percent(40)));
        t.output(b"\x1b]133;D;-1073741510\x07", t0);
        assert_eq!((t.activity().exit, t.activity().progress), (Some(-1_073_741_510), None), "progress ends with its command");
        t.output(b"\x1b]133;C\x07", t0);
        assert_eq!(t.activity().exit, None);
        t.output(b"\x1b]133;D\x07", t0);
        assert_eq!(t.activity().exit, None, "a shell that does not say");
    }

    #[test]
    fn progress_and_messages_are_kept() {
        let (mut t, t0) = (Tracker::new(), Instant::now());
        for (report, progress) in [("1;37", Some(Progress::Percent(37))), ("1;900", Some(Progress::Percent(100))), ("2;5", Some(Progress::Failed(5))), ("3", Some(Progress::Unknown)), ("4;50", Some(Progress::Paused(50))), ("0;0", None)] {
            t.output(format!("\x1b]9;4;{report}\x1b\\").as_bytes(), t0);
            assert_eq!(t.activity().progress, progress, "{report}");
        }
        assert_eq!(t.status(t0 + ms(2000)), Status::Idle, "progress asks for no attention");
        t.output("\x1b]9;Built; 2 warnings \u{11f}\x07".as_bytes(), t0);
        assert_eq!(t.activity().message, "Built; 2 warnings \u{11f}");
        t.output(b"\x1b]777;notify;Agent;Needs\tyou\x07\x07", t0);
        assert_eq!(t.activity().message, "Agent: Needs you");
        t.input(b"y", t0);
        assert_eq!(t.activity().message, "", "answered");
        t.output(format!("\x1b]9;{}\x07", "\u{11f}".repeat(4000)).as_bytes(), t0);
        assert_eq!(t.activity().message.chars().count(), MESSAGE_MAX);
    }

    #[test]
    fn a_directory_reported_as_osc_9_9_is_not_attention() {
        let (mut t, t0) = (Tracker::new(), Instant::now());
        t.output(b"\x1b]9;9;C:\\work\x07", t0);
        assert_eq!(t.status(t0 + ms(2000)), Status::Idle);
    }

    #[test]
    fn statuses_survive_the_wire() {
        for s in [Status::Idle, Status::Busy, Status::Waiting] {
            assert_eq!(Status::from_u8(s as u8), s);
        }
        assert!(Status::Waiting > Status::Busy && Status::Busy > Status::Idle, "the more urgent sorts higher");
    }
}
