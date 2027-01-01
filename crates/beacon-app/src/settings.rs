//! The settings dialog: every option of the config file as a control.
//!
//! The dialog owns no settings. It shows what the current [`Config`]
//! says and answers input with [`Edit`]s, changes to the config file,
//! which the application applies to the file and then to itself. So the
//! file stays the single source of truth, and whatever the user wrote
//! there by hand (comments, ordering) is kept.

use crate::{
    config::{Config, Hex},
    keys::{self, Binding, Chord},
    shell::EditKey,
    theme::{Backdrop, Theme},
};
use beacon_render::{Font, Fonts};
use beacon_ui::{self as ui, Color, El, Frame, Id, Rect, TextInput};
use crate::theme::PALETTE_NAMES;
use winit::keyboard::{KeyCode, ModifiersState};

/// Element ids of the dialog start here; the rest is an index into the
/// controls of the frame being shown.
pub const ID_BASE: Id = 5_000_000;

/// One change to the config file: set the value at a path of table
/// keys, or remove it (which brings back the default).
#[derive(Clone, Debug, PartialEq)]
pub struct Edit {
    pub path: Vec<String>,
    pub value: Option<Val>,
}

/// The first key of an [`Edit`] that is no change to the file but
/// something to do with a profile: `[PROFILE, what, name]`, where what
/// is "save", "load" or "delete". No key of the file can look like it.
const PROFILE: &str = "\u{0}profile";

/// The only key of an [`Edit`] that puts a whole list of layouts in the
/// file's place for them. Its value is the list, as JSON.
const LAYOUTS: &str = "\u{0}layouts";

fn layouts_edit(layouts: &[crate::config::LayoutConfig]) -> Edit {
    Edit { path: vec![LAYOUTS.into()], value: Some(Val::Text(serde_json::to_string(layouts).unwrap_or_default())) }
}

/// The `[[layout]]` tables of a config file, for these layouts.
fn layout_tables(layouts: &[crate::config::LayoutConfig]) -> toml_edit::ArrayOfTables {
    let mut all = toml_edit::ArrayOfTables::new();
    for layout in layouts {
        let mut table = toml_edit::Table::new();
        table.insert("name", toml_edit::value(layout.name.as_str()));
        let mut tabs = toml_edit::Array::new();
        for tab in &layout.tabs {
            let mut one = toml_edit::InlineTable::new();
            if let Some(dir) = &tab.dir {
                // Slashes, so that the file needs no doubled backslashes.
                one.insert("dir", dir.to_string_lossy().replace('\\', "/").into());
            }
            if let Some(command) = &tab.command {
                one.insert("command", command.as_str().into());
            }
            tabs.push(one);
        }
        table.insert("tabs", toml_edit::value(tabs));
        all.push(table);
    }
    all
}

fn profile_edit(what: &str, name: &str) -> Edit {
    Edit { path: vec![PROFILE.into(), what.into(), name.into()], value: None }
}

impl Edit {
    /// What this edit asks to do with which profile, if it is one of those.
    pub fn profile(&self) -> Option<(&str, &str)> {
        match self.path.as_slice() {
            [first, what, name] if first == PROFILE => Some((what, name)),
            _ => None,
        }
    }
}

/// A value the dialog writes to the config file.
#[derive(Clone, Debug, PartialEq)]
pub enum Val {
    Text(String),
    Number(f64),
    /// A count, written without a decimal point.
    Whole(i64),
    Flag(bool),
}

impl From<&str> for Val {
    fn from(v: &str) -> Self {
        Val::Text(v.to_string())
    }
}

impl From<String> for Val {
    fn from(v: String) -> Self {
        Val::Text(v)
    }
}

impl From<f64> for Val {
    fn from(v: f64) -> Self {
        Val::Number(v)
    }
}

impl From<bool> for Val {
    fn from(v: bool) -> Self {
        Val::Flag(v)
    }
}

impl Val {
    fn toml(&self) -> toml_edit::Value {
        match self {
            Val::Text(v) => v.as_str().into(),
            Val::Number(v) => (*v).into(),
            Val::Whole(v) => (*v).into(),
            Val::Flag(v) => (*v).into(),
        }
    }
}

fn set(path: &[&str], value: impl Into<Val>) -> Edit {
    Edit { path: path.iter().map(|s| s.to_string()).collect(), value: Some(value.into()) }
}

fn unset(path: &[&str]) -> Edit {
    Edit { path: path.iter().map(|s| s.to_string()).collect(), value: None }
}

/// `text`, a config file, with `edits` made to it. Everything else in
/// the file stays as it was, comments included.
pub fn apply(text: &str, edits: &[Edit]) -> Result<String, String> {
    let mut doc: toml_edit::DocumentMut = text.parse().map_err(|e| format!("the file has a mistake, fix it first: {e}"))?;
    for edit in edits {
        // The layouts are put in whole: tables in a list, not a value at a key.
        if let ([only], Some(Val::Text(json))) = (edit.path.as_slice(), &edit.value)
            && only == LAYOUTS
        {
            let layouts: Vec<crate::config::LayoutConfig> = serde_json::from_str(json).map_err(|e| format!("the layouts could not be written: {e}"))?;
            doc.remove("layout");
            if !layouts.is_empty() {
                doc.insert("layout", toml_edit::Item::ArrayOfTables(layout_tables(&layouts)));
            }
            continue;
        }
        let Some((key, tables)) = edit.path.split_last() else { continue };
        let mut table = doc.as_table_mut() as &mut dyn toml_edit::TableLike;
        let mut missing = false;
        for name in tables {
            if !table.contains_key(name) {
                if edit.value.is_none() {
                    missing = true; // nothing to remove
                    break;
                }
                table.insert(name, toml_edit::table());
            }
            table = table.get_mut(name).and_then(|item| item.as_table_like_mut()).ok_or_else(|| format!("\"{name}\" is not a table"))?;
        }
        if missing {
            continue;
        }
        match &edit.value {
            Some(value) => match table.get_mut(key) {
                // Keep the comment that follows the old value on its line.
                Some(toml_edit::Item::Value(old)) => {
                    let decor = old.decor().clone();
                    *old = value.toml();
                    *old.decor_mut() = decor;
                }
                _ => {
                    table.insert(key, toml_edit::Item::Value(value.toml()));
                }
            },
            None => {
                table.remove(key);
            }
        }
    }
    Ok(doc.to_string())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Appearance,
    Colors,
    Text,
    Terminal,
    Sessions,
    Agents,
    Profiles,
    Keys,
}

impl Page {
    fn simple_description(self) -> Option<&'static str> {
        match self {
            Self::Appearance => Some("Choose a theme, adjust transparency and try an effect"),
            Self::Text => Some("Choose a terminal font and preview its size"),
            Self::Terminal => Some("Set your shell, cursor and session behaviour"),
            Self::Keys => Some("Customise keyboard shortcuts"),
            _ => None,
        }
    }
}

/// Pages in sidebar order: name, icon (Segoe Fluent Icons), and what is on them.
const PAGES: [(Page, &str, &str, &str); 8] = [
    (Page::Appearance, "Appearance", "\u{E771}", "Theme, window and effects"),
    (Page::Colors, "Colours", "\u{E790}", "Text colours for folders, links and errors, and the colours of the window"),
    (Page::Text, "Text", "\u{E8D2}", "Fonts and sizes"),
    (Page::Terminal, "Terminal", "\u{E756}", "The shell, the cursor, the bell and updates"),
    (Page::Sessions, "Sessions", "\u{E7C4}", "Shells that outlive the window, and layouts they start from"),
    (Page::Agents, "Agents", "\u{E99A}", "Coding agents in worktrees of their own"),
    (Page::Profiles, "Profiles", "\u{E8F1}", "Whole sets of settings, saved under a name"),
    (Page::Keys, "Shortcuts", "\u{E765}", "Keys for every action"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Slider {
    Opacity,
    TabOpacity,
    Padding,
    Dim,
    FontSize,
    LineHeight,
    Contrast,
}

impl Slider {
    /// Smallest value, largest value, and the step values snap to.
    fn range(self) -> (f32, f32, f32) {
        match self {
            Slider::Opacity => (0.2, 1.0, 0.01),
            Slider::TabOpacity => (0.0, 1.0, 0.01),
            Slider::Padding => (0.0, 40.0, 1.0),
            Slider::Dim => (0.0, 0.8, 0.01),
            Slider::FontSize => (8.0, 36.0, 0.5),
            Slider::LineHeight => (1.0, 2.0, 0.05),
            Slider::Contrast => (1.0, 10.0, 0.5),
        }
    }

    fn path(self) -> [&'static str; 2] {
        match self {
            Slider::Opacity => ["window", "opacity"],
            Slider::TabOpacity => ["window", "tab-opacity"],
            Slider::Padding => ["window", "padding"],
            Slider::Dim => ["window", "dim-inactive"],
            Slider::FontSize => ["font", "size"],
            Slider::LineHeight => ["font", "line-height"],
            Slider::Contrast => ["theme", "minimum-contrast"],
        }
    }

    fn get(self, c: &Config) -> f32 {
        match self {
            Slider::Opacity => c.window.opacity,
            Slider::TabOpacity => c.window.tab_opacity,
            Slider::Padding => c.window.padding,
            Slider::Dim => c.window.dim_inactive,
            Slider::FontSize => c.font.size,
            Slider::LineHeight => c.font.line_height,
            Slider::Contrast => c.theme.minimum_contrast.max(1.0),
        }
    }

    fn show(self, v: f32) -> String {
        match self {
            Slider::Opacity | Slider::TabOpacity | Slider::Dim => format!("{:.0}%", v * 100.0),
            Slider::Padding => format!("{v:.0} px"),
            Slider::FontSize => format!("{v:.1}"),
            Slider::LineHeight => format!("{v:.2}"),
            Slider::Contrast if v <= 1.0 => "Off".to_string(),
            Slider::Contrast => format!("{v:.1} to 1"),
        }
    }

    fn edit(self, v: f32) -> Edit {
        let (min, max, step) = self.range();
        let snapped = ((v.clamp(min, max) / step).round() * step).clamp(min, max);
        // Through hundredths, so the file says 0.85 and not 0.8500000238.
        set(&self.path(), (snapped * 100.0).round() as f64 / 100.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Toggle {
    FocusMode,
    StatusBar,
    VerticalTabs,
    Shader,
    Persist,
    Blink,
    Integration,
    Updates,
}

impl Toggle {
    fn path(self) -> [&'static str; 2] {
        match self {
            Toggle::FocusMode => ["window", "focus-mode"],
            Toggle::StatusBar => ["window", "status-bar"],
            Toggle::VerticalTabs => ["window", "vertical-tabs"],
            Toggle::Shader => ["window", "shader"],
            Toggle::Persist => ["session", "persist"],
            Toggle::Blink => ["terminal", "cursor-blink"],
            Toggle::Integration => ["terminal", "shell-integration"],
            Toggle::Updates => ["updates", "check"],
        }
    }

    fn get(self, c: &Config) -> bool {
        match self {
            Toggle::FocusMode => c.window.focus_mode,
            Toggle::StatusBar => c.window.status_bar,
            Toggle::VerticalTabs => c.window.vertical_tabs,
            Toggle::Shader => c.window.shader,
            Toggle::Persist => c.session.persist,
            Toggle::Blink => c.terminal.cursor_blink,
            Toggle::Integration => c.terminal.shell_integration,
            Toggle::Updates => c.updates.check,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Field {
    /// The search box of the sidebar.
    Search,
    /// The filter of the open drop-down list.
    Filter,
    AgentRepo,
    /// The name to save a profile under.
    Profile,
    Color(usize),
    /// The name of layout number n.
    LayoutName(usize),
    /// The directory and the command of tab number m of layout number n.
    TabDir(usize, usize),
    TabCommand(usize, usize),
}

/// A setting with a handful of values, shown side by side.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Choice {
    Cursor,
    Scrollback,
    Bell,
}

impl Choice {
    fn path(self) -> [&'static str; 2] {
        match self {
            Choice::Cursor => ["terminal", "cursor"],
            Choice::Scrollback => ["terminal", "scrollback"],
            Choice::Bell => ["terminal", "bell"],
        }
    }

    /// The values on offer: what each is called, and what the file says.
    fn options(self) -> Vec<(&'static str, Val)> {
        let text = |list: &[(&'static str, &str)]| list.iter().map(|(label, value)| (*label, Val::Text(value.to_string()))).collect();
        match self {
            Choice::Cursor => text(&[("Block", "block"), ("Bar", "bar"), ("Underline", "underline")]),
            Choice::Scrollback => [("1,000", 1_000), ("5,000", 5_000), ("10,000", 10_000), ("50,000", 50_000), ("100,000", 100_000)].map(|(label, lines)| (label, Val::Whole(lines))).to_vec(),
            Choice::Bell => text(&[("Nothing", "none"), ("Sound", "sound"), ("Flash taskbar", "flash"), ("Both", "both")]),
        }
    }

    /// The value in effect.
    fn value(self, c: &Config) -> Val {
        match self {
            Choice::Cursor => Val::Text(format!("{:?}", c.terminal.cursor).to_lowercase()),
            Choice::Scrollback => Val::Whole(c.terminal.scrollback as i64),
            Choice::Bell => Val::Text(format!("{:?}", c.terminal.bell).to_lowercase()),
        }
    }
}

/// A setting chosen from a drop-down list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Drop {
    TerminalFont,
    InterfaceFont,
    Shell,
    Agent,
    /// One of the three shaders, counted from 0 in the order they are applied.
    Shader(usize),
}

impl Drop {
    fn path(self) -> &'static [&'static str] {
        match self {
            Drop::TerminalFont => &["font", "family"],
            Drop::InterfaceFont => &["font", "ui-family"],
            Drop::Shell => &["shell"],
            Drop::Agent => &["agent", "command"],
            Drop::Shader(0) => &["window", "shader-file"],
            Drop::Shader(1) => &["window", "shader-file-2"],
            Drop::Shader(_) => &["window", "shader-file-3"],
        }
    }

    /// Whether something not in the list may be typed in.
    fn custom(self) -> bool {
        !matches!(self, Drop::TerminalFont | Drop::InterfaceFont)
    }

    /// The value in effect.
    fn value(self, cx: &Cx<'_>) -> String {
        match self {
            Drop::TerminalFont => cx.fonts.mono.clone(),
            Drop::InterfaceFont => cx.fonts.ui.clone(),
            Drop::Shell => cx.config.shell.clone(),
            Drop::Agent => cx.config.agent.command.clone(),
            Drop::Shader(n) => cx.config.window.shader_slots()[n].map(|p| p.display().to_string()).unwrap_or_default(),
        }
    }

    fn empty_shader(n: usize, config: &Config) -> &'static str {
        if n == 0 && config.window.shader_slots()[1..].iter().all(Option::is_none) { "Old monitor" } else { "None" }
    }

    /// What the list offers: the name shown and the value it stands for.
    fn options(self, cx: &Cx<'_>) -> Vec<(String, String)> {
        let same = |names: &[String]| names.iter().map(|n| (n.clone(), n.clone())).collect::<Vec<_>>();
        let mut all = match self {
            Drop::TerminalFont => return same(cx.mono_fonts),
            Drop::InterfaceFont => return same(cx.all_fonts),
            Drop::Shell => cx.shells.to_vec(),
            Drop::Agent => {
                // Through the shell on Windows, so the pane stays open when the agent ends.
                let run = |program: &str| if cfg!(windows) { format!("cmd.exe /k {program}") } else { program.to_string() };
                vec![("Claude Code".to_string(), run("claude")), ("Codex".to_string(), run("codex")), ("Gemini CLI".to_string(), run("gemini")), ("Aider".to_string(), run("aider")), ("A plain shell".to_string(), cx.config.shell.clone())]
            }
            // With no shader chosen at all, the effect is the one built in.
            Drop::Shader(n) => std::iter::once((Self::empty_shader(n, cx.config).to_string(), String::new())).chain(crate::effects::EFFECTS.iter().map(|e| (e.name.to_string(), format!("{}{}", crate::effects::PREFIX, e.id)))).chain(cx.shaders.iter().map(|file| (file.rsplit(['/', '\\']).next().unwrap_or(file).to_string(), file.clone()))).collect(),
        };
        // What is set by hand is offered too, so it can be chosen again.
        let now = self.value(cx);
        if !all.iter().any(|(_, value)| *value == now) {
            all.push((now.clone(), now));
        }
        all
    }
}

/// A setting that can be put back to its default.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Slot {
    Slider(Slider),
    Toggle(Toggle),
    Backdrop,
    Choice(Choice),
    Drop(Drop),
    Repo,
    Color(usize),
}

/// The command-line flag that set a setting for this run, if one did.
fn overridden_by(slot: Slot, config: &Config) -> Option<&'static str> {
    if config.overridden.is_empty() {
        return None;
    }
    let place = slot.path().join(".");
    config.overridden.iter().find(|(at, _)| *at == place).map(|(_, flag)| *flag)
}

impl Slot {
    fn path(self) -> Vec<&'static str> {
        match self {
            Slot::Slider(s) => s.path().to_vec(),
            Slot::Toggle(t) => t.path().to_vec(),
            Slot::Backdrop => vec!["window", "backdrop"],
            Slot::Choice(choice) => choice.path().to_vec(),
            Slot::Drop(d) => d.path().to_vec(),
            Slot::Repo => vec!["agent", "repo"],
            Slot::Color(i) => color_path(i),
        }
    }

    /// Whether the setting differs from its default.
    fn changed(self, c: &Config) -> bool {
        static DEFAULTS: std::sync::LazyLock<Config> = std::sync::LazyLock::new(Config::default);
        let d = &*DEFAULTS;
        match self {
            Slot::Slider(s) => (s.get(c) - s.get(d)).abs() > 1e-4,
            Slot::Toggle(t) => t.get(c) != t.get(d),
            Slot::Backdrop => c.window.backdrop != d.window.backdrop,
            Slot::Choice(choice) => choice.value(c) != choice.value(d),
            Slot::Drop(Drop::TerminalFont) => c.font.family.is_some(),
            Slot::Drop(Drop::InterfaceFont) => c.font.ui_family.is_some(),
            Slot::Drop(Drop::Shell) => c.shell != d.shell,
            Slot::Drop(Drop::Agent) => c.agent.command != d.agent.command,
            Slot::Drop(Drop::Shader(n)) => c.window.shader_slots()[n].is_some(),
            Slot::Repo => c.agent.repo.is_some(),
            Slot::Color(i) => color_set(i, c),
        }
    }
}

/// The colours of the theme: config key, name, and what it colours.
const COLORS: [(&str, &str, &str); 11] = [
    ("background", "Terminal background", "Behind the text in every pane"),
    ("foreground", "Terminal text", "Text that sets no colour of its own"),
    ("selection", "Selection", "Behind selected terminal text"),
    ("accent", "Accent", "Cursor in fields, highlights, active marks"),
    ("chrome", "Window", "Title bar and the area around panes"),
    ("tab", "Active tab", "The tab that is showing"),
    ("text", "Interface text", "Tab titles, menus, this dialog"),
    ("text-dim", "Secondary text", "Hints, descriptions, inactive tabs"),
    ("panel", "Panels", "The command palette, notices, this dialog"),
    ("danger", "Danger", "The close button and errors"),
    ("cursor", "Cursor", "The cursor in the terminal; the terminal text colour unless set"),
];

fn pack(c: Color) -> u32 {
    let b = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u32;
    (b(c[0]) << 16) | (b(c[1]) << 8) | b(c[2])
}

/// Colours are numbered: the entries of [`COLORS`], then the sixteen
/// text colours of the terminal.
const TEXT_COLORS: usize = COLORS.len();
/// What programs mostly print in each of the eight text colours, plain and bright.
const USES: [&str; 8] = ["shadows", "errors", "programs", "warnings", "folders", "pictures", "links", "text"];
const ALL_COLORS: usize = TEXT_COLORS + 16;

/// Where colour `i` is set in the config file.
fn color_path(i: usize) -> Vec<&'static str> {
    match i.checked_sub(TEXT_COLORS) {
        Some(n) => vec!["theme", "palette", PALETTE_NAMES[n]],
        None => vec!["theme", COLORS[i].0],
    }
}

/// "bright-red" as the dialog names it: "Bright red".
fn color_name(i: usize) -> String {
    i.checked_sub(TEXT_COLORS).map_or_else(|| COLORS[i].1.to_string(), |n| action_label(PALETTE_NAMES[n]))
}

/// The colour in effect for colour `i`.
fn color_now(i: usize, t: &Theme) -> u32 {
    if let Some(n) = i.checked_sub(TEXT_COLORS) {
        return t.palette[n];
    }
    match i {
        0 => t.term_bg,
        1 => t.term_fg,
        2 => t.selection,
        3 => pack(t.accent),
        4 => pack(t.chrome),
        5 => pack(t.tab_active),
        6 => pack(t.text),
        7 => pack(t.text_dim),
        8 => pack(t.panel),
        9 => pack(t.danger),
        _ => t.cursor,
    }
}

/// Whether the config file sets colour `i`.
fn color_set(i: usize, c: &Config) -> bool {
    let t = &c.theme;
    if let Some(n) = i.checked_sub(TEXT_COLORS) {
        return t.palette.contains_key(PALETTE_NAMES[n]);
    }
    let all: [Option<Hex>; 11] = [t.background, t.foreground, t.selection, t.accent, t.chrome, t.tab, t.text, t.text_dim, t.panel, t.danger, t.cursor];
    all[i].is_some()
}

/// Colour picker grid: hues across, and for the shades saturation across
/// and brightness down.
const HUES: u8 = 24;
const SHADE_COLS: u8 = 24;
const SHADE_ROWS: u8 = 7;

fn hsv_to_rgb(h: f32, s: f32, v: f32) -> u32 {
    let h6 = (h.rem_euclid(360.0)) / 60.0;
    let (c, x) = (v * s, v * s * (1.0 - (h6 % 2.0 - 1.0).abs()));
    let (r, g, b) = match h6 as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = v - c;
    pack([r + m, g + m, b + m, 1.0])
}

fn rgb_to_hsv(rgb: u32) -> [f32; 3] {
    let (r, g, b) = (((rgb >> 16) & 255) as f32 / 255.0, ((rgb >> 8) & 255) as f32 / 255.0, (rgb & 255) as f32 / 255.0);
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let d = max - min;
    let h = if d == 0.0 {
        0.0
    } else if max == r {
        60.0 * ((g - b) / d).rem_euclid(6.0)
    } else if max == g {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    [h, if max == 0.0 { 0.0 } else { d / max }, max]
}

fn shade_at(col: u8, row: u8) -> (f32, f32) {
    (col as f32 / (SHADE_COLS - 1) as f32, 1.0 - row as f32 / (SHADE_ROWS - 1) as f32 * 0.88)
}

fn parse_hex(text: &str) -> Option<u32> {
    let digits = text.trim().trim_start_matches('#');
    (digits.len() == 6).then(|| u32::from_str_radix(digits, 16).ok()).flatten()
}

/// "focus-left" becomes "Focus left".
fn action_label(name: &str) -> String {
    let mut label = name.replace('-', " ");
    if let Some(first) = label.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    label
}

/// Edits that take out of `[keys]` every entry for the key combination
/// `chord` that spells it another way ("shift+ctrl+t" for "ctrl+shift+t"):
/// the file may hold both, and the one last in its order would win.
fn other_spellings(chord: &str, config: &Config) -> Vec<Edit> {
    let same = Chord::parse(chord);
    config.keys.keys().filter(|written| *written != chord && same.is_some() && Chord::parse(written) == same).map(|written| unset(&["keys", written])).collect()
}

/// Whether every word of `query` is somewhere in `text`, in any letter case.
fn found(query: &str, text: &str) -> bool {
    if query.is_empty() { return true; }
    let text = text.to_lowercase();
    query.split_whitespace().all(|word| text.contains(&word.to_lowercase()))
}

/// The shells installed on this computer: a name and the command to run.
pub fn detect_shells() -> Vec<(String, String)> {
    let known: &[(&str, &str)] = if cfg!(windows) {
        &[("PowerShell 7", "pwsh.exe"), ("Windows PowerShell", "powershell.exe"), ("Command Prompt", "cmd.exe"), ("Windows Subsystem for Linux", "wsl.exe"), ("Nushell", "nu.exe"), ("Bash", "bash.exe")]
    } else {
        &[("Bash", "bash"), ("Zsh", "zsh"), ("Fish", "fish"), ("Nushell", "nu")]
    };
    let dirs: Vec<std::path::PathBuf> = std::env::var_os("PATH").map(|path| std::env::split_paths(&path).collect()).unwrap_or_default();
    known.iter().filter(|(_, program)| dirs.iter().any(|dir| dir.join(program).is_file())).map(|(name, program)| (name.to_string(), program.to_string())).collect()
}

/// The shader files beside the config file, in its `shaders` folder, as
/// the config file would name them.
pub fn list_shaders(config_dir: Option<&std::path::Path>) -> Vec<String> {
    let Some(entries) = config_dir.and_then(|dir| std::fs::read_dir(dir.join("shaders")).ok()) else { return Vec::new() };
    let mut files: Vec<String> = entries.flatten().filter_map(|e| e.file_name().into_string().ok()).filter(|name| name.to_ascii_lowercase().ends_with(".glsl")).map(|name| format!("shaders/{name}")).collect();
    files.sort();
    files
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Ctl {
    Panel,
    Close,
    Page(Page),
    Advanced(bool),
    Theme(usize),
    Toggle(Toggle),
    Slider(Slider),
    Step(Slider, i8),
    Backdrop(Backdrop),
    /// Option number n of a setting shown side by side.
    Choice(Choice, usize),
    Field(Field),
    Swatch(usize),
    Reset(Slot),
    Hue(u8),
    Shade(u8, u8),
    DropOpen(Drop),
    DropPick(usize),
    /// Record a new shortcut for action number n.
    KeyAdd(usize),
    /// Remove binding number n of the list being shown.
    KeyRemove(usize),
    KeysReset,
    /// Save the settings under the name typed.
    ProfileSave,
    /// Load, save over or delete profile number n of the list.
    ProfileLoad(usize),
    ProfileUpdate(usize),
    ProfileDelete(usize),
    /// Bring over the look of the terminal at this place in the list.
    Import(usize),
    /// A new layout; layout number n gone; a tab more for layout number
    /// n; its tab number m gone.
    LayoutAdd,
    LayoutDelete(usize),
    LayoutTabAdd(usize),
    LayoutTabRemove(usize, usize),
    /// Show the config file in the file manager.
    ShowFile,
    ClearSearch,
    /// The open list, between its choices.
    ListArea,
    /// The open colour picker, between its colours.
    PickerArea,
    /// The scroll bar of the page.
    Scroll,
}

/// What the dialog needs to know about the application to draw itself.
pub struct Cx<'a> {
    /// Display scale factor.
    pub s: f32,
    pub theme: &'a Theme,
    pub config: &'a Config,
    /// Window size in pixels.
    pub window: (f32, f32),
    pub bindings: &'a [Binding],
    /// Installed font families: fixed-width ones, and all of them.
    pub mono_fonts: &'a [String],
    pub all_fonts: &'a [String],
    /// The font families in use.
    pub fonts: &'a Fonts,
    /// Installed shells: name and command.
    pub shells: &'a [(String, String)],
    /// Shader files found beside the config file.
    pub shaders: &'a [String],
    /// The profiles saved beside the settings file.
    pub profiles: &'a [crate::profiles::Profile],
    /// Other terminals whose settings were found: name and file.
    pub imports: &'a [(String, String)],
    /// Where the settings are saved.
    pub file: &'a str,
}

/// One row of a page.
struct Row {
    h: f32,
    el: El,
    /// What a search matches against. Empty for a row that belongs to
    /// the one before it (an open list or picker).
    words: String,
    heading: bool,
    /// Which of the frame's controls are in this row: a range of `hits`.
    ids: (usize, usize),
}

pub struct Settings {
    pub advanced: bool,
    page: Page,
    /// What is typed in the search box; when not empty, matching
    /// settings of every page are shown in place of a page.
    query: String,
    /// How far the page is scrolled, in pixels.
    scroll: f32,
    /// Height of the page and of the part of the dialog showing it, as
    /// last laid out.
    extent: (f32, f32),
    /// The controls of the frame last built; element ids index into it.
    hits: Vec<Ctl>,
    /// The text field being edited.
    focus: Option<(Field, TextInput)>,
    /// The control the keyboard is on, moved by Tab.
    kb: Option<Ctl>,
    /// Set when Tab moved it, to bring it into view.
    kb_reveal: bool,
    /// The controls Tab steps through, in order, as last laid out.
    order: Vec<Ctl>,
    /// Where in `hits` the row being built starts.
    mark: usize,
    /// The control the pressed mouse button is working.
    drag: Option<Ctl>,
    /// The colour whose picker is open, and the picker's position.
    color_open: Option<usize>,
    hsv: [f32; 3],
    /// A text colour's row stays open with its picker put away.
    picker_shut: bool,
    /// The drop-down list that is open, its first row and its marked row.
    open: Option<Drop>,
    list_first: usize,
    /// What the file said of the open list's setting when the arrow keys
    /// first changed it, for Escape to put back: None inside when it
    /// said nothing, and the value in effect was the default.
    list_before: Option<Option<String>>,
    list_marked: usize,
    /// Whether the pointer is over the open list.
    over_list: bool,
    /// The action a shortcut is being recorded for.
    recording: Option<usize>,
    /// The name typed for a new profile, and what is wrong with it.
    profile_name: String,
    profile_problem: Option<&'static str>,
    /// The profile whose Delete was clicked once.
    profile_ask: Option<usize>,
    /// The layouts as the dialog has them: the file's, with what was
    /// typed since.
    layouts: Vec<crate::config::LayoutConfig>,
    /// The row holding the open picker or list, and whether it was just
    /// opened and should be scrolled into view.
    popup_row: Option<usize>,
    reveal: bool,
    /// Set when the user asked to close the dialog.
    pub closed: bool,
    /// Set when the user asked to see the config file; the application
    /// shows it and clears this.
    pub show_file: bool,
}

const LIST_ROWS: usize = 7;

impl Settings {
    pub fn new() -> Self {
        Settings {
            advanced: false,
            page: Page::Appearance,
            query: String::new(),
            scroll: 0.0,
            extent: (0.0, 0.0),
            hits: Vec::new(),
            kb: None,
            kb_reveal: false,
            order: Vec::new(),
            mark: 0,
            focus: None,
            layouts: Vec::new(),
            drag: None,
            color_open: None,
            hsv: [0.0; 3],
            picker_shut: false,
            open: None,
            list_first: 0,
            list_before: None,
            list_marked: 0,
            over_list: false,
            recording: None,
            profile_name: String::new(),
            profile_problem: None,
            profile_ask: None,
            popup_row: None,
            reveal: false,
            closed: false,
            show_file: false,
        }
    }

    /// The dialog as a screenshot wants it: on a named page, with a
    /// trailing `+` opening that page's pop-up part, or `search:words`;
    /// `@pixels` after either scrolls the page.
    pub fn at(page: &str, cx: &Cx<'_>) -> Self {
        let mut st = Self::new();
        st.advanced = !page.eq_ignore_ascii_case("simple");
        if let Some(query) = page.strip_prefix("search:") {
            st.query = query.to_string();
            let mut input = TextInput::default();
            input.insert(query);
            st.focus = Some((Field::Search, input));
            return st;
        }
        // "name@120" starts scrolled down by that many pixels.
        let (page, scrolled) = page.split_once('@').map_or((page, 0.0), |(page, by)| (page, by.parse().unwrap_or(0.0)));
        st.scroll = scrolled * cx.s;
        let (name, open) = match page.strip_suffix('+') {
            Some(name) => (name, true),
            None => (page, false),
        };
        st.page = PAGES.iter().find(|(_, label, ..)| label.eq_ignore_ascii_case(name)).map_or(Page::Appearance, |(p, ..)| *p);
        st.reveal = open;
        if open {
            let list = |st: &mut Settings, drop| {
                st.open = Some(drop);
                st.focus = Some((Field::Filter, TextInput::default()));
            };
            match st.page {
                Page::Colors => {
                    st.color_open = Some(3);
                    st.hsv = rgb_to_hsv(color_now(3, cx.theme));
                }
                Page::Text => list(&mut st, Drop::TerminalFont),
                Page::Terminal => list(&mut st, Drop::Shell),
                Page::Agents => list(&mut st, Drop::Agent),
                Page::Appearance => list(&mut st, Drop::Shader(0)),
                Page::Keys => st.recording = Some(1),
                Page::Profiles | Page::Sessions => {}
            }
        }
        st
    }

    fn id(&mut self, ctl: Ctl) -> Id {
        self.hits.push(ctl);
        ID_BASE + (self.hits.len() - 1) as Id
    }

    /// The controls made since the last row, for the row being made.
    fn ids(&mut self) -> (usize, usize) {
        (std::mem::replace(&mut self.mark, self.hits.len()), self.hits.len())
    }

    fn ctl(&self, id: Id) -> Option<Ctl> {
        self.hits.get(id.checked_sub(ID_BASE)? as usize).copied()
    }

    /// Whether `at` is on the top band of the dialog and on none of its
    /// controls: where the window it is in is moved by.
    pub fn on_header(&self, frame: &Frame, at: (f32, f32), s: f32) -> bool {
        at.1 < 64.0 * s && frame.hit(at.0, at.1) == self.id_of(Ctl::Panel)
    }

    /// Where the window is moved from, as `on_header` finds it: the
    /// dialog's top band, and what is drawn over it.
    pub fn header(&self, frame: &Frame, size: (f32, f32), s: f32) -> (Vec<Rect>, Vec<Rect>) {
        let Some(panel) = self.id_of(Ctl::Panel) else { return (Vec::new(), Vec::new()) };
        let band = Rect { x: 0.0, y: 0.0, w: size.0, h: 64.0 * s };
        (frame.rect(panel).and_then(|r| r.within(&band)).into_iter().collect(), frame.above(panel))
    }

    fn id_of(&self, ctl: Ctl) -> Option<Id> {
        self.hits.iter().position(|c| *c == ctl).map(|i| ID_BASE + i as Id)
    }

    /// What the open list shows: its options matching what is typed,
    /// and last, where the list allows it, what is typed itself.
    fn choices(&self, cx: &Cx<'_>) -> Vec<(String, String)> {
        let Some(drop) = self.open else { return Vec::new() };
        let typed = match &self.focus {
            Some((Field::Filter, input)) => input.text().trim().to_string(),
            _ => String::new(),
        };
        let mut shown: Vec<(String, String)> = drop.options(cx).into_iter().filter(|(label, value)| found(&typed, label) || found(&typed, value)).collect();
        if drop.custom() && !typed.is_empty() && !shown.iter().any(|(label, value)| label.eq_ignore_ascii_case(&typed) || *value == typed) {
            shown.push((format!("Use \u{201c}{typed}\u{201d}"), typed));
        }
        shown
    }

    // ------------------------------------------------------------ input

    fn field_value(&self, field: Field, cx: &Cx<'_>) -> String {
        match field {
            Field::Search => self.query.clone(),
            Field::Filter => String::new(),
            Field::AgentRepo => cx.config.agent.repo.as_ref().map(|p| p.display().to_string()).unwrap_or_default(),
            Field::Profile => self.profile_name.clone(),
            Field::Color(i) => format!("#{:06x}", color_now(i, cx.theme)),
            Field::LayoutName(n) => self.layouts.get(n).map(|l| l.name.clone()).unwrap_or_default(),
            Field::TabDir(n, m) => self.layouts.get(n).and_then(|l| l.tabs.get(m)).and_then(|t| t.dir.as_ref()).map(|d| d.display().to_string()).unwrap_or_default(),
            Field::TabCommand(n, m) => self.layouts.get(n).and_then(|l| l.tabs.get(m)).and_then(|t| t.command.clone()).unwrap_or_default(),
        }
    }

    /// Leave the text field being edited, saving what was typed.
    fn commit(&mut self) -> Vec<Edit> {
        let Some((field, input)) = self.focus.take() else { return Vec::new() };
        let text = input.text().trim();
        match field {
            Field::AgentRepo if text.is_empty() => vec![unset(&["agent", "repo"])],
            Field::AgentRepo => vec![set(&["agent", "repo"], text)],
            Field::Color(i) => match parse_hex(text) {
                Some(rgb) => {
                    self.hsv = rgb_to_hsv(rgb);
                    vec![set(&color_path(i), format!("#{rgb:06x}"))]
                }
                None => Vec::new(), // not a colour: keep the old one
            },
            // Kept until Save is pressed: leaving the field saves nothing.
            Field::Profile => {
                self.profile_name = text.to_string();
                Vec::new()
            }
            Field::Search | Field::Filter => Vec::new(),
            // A layout needs a name no other has; one that will not do
            // leaves the name as it was.
            Field::LayoutName(n) => {
                let taken = self.layouts.iter().enumerate().any(|(other, l)| other != n && l.name == text);
                match self.layouts.get_mut(n) {
                    Some(layout) if !text.is_empty() && !text.starts_with('+') && !taken && layout.name != text => {
                        layout.name = text.to_string();
                        vec![layouts_edit(&self.layouts)]
                    }
                    _ => Vec::new(),
                }
            }
            Field::TabDir(n, m) | Field::TabCommand(n, m) => {
                let Some(tab) = self.layouts.get_mut(n).and_then(|l| l.tabs.get_mut(m)) else { return Vec::new() };
                let typed = (!text.is_empty()).then(|| text.to_string());
                let changed = match field {
                    Field::TabDir(..) => std::mem::replace(&mut tab.dir, typed.clone().map(std::path::PathBuf::from)) != typed.map(std::path::PathBuf::from),
                    _ => std::mem::replace(&mut tab.command, typed.clone()) != typed,
                };
                if changed { vec![layouts_edit(&self.layouts)] } else { Vec::new() }
            }
        }
    }

    fn pick_color(&mut self, ctl: Ctl) -> Vec<Edit> {
        let Some(i) = self.color_open else { return Vec::new() };
        match ctl {
            Ctl::Hue(n) => {
                self.hsv[0] = n as f32 * 360.0 / HUES as f32;
                if self.hsv[1] < 0.15 {
                    self.hsv[1] = 0.6; // a hue shows nothing on a grey
                }
                if self.hsv[2] < 0.15 {
                    self.hsv[2] = 0.8;
                }
            }
            Ctl::Shade(col, row) => (self.hsv[1], self.hsv[2]) = shade_at(col, row),
            _ => return Vec::new(),
        }
        vec![set(&color_path(i), format!("#{:06x}", hsv_to_rgb(self.hsv[0], self.hsv[1], self.hsv[2])))]
    }

    fn slide(&self, slider: Slider, frame: &Frame, pointer: (f32, f32), s: f32) -> Vec<Edit> {
        let Some(rect) = self.id_of(Ctl::Slider(slider)).and_then(|id| frame.rect(id)) else { return Vec::new() };
        let knob = 14.0 * s;
        let t = ((pointer.0 - rect.x - knob / 2.0) / (rect.w - knob).max(1.0)).clamp(0.0, 1.0);
        let (min, max, _) = slider.range();
        vec![slider.edit(min + (max - min) * t)]
    }

    /// Take choice number `n` of the open list.
    fn choose(&mut self, n: usize, cx: &Cx<'_>) -> Vec<Edit> {
        let edit = match (self.open, self.choices(cx).into_iter().nth(n)) {
            // An empty value is the default: say nothing in the file.
            (Some(drop), Some((_, value))) if value.is_empty() => vec![unset(drop.path())],
            (Some(drop), Some((_, value))) => vec![set(drop.path(), value)],
            _ => Vec::new(),
        };
        (self.open, self.focus) = (None, None);
        edit
    }

    /// Put the marked choice into effect and leave the list open: the
    /// arrow keys show each choice as they pass it.
    fn try_marked(&mut self, cx: &Cx<'_>) -> Vec<Edit> {
        let (Some(drop), Some((_, value))) = (self.open, self.choices(cx).into_iter().nth(self.list_marked)) else { return Vec::new() };
        let now = drop.value(cx);
        if value == now {
            return Vec::new();
        }
        self.list_before.get_or_insert_with(|| Slot::Drop(drop).changed(cx.config).then_some(now));
        vec![if value.is_empty() { unset(drop.path()) } else { set(drop.path(), value) }]
    }

    fn focus_field(&mut self, field: Field, cx: &Cx<'_>) {
        if !self.focus.as_ref().is_some_and(|(f, _)| *f == field) {
            let mut input = TextInput::default();
            input.insert(&self.field_value(field, cx));
            self.focus = Some((field, input));
        }
    }

    /// The left mouse button went down at `pointer`.
    pub fn press(&mut self, frame: &Frame, pointer: (f32, f32), cx: &Cx<'_>) -> Vec<Edit> {
        self.kb = None; // the mouse takes over from the keyboard
        let ctl = frame.hit(pointer.0, pointer.1).and_then(|id| self.ctl(id));
        self.act(ctl, Some((frame, pointer)), cx)
    }

    /// Work a control: with the mouse at a point of the frame, or from
    /// the keyboard.
    fn act(&mut self, ctl: Option<Ctl>, at: Option<(&Frame, (f32, f32))>, cx: &Cx<'_>) -> Vec<Edit> {
        let mut edits = Vec::new();
        // The colour picker closes on a click anywhere else.
        if let Some(open) = self.color_open
            && !matches!(ctl, Some(Ctl::Hue(_) | Ctl::Shade(..) | Ctl::PickerArea | Ctl::Swatch(_)))
            && ctl != Some(Ctl::Field(Field::Color(open)))
            && ctl != Some(Ctl::Reset(Slot::Color(open)))
            && (open < TEXT_COLORS || ctl != Some(Ctl::Scroll))
        {
            // A text colour keeps its row open; only the picker goes.
            self.picker_shut = open >= TEXT_COLORS;
            if open < TEXT_COLORS {
                self.color_open = None;
            }
        }
        // Clicking away from a text field finishes it, and closes a list.
        let keeps_field = |f: Field| ctl == Some(Ctl::Field(f)) || (f == Field::Filter && matches!(ctl, Some(Ctl::DropPick(_) | Ctl::ListArea | Ctl::Scroll)));
        if self.focus.as_ref().is_some_and(|(f, _)| !keeps_field(*f)) {
            edits.extend(self.commit());
            if !matches!(ctl, Some(Ctl::DropOpen(_))) {
                self.open = None;
            }
        }
        if !matches!(ctl, Some(Ctl::KeyAdd(_))) {
            self.recording = None;
        }
        // A click anywhere else takes back the question about deleting.
        let mut asked = None;
        let Some(ctl) = ctl else {
            self.profile_ask = None;
            return edits;
        };
        match ctl {
            Ctl::Close => self.closed = true,
            Ctl::Panel => {}
            Ctl::Page(_) | Ctl::Advanced(_) => {
                let (page, advanced) = match ctl {
                    Ctl::Page(page) => (page, self.advanced),
                    Ctl::Advanced(false) if self.page.simple_description().is_none() => (Page::Appearance, false),
                    _ => (self.page, ctl == Ctl::Advanced(true)),
                };
                *self = Settings { page, advanced, hits: std::mem::take(&mut self.hits), order: std::mem::take(&mut self.order), kb: at.is_none().then_some(ctl), ..Settings::new() };
            }
            Ctl::Theme(n) => {
                // A theme is a fresh start: single colours set before go.
                edits.push(set(&["theme", "name"], crate::theme::PRESETS[n].id));
                edits.extend((0..TEXT_COLORS).filter(|i| color_set(*i, cx.config)).map(|i| unset(&color_path(i))));
                if !cx.config.theme.palette.is_empty() {
                    edits.push(unset(&["theme", "palette"]));
                }
            }
            Ctl::Toggle(toggle) => edits.push(set(&toggle.path(), !toggle.get(cx.config))),
            Ctl::Slider(slider) => {
                if let Some((frame, pointer)) = at {
                    self.drag = Some(ctl);
                    edits.extend(self.slide(slider, frame, pointer, cx.s));
                }
            }
            Ctl::Step(slider, direction) => {
                let step = if slider == Slider::FontSize { 1.0 } else { slider.range().2 };
                edits.push(slider.edit(slider.get(cx.config) + step * direction as f32));
            }
            Ctl::Backdrop(backdrop) => edits.push(set(&["window", "backdrop"], format!("{backdrop:?}").to_lowercase())),
            Ctl::Choice(choice, n) => edits.extend(choice.options().into_iter().nth(n).map(|(_, value)| set(&choice.path(), value))),
            Ctl::Field(field) => self.focus_field(field, cx),
            Ctl::ClearSearch => {
                self.query.clear();
                self.focus = None;
                self.scroll = 0.0;
            }
            Ctl::Swatch(i) => {
                self.color_open = if self.color_open == Some(i) && !self.picker_shut { None } else { Some(i) };
                self.picker_shut = false;
                self.hsv = rgb_to_hsv(color_now(i, cx.theme));
                self.reveal = true;
            }
            Ctl::Reset(slot) => edits.push(unset(&slot.path())),
            Ctl::Hue(_) | Ctl::Shade(..) => {
                self.drag = Some(ctl);
                edits.extend(self.pick_color(ctl));
            }
            Ctl::DropOpen(drop) => {
                let opening = self.open != Some(drop);
                self.open = opening.then_some(drop);
                self.focus = opening.then(|| (Field::Filter, TextInput::default()));
                self.list_before = None;
                self.reveal = true;
                // Start at the value in effect.
                let now = drop.value(cx);
                self.list_marked = if opening { drop.options(cx).iter().position(|(_, value)| *value == now).unwrap_or(0) } else { 0 };
                self.list_first = (self.list_marked + 1).saturating_sub(LIST_ROWS);
            }
            Ctl::DropPick(n) => edits.extend(self.choose(n, cx)),
            Ctl::KeyAdd(n) => self.recording = if self.recording == Some(n) { None } else { Some(n) },
            Ctl::KeyRemove(n) => {
                if let Some(b) = cx.bindings.get(n) {
                    edits.extend(other_spellings(&b.chord, cx.config));
                    // A built-in shortcut is switched off; one the user added is taken out.
                    edits.push(if keys::is_default(&b.chord) { set(&["keys", &b.chord], "none") } else { unset(&["keys", &b.chord]) });
                }
            }
            Ctl::KeysReset => edits.push(unset(&["keys"])),
            Ctl::ProfileSave => {
                self.profile_problem = crate::profiles::name_problem(&self.profile_name);
                if self.profile_problem.is_none() {
                    edits.push(profile_edit("save", self.profile_name.trim()));
                    self.profile_name.clear();
                }
            }
            Ctl::LayoutAdd => {
                // A name no layout has yet.
                let name = (1..).map(|n| if n == 1 { "work".to_string() } else { format!("work {n}") }).find(|name| !self.layouts.iter().any(|l| l.name == *name)).unwrap_or_default();
                self.layouts.push(crate::config::LayoutConfig { name, tabs: vec![Default::default()] });
                edits.push(layouts_edit(&self.layouts));
            }
            Ctl::LayoutDelete(n) if n < self.layouts.len() => {
                self.layouts.remove(n);
                edits.push(layouts_edit(&self.layouts));
            }
            Ctl::LayoutTabAdd(n) if n < self.layouts.len() => {
                self.layouts[n].tabs.push(Default::default());
                edits.push(layouts_edit(&self.layouts));
            }
            Ctl::LayoutTabRemove(n, m) if self.layouts.get(n).is_some_and(|l| m < l.tabs.len()) => {
                self.layouts[n].tabs.remove(m);
                edits.push(layouts_edit(&self.layouts));
            }
            Ctl::LayoutDelete(_) | Ctl::LayoutTabAdd(_) | Ctl::LayoutTabRemove(..) => {}
            Ctl::Import(n) => {
                if let Some((_, file)) = cx.imports.get(n) {
                    edits.push(profile_edit("import", file));
                }
            }
            Ctl::ProfileLoad(n) | Ctl::ProfileUpdate(n) => {
                if let Some(profile) = cx.profiles.get(n) {
                    edits.push(profile_edit(if ctl == Ctl::ProfileLoad(n) { "load" } else { "save" }, &profile.name));
                }
            }
            // Deleting takes a second click on the same button.
            Ctl::ProfileDelete(n) if self.profile_ask == Some(n) => {
                if let Some(profile) = cx.profiles.get(n) {
                    edits.push(profile_edit("delete", &profile.name));
                }
            }
            Ctl::ProfileDelete(n) => asked = Some(n),
            Ctl::ShowFile => self.show_file = true,
            Ctl::ListArea | Ctl::PickerArea => {}
            Ctl::Scroll => {
                if let Some((frame, pointer)) = at {
                    self.drag = Some(ctl);
                    self.scroll_bar(frame, pointer);
                }
            }
        }
        self.profile_ask = asked;
        edits
    }

    /// The pointer moved with the button held.
    pub fn drag(&mut self, frame: &Frame, pointer: (f32, f32), cx: &Cx<'_>) -> Vec<Edit> {
        match self.drag {
            Some(Ctl::Slider(slider)) => self.slide(slider, frame, pointer, cx.s),
            Some(Ctl::Scroll) => {
                self.scroll_bar(frame, pointer);
                Vec::new()
            }
            Some(Ctl::Hue(_)) => match frame.hit(pointer.0, pointer.1).and_then(|id| self.ctl(id)) {
                Some(over @ Ctl::Hue(_)) => self.pick_color(over),
                _ => Vec::new(),
            },
            Some(Ctl::Shade(..)) => match frame.hit(pointer.0, pointer.1).and_then(|id| self.ctl(id)) {
                Some(over @ Ctl::Shade(..)) => self.pick_color(over),
                _ => Vec::new(),
            },
            _ => Vec::new(),
        }
    }

    /// Whether the next key press is taken as a new shortcut.
    pub fn recording(&self) -> bool {
        self.recording.is_some()
    }

    pub fn release(&mut self) {
        self.drag = None;
    }

    /// Whether a mouse drag is working a control.
    /// What an input method is composing for the field being typed in.
    pub fn preedit(&mut self, text: &str) {
        if let Some((_, input)) = &mut self.focus {
            input.preedit = text.to_string();
        }
    }

    /// The field being typed in, for an input method to show its
    /// candidates by.
    pub fn typing_at(&self, frame: &Frame) -> Option<Rect> {
        let (field, _) = self.focus.as_ref()?;
        frame.rect(self.id_of(Ctl::Field(*field))?)
    }

    pub fn dragging(&self) -> bool {
        self.drag.is_some()
    }

    /// The pointer moved; the wheel works the open list while over it,
    /// and the page everywhere else.
    pub fn hover(&mut self, frame: &Frame, pointer: (f32, f32)) {
        self.over_list = matches!(frame.hit(pointer.0, pointer.1).and_then(|id| self.ctl(id)), Some(Ctl::DropPick(_) | Ctl::ListArea | Ctl::Field(Field::Filter)));
    }

    /// Put the page where the scroll bar's thumb, centred on the pointer, says.
    fn scroll_bar(&mut self, frame: &Frame, pointer: (f32, f32)) {
        let (total, room) = self.extent;
        if let Some(track) = self.id_of(Ctl::Scroll).and_then(|id| frame.rect(id)) {
            self.scroll = ((pointer.1 - track.y) / track.h.max(1.0) * total - room / 2.0).clamp(0.0, (total - room).max(0.0));
        }
    }

    /// The wheel turned; positive `rows` is up.
    pub fn wheel(&mut self, rows: f32, cx: &Cx<'_>) {
        if self.open.is_some() && self.over_list {
            // A wheel turned sideways comes as no rows: nothing moves.
            if rows == 0.0 {
                return;
            }
            let max = self.choices(cx).len().saturating_sub(LIST_ROWS);
            self.list_first = (self.list_first as f32 - rows.signum() * rows.abs().ceil().max(1.0)).clamp(0.0, max as f32) as usize;
        } else {
            // Clamped to the page when it is next laid out.
            self.scroll = (self.scroll - rows * 64.0 * cx.s).max(0.0);
        }
    }

    /// A key went down. `code` and `mods` are the physical key, for
    /// recording shortcuts; `edit` and `text` are what it means in a
    /// text field.
    pub fn key(&mut self, code: Option<KeyCode>, mods: ModifiersState, edit: Option<EditKey>, text: Option<&str>, cx: &Cx<'_>) -> Vec<Edit> {
        if let Some(n) = self.recording {
            if edit == Some(EditKey::Escape) && mods.is_empty() {
                self.recording = None;
            } else if let Some(chord) = code.map(|code| Chord::new(code, mods)).filter(Chord::bindable).and_then(|c| c.config_text())
                && let Some((name, _)) = keys::actions().nth(n)
            {
                self.recording = None;
                let mut edits = other_spellings(&chord, cx.config);
                // Back to a built-in shortcut needs no entry of its own.
                edits.push(if keys::default_action(&chord) == Some(name) { unset(&["keys", &chord]) } else { set(&["keys", &chord], name) });
                return edits;
            }
            return Vec::new(); // a modifier on its own, or a key that cannot be bound
        }
        if code == Some(KeyCode::KeyF) && mods == ModifiersState::CONTROL {
            self.kb = None;
            return self.act(Some(Ctl::Field(Field::Search)), None, cx);
        }
        let typed = text.filter(|t| !t.is_empty() && t.chars().all(|c| !c.is_control()));
        let plain = !mods.control_key() && !mods.alt_key();
        if code == Some(KeyCode::Tab) && plain {
            // Tab leaves a field, saving it, and steps to the next control.
            let from = self.kb.or(match (&self.focus, self.open) {
                (Some((Field::Filter, _)), Some(drop)) => Some(Ctl::DropOpen(drop)),
                (Some((field, _)), _) => Some(Ctl::Field(*field)),
                _ => None,
            });
            let edits = self.commit();
            self.open = None;
            self.picker_shut = self.color_open.is_some_and(|i| i >= TEXT_COLORS);
            if !self.picker_shut {
                self.color_open = None;
            }
            let count = self.order.len();
            if count > 0 {
                let next = match (from.and_then(|ctl| self.order.iter().position(|o| *o == ctl)), mods.shift_key()) {
                    (None, false) => 0,
                    (None, true) => count - 1,
                    (Some(i), false) => (i + 1) % count,
                    (Some(i), true) => (i + count - 1) % count,
                };
                (self.kb, self.kb_reveal) = (Some(self.order[next]), true);
            }
            return edits;
        }
        if self.focus.is_none() {
            // The page moves with the paging keys.
            let (total, room) = self.extent;
            match (code, edit) {
                (Some(KeyCode::PageDown), _) => self.scroll += room * 0.9,
                (Some(KeyCode::PageUp), _) => self.scroll = (self.scroll - room * 0.9).max(0.0),
                (_, Some(EditKey::Home)) => self.scroll = 0.0,
                (_, Some(EditKey::End)) => self.scroll = total,
                _ => {}
            }
            // The control the keyboard is on: Enter or Space works it,
            // the arrows move a slider.
            if let Some(kb) = self.kb {
                let step = |slider: Slider| slider.range().2 * if slider.range().2 < 0.02 { 5.0 } else { 1.0 };
                match (kb, edit) {
                    (_, Some(EditKey::Enter)) => return self.act(Some(kb), None, cx),
                    _ if code == Some(KeyCode::Space) && plain => return self.act(Some(kb), None, cx),
                    (Ctl::Slider(slider), Some(EditKey::Left)) => return vec![slider.edit(slider.get(cx.config) - step(slider))],
                    (Ctl::Slider(slider), Some(EditKey::Right)) => return vec![slider.edit(slider.get(cx.config) + step(slider))],
                    _ => {}
                }
            }
            match (edit, typed) {
                (Some(EditKey::Escape), _) if self.color_open.is_some() => (self.color_open, self.picker_shut) = (None, false),
                (Some(EditKey::Escape), _) if !self.query.is_empty() => self.query.clear(),
                (Some(EditKey::Escape), _) => self.closed = true,
                // Typing anywhere starts a search.
                (None, Some(_)) if !mods.control_key() && !mods.alt_key() => self.focus_field(Field::Search, cx),
                _ => {}
            }
            if self.focus.is_none() {
                return Vec::new();
            }
        }
        let listing = self.open.is_some();
        let count = if listing { self.choices(cx).len() } else { 0 };
        let Some((field, input)) = &mut self.focus else { return Vec::new() };
        let field = *field;
        match edit {
            Some(EditKey::Escape) => {
                // What was typed is dropped; the search goes with its field.
                if field == Field::Search {
                    self.query.clear();
                }
                // What the arrow keys tried out is taken back.
                // A setting the file left alone is left out of it again.
                let back = match (self.open, self.list_before.take()) {
                    (Some(drop), Some(Some(before))) if !before.is_empty() => vec![set(drop.path(), before)],
                    (Some(drop), Some(_)) => vec![unset(drop.path())],
                    _ => Vec::new(),
                };
                (self.focus, self.open) = (None, None);
                return back;
            }
            Some(EditKey::Enter) if field == Field::Filter => return self.choose(self.list_marked, cx),
            // Enter in the name saves the profile.
            Some(EditKey::Enter) if field == Field::Profile => {
                self.commit();
                return self.act(Some(Ctl::ProfileSave), None, cx);
            }
            Some(EditKey::Enter) => return self.commit(),
            Some(EditKey::Up) if listing => self.list_marked = self.list_marked.saturating_sub(1),
            Some(EditKey::Down) if listing => self.list_marked = (self.list_marked + 1).min(count.saturating_sub(1)),
            Some(EditKey::Backspace) => input.backspace(),
            Some(EditKey::Delete) => input.delete(),
            Some(EditKey::Left) => input.left(),
            Some(EditKey::Right) => input.right(),
            Some(EditKey::Home) => input.home(),
            Some(EditKey::End) => input.end(),
            Some(EditKey::Up | EditKey::Down) => {}
            None => {
                if let Some(text) = typed {
                    input.insert(text);
                }
            }
        }
        let edited = !matches!(edit, Some(EditKey::Up | EditKey::Down | EditKey::Left | EditKey::Right | EditKey::Home | EditKey::End));
        match field {
            Field::Search if edited => {
                self.query = input.text().to_string();
                self.scroll = 0.0;
            }
            Field::Filter if edited => (self.list_first, self.list_marked) = (0, 0),
            // Keep the marked choice in view.
            Field::Filter => {
                self.list_first = self.list_first.min(self.list_marked).max((self.list_marked + 1).saturating_sub(LIST_ROWS));
                if matches!(edit, Some(EditKey::Up | EditKey::Down)) {
                    return self.try_marked(cx);
                }
            }
            _ => {}
        }
        Vec::new()
    }

    // ------------------------------------------------------------ drawing

    fn field(&mut self, field: Field, width: f32, placeholder: &str, icon: Option<&str>, cx: &Cx<'_>) -> El {
        let (s, t) = (cx.s, cx.theme);
        let id = self.id(Ctl::Field(field));
        let font = if matches!(field, Field::Search | Field::Filter) { Font::Ui } else { Font::Mono };
        let px = if font == Font::Mono { 12.0 * s } else { 12.5 * s };
        let mut el = ui::row().id(id).w(width).h(30.0 * s).pad(10.0 * s, 0.0).radius(6.0 * s).bg(t.sunken);
        if let Some(glyph) = icon {
            el = el.child(ui::text(glyph, 11.0 * s, t.text_dim).font(Font::Icons)).child(El::default().w(8.0 * s));
        }
        match &self.focus {
            Some((f, input)) if *f == field => {
                el = el.border(1.0, t.accent);
                if !input.before_caret().is_empty() {
                    el = el.child(ui::text(input.before_caret(), px, t.text).font(font).truncate_start());
                }
                // What an input method is composing, before it is text.
                if !input.preedit.is_empty() {
                    el = el.child(ui::text(input.preedit.as_str(), px, t.accent).font(font).truncate_start());
                }
                el = el.child(El::default().w((1.5 * s).round().max(1.0)).h(16.0 * s).bg(t.accent));
                if input.text().is_empty() && !input.preedit.is_empty() {
                } else if input.text().is_empty() {
                    el = el.child(El::default().w(3.0 * s)).child(ui::text(placeholder, px, t.text_dim).font(font).truncate());
                } else if !input.after_caret().is_empty() {
                    el = el.child(ui::text(input.after_caret(), px, t.text).font(font).truncate());
                }
            }
            _ => {
                let value = self.field_value(field, cx);
                el = el.border(1.0, t.panel_border).hover_bg(t.hover_strong);
                el = el.child(if value.is_empty() { ui::text(placeholder, px, t.text_dim).font(font).truncate() } else { ui::text(value, px, t.text).font(font).truncate() });
            }
        }
        el
    }

    fn toggle(&mut self, toggle: Toggle, cx: &Cx<'_>) -> El {
        let (s, t) = (cx.s, cx.theme);
        let on = toggle.get(cx.config);
        let knob = El::default().w(14.0 * s).h(14.0 * s).radius(7.0 * s).bg(if on { ui::rgb(0xffffff) } else { t.text_dim });
        let el = ui::row().id(self.id(Ctl::Toggle(toggle))).w(38.0 * s).h(20.0 * s).pad(3.0 * s, 0.0).radius(10.0 * s);
        let label = ui::text(if on { "On" } else { "Off" }, 12.0 * s, t.text_dim);
        let switch = if on { el.bg(t.accent).child(ui::spacer()).child(knob) } else { el.bg(t.hover_strong).border(1.0, t.panel_border).child(knob) };
        ui::row().gap(10.0 * s).child(label).child(switch)
    }

    fn slider(&mut self, slider: Slider, steps: bool, cx: &Cx<'_>) -> El {
        let (s, t) = (cx.s, cx.theme);
        let (min, max, _) = slider.range();
        let value = slider.get(cx.config).clamp(min, max);
        let (width, knob) = (180.0 * s, 14.0 * s);
        let filled = ((value - min) / (max - min) * (width - knob)).round();
        let track = ui::row()
            .id(self.id(Ctl::Slider(slider)))
            .w(width)
            .h(24.0 * s)
            .child(El::default().w(filled).h(4.0 * s).radius(2.0 * s).bg(t.accent))
            .child(El::default().w(knob).h(knob).radius(knob / 2.0).bg(if t.light { t.accent } else { ui::rgb(0xffffff) }))
            .child(El::default().grow().h(4.0 * s).radius(2.0 * s).bg(t.hover_strong));
        let number = ui::row().w(50.0 * s).h(24.0 * s).center().radius(5.0 * s).bg(t.sunken).child(ui::text(slider.show(value), 11.5 * s, t.text));
        let mut el = ui::row().gap(8.0 * s);
        if steps {
            el = el.child(self.icon_button(Ctl::Step(slider, -1), "\u{E738}", cx));
        }
        el = el.child(track);
        if steps {
            el = el.child(self.icon_button(Ctl::Step(slider, 1), "\u{E710}", cx));
        }
        el.child(number)
    }

    fn button(&mut self, ctl: Ctl, label: &str, cx: &Cx<'_>) -> El {
        let (s, t) = (cx.s, cx.theme);
        ui::row().id(self.id(ctl)).h(28.0 * s).pad(12.0 * s, 0.0).radius(6.0 * s).bg(t.hover).hover_bg(t.hover_strong).border(1.0, t.panel_border).child(ui::text(label, 12.0 * s, t.text))
    }

    fn icon_button(&mut self, ctl: Ctl, glyph: &str, cx: &Cx<'_>) -> El {
        let (s, t) = (cx.s, cx.theme);
        ui::row().id(self.id(ctl)).w(26.0 * s).h(26.0 * s).center().radius(6.0 * s).hover_bg(t.hover_strong).hover_fg(t.text).child(ui::text(glyph, 11.0 * s, t.text_dim).font(Font::Icons))
    }

    /// A setting's values side by side, the one in effect marked.
    fn choices_of(&mut self, choice: Choice, cx: &Cx<'_>) -> El {
        let (s, t) = (cx.s, cx.theme);
        let now = choice.value(cx.config);
        let mut all = ui::row().pad(2.0 * s, 0.0).h(30.0 * s).gap(2.0 * s).radius(7.0 * s).bg(t.sunken).border(1.0, t.panel_border);
        for (n, (label, value)) in choice.options().into_iter().enumerate() {
            let on = value == now;
            let mut option = ui::row().id(self.id(Ctl::Choice(choice, n))).h(24.0 * s).pad(11.0 * s, 0.0).gap(7.0 * s).radius(5.0 * s);
            // Cursor shapes are drawn as well as named.
            if choice == Choice::Cursor {
                let ink = if on { t.text } else { t.text_dim };
                let (w, h) = (8.0 * s, 15.0 * s);
                let shape = match n {
                    0 => El::default().w(w).h(h).bg(ink),
                    1 => ui::row().w(w).h(h).child(El::default().w(2.0 * s).h(h).bg(ink)),
                    _ => ui::col().w(w).h(h).child(ui::spacer()).child(El::default().h(2.0 * s).bg(ink)),
                };
                option = option.child(shape);
            }
            option = option.child(ui::text(label, 12.0 * s, if on { t.text } else { t.text_dim }));
            all = all.child(if on { option.bg(t.selected).border(1.0, t.accent) } else { option.hover_bg(t.hover) });
        }
        all
    }

    /// The closed form of a drop-down list: the value and a chevron.
    fn dropdown(&mut self, drop: Drop, cx: &Cx<'_>) -> El {
        let (s, t) = (cx.s, cx.theme);
        let now = drop.value(cx);
        // A font's value is already its label. Avoid copying every installed
        // family (twice) on each frame just to display the selected one.
        let label = match drop {
            Drop::TerminalFont | Drop::InterfaceFont => now,
            Drop::Shader(n) if now.is_empty() => Drop::empty_shader(n, cx.config).to_string(),
            Drop::Shader(_) => {
                let path = std::path::Path::new(&now);
                crate::effects::named(path).flatten().map(|e| e.name)
                    .or_else(|| cx.shaders.contains(&now).then(|| now.rsplit(['/', '\\']).next()).flatten())
                    .unwrap_or(&now).to_string()
            }
            _ => drop.options(cx).into_iter().find(|(_, value)| *value == now).map_or(now, |(label, _)| label),
        };
        let open = self.open == Some(drop);
        let closed = ui::row()
            .id(self.id(Ctl::DropOpen(drop)))
            .w(280.0 * s)
            .h(30.0 * s)
            .pad(10.0 * s, 0.0)
            .gap(8.0 * s)
            .radius(6.0 * s)
            .bg(t.sunken)
            .hover_bg(t.hover_strong)
            .border(1.0, if open { t.accent } else { t.panel_border })
            .child(ui::text(label, 12.5 * s, t.text).truncate())
            .child(ui::spacer())
            .child(ui::text(if open { "\u{E70E}" } else { "\u{E70D}" }, 9.0 * s, t.text_dim).font(Font::Icons));
        if open { closed.popup(self.list(drop, cx)) } else { closed }
    }

    /// The open list of a drop-down, which floats under it: a filter
    /// field over the choices.
    fn list(&mut self, drop: Drop, cx: &Cx<'_>) -> El {
        let (s, t) = (cx.s, cx.theme);
        let (choices, now) = (self.choices(cx), drop.value(cx));
        let width = 280.0 * s;
        let filter = self.field(Field::Filter, width, if drop.custom() { "Filter, or type your own" } else { "Type to filter" }, Some("\u{E721}"), cx);
        // A long list has a bar down its side that shows where in it one is.
        let long = choices.len() > LIST_ROWS;
        let row_w = if long { width - 10.0 * s } else { width };
        let mut list = ui::col().w(row_w).gap(1.0 * s);
        for (n, (label, value)) in choices.iter().enumerate().skip(self.list_first).take(LIST_ROWS) {
            let mut item = ui::row().id(self.id(Ctl::DropPick(n))).w(row_w).h(26.0 * s).pad(10.0 * s, 0.0).gap(8.0 * s).radius(5.0 * s).hover_bg(t.hover).child(ui::text(label.as_str(), 12.5 * s, t.text).truncate());
            if n == self.list_marked {
                item = item.bg(t.selected);
            }
            item = item.child(ui::spacer());
            // The command behind a name, where they differ.
            if value != label && !value.is_empty() && !label.starts_with("Use ") {
                item = item.child(ui::text(value.as_str(), 11.0 * s, t.text_dim).font(Font::Mono).truncate());
            }
            if *value == now {
                item = item.child(ui::text("\u{E73E}", 10.0 * s, t.accent).font(Font::Icons));
            }
            list = list.child(item);
        }
        if choices.is_empty() {
            list = list.child(ui::row().h(26.0 * s).pad(10.0 * s, 0.0).child(ui::text("Nothing matches", 12.0 * s, t.text_dim)));
        }
        let mut rows_and_bar = ui::row().w(width).child(list);
        if long {
            let track = LIST_ROWS as f32 * 27.0 * s - s;
            let thumb = (track * LIST_ROWS as f32 / choices.len() as f32).max(18.0 * s);
            let at = (track - thumb) * self.list_first as f32 / (choices.len() - LIST_ROWS) as f32;
            rows_and_bar = rows_and_bar.child(El::default().w(6.0 * s)).child(ui::col().w(4.0 * s).h(track).radius(2.0 * s).bg(t.sunken).child(El::default().h(at)).child(El::default().w(4.0 * s).h(thumb).radius(2.0 * s).bg(t.text_dim)));
        }
        let mut list = ui::col().w(width).gap(1.0 * s).child(filter).child(El::default().h(4.0 * s)).child(rows_and_bar);
        if long {
            list = list.child(ui::row().h(20.0 * s).pad(10.0 * s, 0.0).child(ui::text(format!("{} of {} \u{2014} scroll for more", (self.list_first + LIST_ROWS).min(choices.len()), choices.len()), 11.0 * s, t.text_dim)));
        }
        let rows = choices.len().clamp(1, LIST_ROWS) as f32;
        let h = (30.0 + 4.0 + rows * 27.0 + if choices.len() > LIST_ROWS { 21.0 } else { 0.0 } + 16.0 + 8.0) * s;
        ui::col().id(self.id(Ctl::ListArea)).h(h - 8.0 * s).pad(8.0 * s, 8.0 * s).radius(8.0 * s).bg(t.panel).border(1.0, t.accent).child(list)
    }

    /// A row of a page: what the setting is on the left, its control on
    /// the right, and a way back to the default when it was changed.
    fn item(&mut self, title: &str, about: &str, control: El, slot: Option<Slot>, cx: &Cx<'_>) -> Row {
        let (s, t) = (cx.s, cx.theme);
        let stacked = cx.window.0 < 840.0 * s;
        let h = if stacked { 98.0 } else { 62.0 } * s;
        // A setting the command line set for this run says so: the
        // control shows what is in force, and a change waits for a start
        // without the flag.
        let flag = slot.and_then(|slot| overridden_by(slot, cx.config));
        let line = match flag {
            Some(flag) => ui::text(format!("Set by {flag} on the command line, for this run only"), 11.5 * s, t.waiting),
            None => ui::text(about, 11.5 * s, t.text_dim),
        };
        let words = ui::col().grow().gap(3.0 * s)
            .child(ui::row().child(ui::text(title, 13.0 * s, t.text).bold().truncate()))
            .child(ui::row().child(line.truncate()));
        let mut controls = ui::row().gap(10.0 * s);
        if let Some(slot) = slot.filter(|slot| flag.is_none() && slot.changed(cx.config)) {
            controls = controls.child(self.icon_button(Ctl::Reset(slot), "\u{E7A7}", cx));
        }
        let card = if stacked {
            ui::col().pad(14.0 * s, 10.0 * s)
        } else {
            ui::row().pad(14.0 * s, 0.0).gap(10.0 * s)
        };
        let card = card.h(h - 6.0 * s).radius(8.0 * s).bg(t.raised).border(1.0, t.panel_border)
            .child(words).child(controls.child(control));
        let mut words = format!("{title} {about}");
        if !self.query.is_empty() && let Some(slot) = slot {
            words.push(' ');
            words.push_str(&slot.path().join("."));
        }
        Row { h, el: ui::col().h(h).child(card), words, heading: false, ids: self.ids() }
    }

    fn heading(title: &str, cx: &Cx<'_>) -> Row {
        let h = 32.0 * cx.s;
        Row { h, el: ui::row().h(h).pad(2.0 * cx.s, 0.0).child(ui::text(title, 13.0 * cx.s, cx.theme.text).bold()), words: String::new(), heading: true, ids: (0, 0) }
    }

    /// A line of plain explanation under a setting.
    fn note(text: &str, cx: &Cx<'_>) -> Row {
        let h = 26.0 * cx.s;
        Row { h, el: ui::row().h(h).pad(4.0 * cx.s, 0.0).gap(8.0 * cx.s).child(ui::text("\u{E946}", 11.0 * cx.s, cx.theme.text_dim).font(Font::Icons)).child(ui::text(text, 11.5 * cx.s, cx.theme.text_dim).truncate()), words: String::new(), heading: false, ids: (0, 0) }
    }

    /// The built-in themes, two or four to a row, each drawn in its own colours.
    fn themes(&mut self, rows: &mut Vec<Row>, cx: &Cx<'_>) {
        let (s, t) = (cx.s, cx.theme);
        let presets = &crate::theme::PRESETS;
        let chosen = cx.config.theme.name.as_deref().and_then(crate::theme::Preset::find).map_or(presets[0].id, |p| p.id);
        let customised = (0..ALL_COLORS).any(|i| color_set(i, cx.config));
        let columns = if cx.window.0 < 800.0 * s { 2 } else { 4 };
        for (line, group) in presets.chunks(columns).enumerate() {
            let mut cards = ui::row().gap(10.0 * s);
            for (offset, preset) in group.iter().enumerate() {
                let (n, look) = (line * columns + offset, preset.theme());
                let on = preset.id == chosen;
                let colour = |i: usize| ui::rgb(look.palette[i]);
                // A small terminal: a prompt, a command, and the named colours.
                let prompt = ui::row().gap(5.0 * s).child(ui::text("~/app", 9.5 * s, colour(4)).font(Font::Mono)).child(ui::text("$", 9.5 * s, colour(2)).font(Font::Mono)).child(ui::text("beacon", 9.5 * s, ui::rgb(look.term_fg)).font(Font::Mono));
                let dots = ui::row().gap(4.0 * s).children([1, 2, 3, 4, 5, 6].map(|i| El::default().w(9.0 * s).h(9.0 * s).radius(4.5 * s).bg(colour(i)))).child(ui::spacer()).child(El::default().w(26.0 * s).h(9.0 * s).radius(2.0 * s).bg(ui::rgb(look.selection)));
                let screen = ui::col().h(48.0 * s).pad(9.0 * s, 8.0 * s).gap(8.0 * s).bg(ui::rgb(look.term_bg)).child(prompt).child(dots);
                let tab = ui::row().h(16.0 * s).pad(6.0 * s, 0.0).gap(5.0 * s).bg(look.chrome).child(El::default().w(5.0 * s).h(5.0 * s).radius(2.5 * s).bg(look.accent)).child(El::default().w(30.0 * s).h(4.0 * s).radius(2.0 * s).bg(look.text_dim));
                let mut name = ui::row().h(28.0 * s).pad(9.0 * s, 0.0).gap(6.0 * s).child(ui::text(preset.name, 12.0 * s, if on { t.text } else { t.text_dim }));
                if on {
                    name = name.child(ui::spacer()).child(ui::text(if customised { "\u{E70F}" } else { "\u{E73E}" }, 10.0 * s, t.accent).font(Font::Icons));
                }
                let mut card = ui::col().id(self.id(Ctl::Theme(n))).grow().h(96.0 * s).radius(8.0 * s).bg(t.raised).hover_bg(t.hover_strong).child(El::default().h(2.0 * s)).child(ui::col().pad(2.0 * s, 0.0).child(tab).child(screen)).child(name);
                card = card.border(if on { 2.0 } else { 1.0 }, if on { t.accent } else { t.panel_border });
                cards = cards.child(card);
            }
            let h = 106.0 * s;
            let names: Vec<&str> = group.iter().map(|p| p.name).collect();
            rows.push(Row { h, el: ui::col().h(h).child(cards), words: format!("theme.name themes colour scheme {}", names.join(" ")), heading: false, ids: self.ids() });
        }
        if cx.config.given.is_some() {
            let file = cx.config.theme_file().unwrap_or_default();
            rows.push(Self::note(&format!("Another program gives the colours, over the theme chosen here: {}", file.display()), cx));
        }
        if customised {
            rows.push(Self::note("Choosing a theme resets custom colours. Edit them in Advanced under Colours.", cx));
        }
    }

    // Search always uses the complete pages, even from Simple.
    fn full_page(&self) -> bool {
        self.advanced || !self.query.trim().is_empty()
    }

    fn appearance(&mut self, cx: &Cx<'_>) -> Vec<Row> {
        let (s, t, c) = (cx.s, cx.theme, cx.config);
        let mut rows = vec![Self::heading("Theme", cx)];
        self.themes(&mut rows, cx);

        rows.push(Self::heading("Workspace", cx));
        let control = self.toggle(Toggle::FocusMode, cx);
        let shortcut = cx.bindings.iter().find(|b| b.action == crate::shell::Action::FocusMode);
        let hint = match shortcut {
            Some(b) => format!("Show only terminal panes. Press {} to toggle Focus.", b.label),
            None => "Show only terminal panes. Toggle Focus in the command palette.".into(),
        };
        rows.push(self.item("Launch in Focus mode", &hint, control, Some(Slot::Toggle(Toggle::FocusMode)), cx));
        let control = self.toggle(Toggle::VerticalTabs, cx);
        rows.push(self.item("Vertical tabs", "Start with tabs and split panes listed on the left", control, Some(Slot::Toggle(Toggle::VerticalTabs)), cx));
        let control = self.toggle(Toggle::StatusBar, cx);
        rows.push(self.item("Status bar", "Show the folder, pane controls and font size below the terminal", control, Some(Slot::Toggle(Toggle::StatusBar)), cx));
        rows.push(Self::heading("Window", cx));
        let control = self.slider(Slider::Opacity, false, cx);
        rows.push(self.item("Opacity", "Lower values make the window more transparent", control, Some(Slot::Slider(Slider::Opacity)), cx));
        if self.full_page() {
            let control = self.slider(Slider::TabOpacity, false, cx);
            rows.push(self.item("Active tab opacity", "How solid the highlight of the active tab is", control, Some(Slot::Slider(Slider::TabOpacity)), cx));
            let mut backdrops = ui::row().pad(2.0 * s, 0.0).h(30.0 * s).gap(2.0 * s).radius(7.0 * s).bg(t.sunken).border(1.0, t.panel_border);
            for (backdrop, label) in [(Backdrop::None, "None"), (Backdrop::Mica, "Mica"), (Backdrop::Acrylic, "Acrylic"), (Backdrop::Tabbed, "Tabbed")] {
                let on = c.window.backdrop == backdrop;
                let mut option = ui::row().id(self.id(Ctl::Backdrop(backdrop))).h(24.0 * s).pad(11.0 * s, 0.0).radius(5.0 * s).child(ui::text(label, 12.0 * s, if on { t.text } else { t.text_dim }));
                option = if on { option.bg(t.selected).border(1.0, t.accent) } else { option.hover_bg(t.hover) };
                backdrops = backdrops.child(option);
            }
            rows.push(self.item("Backdrop", "What Windows draws behind the window, seen when opacity is under 100%", backdrops, Some(Slot::Backdrop), cx));
            let control = self.slider(Slider::Padding, false, cx);
            rows.push(self.item("Padding", "Space between a pane's edge and its text", control, Some(Slot::Slider(Slider::Padding)), cx));
            let control = self.slider(Slider::Dim, false, cx);
            rows.push(self.item("Dim inactive panes", "How much split panes without keyboard focus are darkened", control, Some(Slot::Slider(Slider::Dim)), cx));
        }

        rows.push(Self::heading("Effects", cx));
        let control = self.toggle(Toggle::Shader, cx);
        rows.push(self.item("Shader effect", "Press Ctrl+F12 to toggle the effect", control, Some(Slot::Toggle(Toggle::Shader)), cx));
        // Three of them, each applied to what the one before it draws.
        for (n, (label, unset)) in [("Shader", "An effect that comes with Beacon, or a GLSL file of your own"), ("Second shader", "Another, applied on top of the first"), ("Third shader", "And one more, applied on top of those")].into_iter().enumerate() {
            if n > 0 && !self.full_page() {
                break;
            }
            let control = self.dropdown(Drop::Shader(n), cx);
            // The effect chosen says what it does.
            let about = cx.config.window.shader_slots()[n].and_then(|file| crate::effects::named(file)).flatten().map_or(unset, |e| e.about);
            rows.push(self.item(label, about, control, Some(Slot::Drop(Drop::Shader(n))), cx));
            if self.open == Some(Drop::Shader(n)) {
                self.popup_row = Some(rows.len() - 1);
            }
        }
        rows
    }

    /// The hex field and swatch of colour `i`.
    fn color_control(&mut self, i: usize, cx: &Cx<'_>) -> El {
        let (s, t) = (cx.s, cx.theme);
        let hex = self.field(Field::Color(i), 92.0 * s, "#rrggbb", None, cx);
        let open = self.color_open == Some(i);
        let mut swatch = El::default().id(self.id(Ctl::Swatch(i))).w(44.0 * s).h(26.0 * s).radius(6.0 * s).bg(ui::rgb(color_now(i, t))).border(if open { 2.0 } else { 1.0 }, if open { t.accent } else { t.panel_border });
        if open && !self.picker_shut {
            swatch = swatch.popup(self.picker(color_now(i, t), cx));
        }
        ui::row().gap(8.0 * s).child(hex).child(swatch)
    }

    fn colors(&mut self, cx: &Cx<'_>) -> Vec<Row> {
        let (s, t) = (cx.s, cx.theme);
        // First what most people come for: the colours of the text that
        // programs print, such as folders and links in a listing.
        let mut rows = vec![Self::heading("Text colours", cx), Self::listing(cx), Self::note("Programs choose among these sixteen colours; which one a folder or a link gets is the program's choice", cx)];
        let control = self.slider(Slider::Contrast, false, cx);
        rows.push(self.item("Keep text readable", "Text too close in colour to what it is on is made darker or lighter; 4.5 to 1 reads well", control, Some(Slot::Slider(Slider::Contrast)), cx));
        // The sixteen colours programs print text in,
        // each a tile that opens its colour under the row.
        for (line, title) in ["Normal", "Bright"].into_iter().enumerate() {
            let first = TEXT_COLORS + line * 8;
            let compact = cx.window.0 < 800.0 * s;
            let mut grid = ui::col().gap(8.0 * s);
            let mut tiles = ui::row().gap(8.0 * s);
            let mut words = format!("text colours palette ansi sixteen font folders directories files links errors warnings {title}");
            for i in first..first + 8 {
                let (name, open, changed) = (color_name(i), self.color_open == Some(i), color_set(i, cx.config));
                words.push(' ');
                words.push_str(&name);
                if !self.query.is_empty() {
                    words.push(' ');
                    words.push_str(&color_path(i).join("."));
                }
                if compact && i == first + 4 {
                    grid = grid.child(tiles);
                    tiles = ui::row().gap(8.0 * s);
                }
                // Shown as text on the terminal background, as it will be used.
                let sample = ui::row().h(30.0 * s).center().radius(5.0 * s).bg(ui::rgb(t.term_bg)).gap(6.0 * s).child(El::default().w(10.0 * s).h(10.0 * s).radius(5.0 * s).bg(ui::rgb(color_now(i, t)))).child(ui::text("Abc", 12.0 * s, ui::rgb(color_now(i, t))).font(Font::Mono));
                let label = name.strip_prefix("Bright ").map_or(name.clone(), action_label);
                let mut caption = ui::row().h(18.0 * s).center().gap(4.0 * s).child(ui::text(label, 11.0 * s, if open { t.text } else { t.text_dim }).truncate());
                if changed {
                    caption = caption.child(El::default().w(5.0 * s).h(5.0 * s).radius(2.5 * s).bg(t.accent));
                }
                // What programs mostly print in it.
                let usual = ui::row().h(14.0 * s).center().child(ui::text(USES[(i - TEXT_COLORS) % 8], 10.0 * s, t.text_dim).truncate());
                let tile = ui::col().id(self.id(Ctl::Swatch(i))).grow().pad(4.0 * s, 4.0 * s).gap(3.0 * s).radius(7.0 * s).hover_bg(t.hover_strong).border(if open { 2.0 } else { 1.0 }, if open { t.accent } else { t.panel_border }).child(sample).child(caption).child(usual);
                tiles = tiles.child(tile);
            }
            let h = if compact { 204.0 } else { 120.0 } * s;
            let card = ui::col().h(h - 6.0 * s).pad(14.0 * s, 9.0 * s).gap(7.0 * s).radius(8.0 * s).bg(t.raised).border(1.0, t.panel_border).child(ui::text(title, 12.0 * s, t.text)).child(grid.child(tiles));
            rows.push(Row { h, el: ui::col().h(h).child(card), words, heading: false, ids: self.ids() });
            if let Some(i) = self.color_open.filter(|i| (first..first + 8).contains(i)) {
                let control = self.color_control(i, cx);
                let mut detail = self.item(&color_name(i), "What programs get when they ask for this colour", control, Some(Slot::Color(i)), cx);
                detail.words.clear(); // goes with the row of tiles above it
                rows.push(detail);
                self.popup_row = Some(rows.len() - 1);
            }
        }
        rows.push(Self::heading("Window and terminal", cx));
        for (i, (_, name, about)) in COLORS.iter().enumerate() {
            let control = self.color_control(i, cx);
            rows.push(self.item(name, about, control, Some(Slot::Color(i)), cx));
            if self.color_open == Some(i) {
                self.popup_row = Some(rows.len() - 1);
            }
        }
        rows
    }

    /// A file listing as a shell would print it, in the theme's text
    /// colours: what the tiles below it change.
    fn listing(cx: &Cx<'_>) -> Row {
        let (s, t) = (cx.s, cx.theme);
        let ink = |n: usize| ui::rgb(t.palette[n]);
        let word = |text: &str, color: ui::Color| ui::text(text, 12.5 * s, color).font(Font::Mono);
        let plain = ui::rgb(t.term_fg);
        let mut lines = [
            vec![("~/app", ink(4)), (" $ ", ink(2)), ("ls", plain)],
            vec![("src/", ink(12)), ("  docs/", ink(12)), ("  build.exe", ink(10)), ("  latest", ink(14)), (" -> ", ink(8)), ("build.exe", ink(10)), ("  logo.png", ink(13)), ("  notes.txt", plain)],
            vec![("error:", ink(9)), (" no such file", plain), ("   warning:", ink(11)), (" unused", plain), ("   # a comment", ink(8))],
        ];
        if cx.window.0 < 820.0 * s {
            lines[1].truncate(4);
            lines[2].truncate(4);
        }
        let h = 92.0 * s;
        let card = ui::col().h(h - 6.0 * s).pad(16.0 * s, 10.0 * s).gap(5.0 * s).radius(8.0 * s).bg(ui::rgb(t.term_bg)).border(1.0, t.panel_border).children(lines.into_iter().map(|line| ui::row().children(line.into_iter().map(|(text, color)| word(text, color)))));
        Row { h, el: ui::col().h(h).child(card), words: "text colours folders directories files links errors warnings preview listing".into(), heading: false, ids: (0, 0) }
    }

    /// The colour picker, which floats under its swatch: a strip of
    /// hues over a grid of shades.
    fn picker(&mut self, now: u32, cx: &Cx<'_>) -> El {
        let (s, t) = (cx.s, cx.theme);
        let cell = (15.0 * s).round();
        let [h, sat, val] = self.hsv;
        let hue_now = ((h / 360.0 * HUES as f32).round() as u8) % HUES;
        let mut hues = ui::row();
        for n in 0..HUES {
            let mut c = El::default().id(self.id(Ctl::Hue(n))).w(cell).h(cell).bg(ui::rgb(hsv_to_rgb(n as f32 * 360.0 / HUES as f32, 0.85, 1.0)));
            if n == hue_now && sat > 0.05 {
                c = c.border(2.0, ui::rgb(0xffffff));
            }
            hues = hues.child(c);
        }
        let mut shades = ui::col();
        for row in 0..SHADE_ROWS {
            let mut line = ui::row();
            for col in 0..SHADE_COLS {
                let (cs, cv) = shade_at(col, row);
                let rgb = hsv_to_rgb(h, cs, cv);
                let mut c = El::default().id(self.id(Ctl::Shade(col, row))).w(cell).h(cell).bg(ui::rgb(rgb));
                if (cs - sat).abs() < 0.5 / SHADE_COLS as f32 && (cv - val).abs() < 0.07 || rgb == now {
                    c = c.border(2.0, if cv > 0.6 && cs < 0.5 { ui::rgb(0x000000) } else { ui::rgb(0xffffff) });
                }
                line = line.child(c);
            }
            shades = shades.child(line);
        }
        let grid = ui::col().gap(6.0 * s).child(hues).child(shades);
        ui::col().id(self.id(Ctl::PickerArea)).pad(10.0 * s, 9.0 * s).radius(8.0 * s).bg(t.panel).border(1.0, t.accent).child(grid)
    }

    /// A drop-down setting.
    fn choice(&mut self, drop: Drop, title: &str, about: &str, rows: &mut Vec<Row>, cx: &Cx<'_>) {
        let control = self.dropdown(drop, cx);
        rows.push(self.item(title, about, control, Some(Slot::Drop(drop)), cx));
        if self.open == Some(drop) {
            self.popup_row = Some(rows.len() - 1);
        }
    }

    fn text(&mut self, cx: &Cx<'_>) -> Vec<Row> {
        let (s, t) = (cx.s, cx.theme);
        let mut rows = vec![Self::heading("Terminal", cx)];
        self.choice(Drop::TerminalFont, "Font", "Fixed-width fonts installed on this computer", &mut rows, cx);
        let control = self.slider(Slider::FontSize, true, cx);
        rows.push(self.item("Size", "Ctrl+= and Ctrl+- change it for one window only", control, Some(Slot::Slider(Slider::FontSize)), cx));
        rows.last_mut().expect("just pushed").words.push_str(" font size");
        let control = self.slider(Slider::LineHeight, false, cx);
        rows.push(self.item("Line height", "The height of a line, as a multiple of the font size", control, Some(Slot::Slider(Slider::LineHeight)), cx));
        rows.last_mut().expect("just pushed").words.push_str(" spacing");
        // A sample in the terminal font, at its real size and line height.
        let px = (cx.config.font.size * s).clamp(8.0 * s, 30.0 * s);
        let line = (px * cx.config.font.line_height).round();
        let colour = |i: usize| ui::rgb(t.palette[i]);
        let sample = ui::col()
            .pad(14.0 * s, 10.0 * s)
            .radius(8.0 * s)
            .bg(ui::rgb(t.term_bg))
            .border(1.0, t.panel_border)
            .child(ui::row().h(line).gap(px * 0.6).child(ui::text("~/app", px, colour(4)).font(Font::Mono)).child(ui::text("$", px, colour(2)).font(Font::Mono)).child(ui::text("cargo build --release", px, ui::rgb(t.term_fg)).font(Font::Mono).truncate()))
            .child(ui::row().h(line).child(ui::text("0O 1lI| {}[]() -> => != <= \u{11f}\u{15f}\u{131} \u{65e5}\u{672c}\u{8a9e}", px, colour(3)).font(Font::Mono).truncate()));
        let height = line * 2.0 + 34.0 * s;
        rows.push(Row { h: height, el: ui::col().h(height).child(sample), words: "font sample preview".into(), heading: false, ids: self.ids() });
        if !self.full_page() {
            return rows;
        }
        rows.push(Self::heading("Interface", cx));
        self.choice(Drop::InterfaceFont, "Font", "Used for tabs, menus and this dialog", &mut rows, cx);
        rows
    }

    fn terminal(&mut self, cx: &Cx<'_>) -> Vec<Row> {
        let mut rows = vec![Self::heading("Shell", cx)];
        self.choice(Drop::Shell, "Shell", "Choose a shell or type a command for new tabs", &mut rows, cx);
        let control = self.toggle(Toggle::Integration, cx);
        rows.push(self.item("Follow the shell's directory", "New panes and agents inherit the current folder. Enables prompt navigation in new shells.", control, Some(Slot::Toggle(Toggle::Integration)), cx));
        rows.push(Self::heading("Cursor", cx));
        let control = self.choices_of(Choice::Cursor, cx);
        rows.push(self.item("Shape", "Programs can override this shape", control, Some(Slot::Choice(Choice::Cursor)), cx));
        let control = self.toggle(Toggle::Blink, cx);
        rows.push(self.item("Blink", "The cursor blinks while the pane has the keyboard", control, Some(Slot::Toggle(Toggle::Blink)), cx));
        if !self.full_page() {
            self.persistence(&mut rows, cx);
            return rows;
        }
        rows.push(Self::heading("History", cx));
        let control = self.choices_of(Choice::Scrollback, cx);
        rows.push(self.item("Scrollback", "Lines each pane keeps to scroll back through", control, Some(Slot::Choice(Choice::Scrollback)), cx));
        rows.push(Self::heading("Attention", cx));
        let control = self.choices_of(Choice::Bell, cx);
        rows.push(self.item("Bell", "When a program rings the bell, or an agent starts waiting for you", control, Some(Slot::Choice(Choice::Bell)), cx));
        rows.push(Self::heading("Updates", cx));
        let control = self.toggle(Toggle::Updates, cx);
        rows.push(self.item("Look for updates", "Once a day, ask GitHub whether a newer Beacon is out. Nothing is downloaded until you choose Update Beacon", control, Some(Slot::Toggle(Toggle::Updates)), cx));
        rows
    }

    fn persistence(&mut self, rows: &mut Vec<Row>, cx: &Cx<'_>) {
        rows.push(Self::heading("Sessions", cx));
        let control = self.toggle(Toggle::Persist, cx);
        rows.push(self.item("Keep shells running", "Restore running shells when you reopen Beacon", control, Some(Slot::Toggle(Toggle::Persist)), cx));
        rows.push(Self::note("Applies to shells started from now on. Closing a tab or pane still ends its shell.", cx));
    }

    fn sessions(&mut self, cx: &Cx<'_>) -> Vec<Row> {
        let s = cx.s;
        // The file's layouts, unless one of them is being typed into.
        if !matches!(self.focus, Some((Field::LayoutName(_) | Field::TabDir(..) | Field::TabCommand(..), _))) {
            self.layouts = cx.config.layout.clone();
        }
        let mut rows = Vec::new();
        self.persistence(&mut rows, cx);
        rows.push(Self::heading("Layouts", cx));
        rows.push(Self::note("A new session of a layout\u{2019}s name opens with its tabs: from the list of sessions, or beacon --session <name>.", cx));
        for n in 0..self.layouts.len() {
            let tabs = self.layouts[n].tabs.len();
            let name = ui::row().gap(8.0 * s).child(self.field(Field::LayoutName(n), if cx.window.0 < 720.0 * s { 150.0 } else { 200.0 } * s, "a name, such as api", None, cx)).child(self.button(Ctl::LayoutTabAdd(n), "Add a tab", cx)).child(self.button(Ctl::LayoutDelete(n), "Delete", cx));
            let about = if tabs == 1 { "A session of this name starts with 1 tab".to_string() } else { format!("A session of this name starts with {tabs} tabs") };
            rows.push(self.item("Layout", &about, name, None, cx));
            for m in 0..tabs {
                let tab = ui::row().gap(8.0 * s).child(self.field(Field::TabDir(n, m), if cx.window.0 < 720.0 * s { 150.0 } else { 210.0 } * s, "where: a folder, ~ for home", None, cx)).child(self.field(Field::TabCommand(n, m), 170.0 * s, "runs: the shell", None, cx)).child(self.icon_button(Ctl::LayoutTabRemove(n, m), "\u{E711}", cx));
                rows.push(self.item(&format!("Tab {}", m + 1), "", tab, None, cx));
            }
        }
        let h = 44.0 * s;
        let add = self.button(Ctl::LayoutAdd, "Add a layout", cx);
        rows.push(Row { h, el: ui::row().h(h).pad(2.0 * s, 0.0).child(add), words: "layout add session tabs".into(), heading: false, ids: self.ids() });
        rows
    }

    fn agents(&mut self, cx: &Cx<'_>) -> Vec<Row> {
        let mut rows = vec![Self::heading("New agents", cx)];
        self.choice(Drop::Agent, "Agent", "What a new agent runs, in its own worktree. Pick one, or type a command", &mut rows, cx);
        let control = self.field(Field::AgentRepo, 280.0 * cx.s, "where Beacon was started", None, cx);
        rows.push(self.item("Repository", "The repository agents started from the window work on", control, Some(Slot::Repo), cx));
        rows.push(Self::note("An agent named fix-login works on the branch agent/fix-login, in a folder beside the repository.", cx));
        rows.push(Self::note("Beacon never deletes a worktree or a branch.", cx));
        rows
    }

    fn profiles(&mut self, cx: &Cx<'_>) -> Vec<Row> {
        let (s, t) = (cx.s, cx.theme);
        let mut rows = vec![Self::heading("Save", cx)];
        let save = ui::row().gap(8.0 * s).child(self.field(Field::Profile, 220.0 * s, "a name, such as Work", None, cx)).child(self.button(Ctl::ProfileSave, "Save", cx));
        rows.push(self.item("Save these settings as a profile", "Everything as it is now: theme, colours, fonts, shell, shortcuts", save, None, cx));
        if let Some(problem) = self.profile_problem {
            rows.push(Self::note(problem, cx));
        }
        rows.push(Self::heading("Saved profiles", cx));
        if cx.profiles.is_empty() {
            rows.push(Self::note("No profiles yet. Save one above, then come back to it at any time.", cx));
        }
        for (n, profile) in cx.profiles.iter().enumerate() {
            let last = profile.name == crate::profiles::LAST;
            let mut buttons = ui::row().gap(8.0 * s);
            if profile.in_use {
                buttons = buttons.child(ui::row().h(24.0 * s).pad(9.0 * s, 0.0).radius(12.0 * s).bg(t.selected).child(ui::text("In use", 11.0 * s, t.text)));
            } else {
                buttons = buttons.child(self.button(Ctl::ProfileLoad(n), "Load", cx));
                if !last {
                    buttons = buttons.child(self.button(Ctl::ProfileUpdate(n), "Save over", cx));
                }
            }
            let asking = self.profile_ask == Some(n);
            buttons = buttons.child(self.button(Ctl::ProfileDelete(n), if asking { "Really delete?" } else { "Delete" }, cx));
            let about = if last { "What the settings were before the last profile was loaded" } else if profile.in_use { "The settings are this profile, unchanged" } else { "Load replaces the settings with this profile" };
            rows.push(self.item(&profile.name, about, buttons, None, cx));
        }
        rows.push(Self::note("Loading a profile keeps what the settings were as \u{201c}Last settings\u{201d}.", cx));
        rows.push(Self::heading("From another terminal", cx));
        for (n, (name, file)) in cx.imports.iter().enumerate() {
            let control = self.button(Ctl::Import(n), "Import", cx);
            rows.push(self.item(&format!("Import from {name}"), file, control, None, cx));
        }
        rows.push(Self::note(if cx.imports.is_empty() { "No settings of Windows Terminal, Alacritty, Ghostty or kitty were found on this computer." } else { "Brings over the colours, the font, the opacity, the padding and the shortcuts Beacon has too. What the settings were is kept as \u{201c}Last settings\u{201d}." }, cx));
        rows.push(Self::note("beacon --profile Work opens a window on a profile without changing the settings.", cx));
        rows
    }

    fn keys(&mut self, cx: &Cx<'_>) -> Vec<Row> {
        let (s, t) = (cx.s, cx.theme);
        let reset = self.button(Ctl::KeysReset, "Restore the built-in shortcuts", cx);
        let top = 44.0 * s;
        let mut rows = vec![Row { h: top, el: ui::row().h(top).pad(2.0 * s, 0.0).child(ui::text("Click + and press the keys to add a shortcut. \u{00d7} removes one.", 12.0 * s, t.text_dim).truncate()).child(ui::spacer()).child(reset), words: String::new(), heading: true, ids: self.ids() }];
        for (n, (name, action)) in keys::actions().enumerate() {
            let label = action_label(name);
            let h = 44.0 * s;
            let mut line = ui::row().h(h - 6.0 * s).pad(14.0 * s, 0.0).gap(6.0 * s).radius(8.0 * s).bg(t.raised).border(1.0, t.panel_border).child(ui::text(label.as_str(), 13.0 * s, t.text)).child(ui::spacer());
            let mut words = format!("shortcut key {label}");
            for (b, binding) in cx.bindings.iter().enumerate().filter(|(_, b)| b.action == action) {
                let remove = ui::row().id(self.id(Ctl::KeyRemove(b))).w(18.0 * s).h(18.0 * s).center().radius(4.0 * s).hover_bg(t.hover_strong).hover_fg(t.text).child(ui::text("\u{E711}", 7.5 * s, t.text_dim).font(Font::Icons));
                line = line.child(ui::row().h(24.0 * s).pad(8.0 * s, 0.0).gap(6.0 * s).radius(5.0 * s).bg(t.sunken).border(1.0, t.panel_border).child(ui::text(binding.label.as_str(), 11.5 * s, t.text)).child(remove));
                words.push(' ');
                words.push_str(&binding.label);
            }
            line = line.child(if self.recording == Some(n) {
                ui::row().id(self.id(Ctl::KeyAdd(n))).h(24.0 * s).pad(10.0 * s, 0.0).radius(5.0 * s).bg(t.selected).border(1.0, t.accent).child(ui::text("Press keys\u{2026} Esc cancels", 11.5 * s, t.text))
            } else {
                self.icon_button(Ctl::KeyAdd(n), "\u{E710}", cx)
            });
            rows.push(Row { h, el: ui::col().h(h).child(line), words, heading: false, ids: self.ids() });
        }
        rows
    }

    fn page_rows(&mut self, page: Page, cx: &Cx<'_>) -> Vec<Row> {
        match page {
            Page::Appearance => self.appearance(cx),
            Page::Colors => self.colors(cx),
            Page::Text => self.text(cx),
            Page::Terminal => self.terminal(cx),
            Page::Sessions => self.sessions(cx),
            Page::Agents => self.agents(cx),
            Page::Profiles => self.profiles(cx),
            Page::Keys => self.keys(cx),
        }
    }

    /// The settings of every page that match the search, under the
    /// names of their pages. Returns the rows and how many matched.
    fn search_rows(&mut self, cx: &Cx<'_>) -> (Vec<Row>, usize) {
        let query = self.query.clone();
        let (mut rows, mut count, mut popup) = (Vec::new(), 0, None);
        for (page, name, ..) in PAGES {
            let mut first = true;
            let mut keeping = false;
            self.popup_row = None;
            let page_rows = self.page_rows(page, cx);
            let page_popup = self.popup_row.take();
            for (n, row) in page_rows.into_iter().enumerate() {
                if row.heading {
                    keeping = false;
                    continue;
                }
                // A row without words of its own goes with the one before it.
                if !row.words.is_empty() {
                    keeping = found(&query, &format!("{name} {}", row.words));
                    count += keeping as usize;
                }
                if keeping {
                    if std::mem::take(&mut first) {
                        rows.push(Self::heading(name, cx));
                    }
                    if page_popup == Some(n) {
                        popup = Some(rows.len());
                    }
                    rows.push(row);
                }
            }
        }
        self.popup_row = popup;
        (rows, count)
    }

    /// Lay the dialog out for this frame. Element ids in the result are
    /// only good until the next call.
    pub fn tree(&mut self, cx: &Cx<'_>) -> El {
        let (s, t) = (cx.s, cx.theme);
        self.hits.clear();
        let panel_id = self.id(Ctl::Panel);
        // The dialog fills what it is given: a window of its own.
        let width = cx.window.0.max(320.0 * s);
        let height = cx.window.1.max(200.0 * s);
        let searching = !self.query.trim().is_empty();

        // Left: the name, the search box and the pages.
        let search = self.field(Field::Search, 172.0 * s, "Search all settings", Some("\u{E721}"), cx);
        let mut side = ui::col().w(196.0 * s).pad(12.0 * s, 4.0 * s).gap(2.0 * s).child(search).child(El::default().h(8.0 * s));
        let mut modes = ui::row().h(34.0 * s).pad(3.0 * s, 0.0).gap(2.0 * s).radius(8.0 * s).bg(t.panel).border(1.0, t.panel_border);
        for (advanced, label) in [(false, "Simple"), (true, "Advanced")] {
            let on = self.advanced == advanced;
            let button = ui::row().id(self.id(Ctl::Advanced(advanced))).grow().center().h(28.0 * s).radius(6.0 * s)
                .child(ui::text(label, 12.0 * s, if on { t.text } else { t.text_dim }));
            modes = modes.child(if on { button.bg(t.selected).border(1.0, t.accent) } else { button.hover_bg(t.hover) });
        }
        side = side.child(modes).child(El::default().h(10.0 * s));
        let advanced = self.advanced;
        let pages = PAGES.into_iter().filter(|(page, ..)| advanced || page.simple_description().is_some());
        let footer_h = if height < 460.0 * s { 0.0 } else { 40.0 };
        let nav_h = ((height / s - 166.0 - footer_h) / 8.0 - 2.0).clamp(27.0, 36.0);
        for (page, label, glyph, _) in pages.clone() {
            let on = page == self.page && !searching;
            let mut item = ui::row().id(self.id(Ctl::Page(page))).h(nav_h * s).pad(4.0 * s, 0.0).gap(8.0 * s).radius(6.0 * s)
                .child(El::default().w(3.0 * s).h(16.0 * s).radius(1.5 * s).bg(if on { t.accent } else { [0.0; 4] }))
                .child(ui::text(glyph, 13.0 * s, if on { t.accent } else { t.text_dim }).font(Font::Icons)).child(ui::text(label, 13.0 * s, if on { t.text } else { t.text_dim }));
            item = if on { item.bg(t.selected) } else { item.hover_bg(t.hover).hover_fg(t.text) };
            side = side.child(item);
        }

        // Right: the rows of the page, or of the search.
        self.popup_row = None;
        self.mark = self.hits.len();
        let (rows, title, about) = if searching {
            let (rows, count) = self.search_rows(cx);
            let about = match count {
                0 => format!("Nothing matches \u{201c}{}\u{201d}", self.query.trim()),
                1 => "1 setting".to_string(),
                n => format!("{n} settings"),
            };
            (rows, "Search", about)
        } else {
            let (_, title, _, about) = PAGES.iter().find(|(p, ..)| *p == self.page).copied().unwrap_or(PAGES[0]);
            let about = if advanced { about } else { self.page.simple_description().unwrap_or(about) };
            (self.page_rows(self.page, cx), title, about.to_string())
        };
        // The page is as tall as its rows, and shown through a window
        // of the dialog's height, moved by the scroll position.
        let edge = 10.0 * s;
        let room = (height - 64.0 * s - 40.0 * s - 2.0).max(1.0);
        let total = rows.iter().map(|r| r.h).sum::<f32>() + 2.0 * edge;
        let furthest = (total - room).max(0.0);
        // The setting whose picker or list was just opened is brought
        // into view; what opened floats beside it.
        if std::mem::take(&mut self.reveal)
            && let Some(popup) = self.popup_row.filter(|n| *n < rows.len())
        {
            let top = edge + rows[..popup].iter().map(|r| r.h).sum::<f32>();
            self.scroll = self.scroll.max(top + rows[popup].h + edge - room).min(top - edge);
        }
        // What Tab steps through: the search box and the pages, the
        // controls of the rows, then the buttons at the bottom and top.
        let mut order = vec![Ctl::Field(Field::Search), Ctl::Advanced(false), Ctl::Advanced(true)];
        order.extend(pages.map(|(page, ..)| Ctl::Page(page)));
        if searching {
            order.push(Ctl::ClearSearch);
        }
        for ctl in rows.iter().flat_map(|r| &self.hits[r.ids.0..r.ids.1]) {
            let stop = matches!(ctl, Ctl::Theme(_) | Ctl::Toggle(_) | Ctl::Slider(_) | Ctl::Backdrop(_) | Ctl::Choice(..) | Ctl::Field(Field::AgentRepo | Field::Profile | Field::Color(_) | Field::LayoutName(_) | Field::TabDir(..) | Field::TabCommand(..)) | Ctl::LayoutAdd | Ctl::LayoutDelete(_) | Ctl::LayoutTabAdd(_) | Ctl::LayoutTabRemove(..) | Ctl::Import(_) | Ctl::ProfileSave | Ctl::ProfileLoad(_) | Ctl::ProfileUpdate(_) | Ctl::ProfileDelete(_) | Ctl::Swatch(_) | Ctl::Reset(_) | Ctl::DropOpen(_) | Ctl::KeyAdd(_) | Ctl::KeyRemove(_) | Ctl::KeysReset);
            if stop && !order.contains(ctl) {
                order.push(*ctl);
            }
        }
        order.extend([Ctl::ShowFile, Ctl::Close]);
        self.order = order;
        // The control Tab moved to is brought into view.
        if std::mem::take(&mut self.kb_reveal)
            && let Some(kb) = self.kb
            && let Some(n) = rows.iter().position(|r| self.hits[r.ids.0..r.ids.1].contains(&kb))
        {
            let top = edge + rows[..n].iter().map(|r| r.h).sum::<f32>();
            self.scroll = self.scroll.max(top + rows[n].h + edge - room).min(top - edge);
        }
        self.scroll = self.scroll.clamp(0.0, furthest).round();
        self.extent = (total, room);
        // Keep the complete keyboard order and scroll extent, but send only
        // visible rows to the layout engine. Preserve partially clipped rows.
        let mut top = edge;
        let mut content = ui::col().grow().scroll(self.scroll);
        let mut first = true;
        for row in rows {
            if top >= self.scroll + room { break; }
            if top + row.h > self.scroll {
                if std::mem::take(&mut first) {
                    content = content.child(El::default().h(top));
                }
                content = content.child(row.el);
            }
            top += row.h;
        }
        // The scroll bar: click or drag anywhere on it.
        let mut bar = ui::col().w(10.0 * s).h(room);
        if furthest > 0.0 {
            let length = (room / total * room).round().max(28.0 * s).min(room);
            let top = ((room - length) * self.scroll / furthest).round();
            let dragging = self.drag == Some(Ctl::Scroll);
            let thumb = El::default().w(4.0 * s).h(length).radius(2.0 * s).bg(if dragging { t.text_dim } else { t.hover_strong });
            bar = bar.id(self.id(Ctl::Scroll)).child(El::default().h(top)).child(ui::row().h(length).child(ui::spacer()).child(thumb).child(El::default().w(2.0 * s)));
        }
        let body = ui::row().grow().child(El::default().w(22.0 * s)).child(content.fill_h()).child(El::default().w(6.0 * s)).child(ui::col().fill_h().child(bar)).child(El::default().w(6.0 * s));

        let close = ui::row().id(self.id(Ctl::Close)).w(30.0 * s).h(30.0 * s).center().radius(6.0 * s).hover_bg(t.hover_strong).hover_fg(t.text).child(ui::text("\u{E8BB}", 10.0 * s, t.text_dim).font(Font::Icons));
        let mut heading = ui::row().h(64.0 * s).pad(24.0 * s, 0.0).gap(12.0 * s).child(ui::col().grow().gap(4.0 * s).child(ui::text(title, 20.0 * s, t.text).bold()).child(ui::row().child(ui::text(about, 11.5 * s, t.text_dim).truncate())));
        if searching {
            heading = heading.child(self.button(Ctl::ClearSearch, "Clear search", cx));
        }
        let header = heading.child(close);
        let show = self.button(Ctl::ShowFile, "Show in folder", cx);
        let footer = ui::row().h(40.0 * s).pad(24.0 * s, 0.0).gap(8.0 * s).child(ui::text("\u{E73E}", 10.0 * s, t.accent).font(Font::Icons)).child(ui::text("Saved as you go to", 11.0 * s, t.text_dim)).child(ui::text(cx.file, 11.0 * s, t.text_dim).font(Font::Mono).truncate()).child(ui::spacer()).child(show);

        let line = || El::default().bg(t.panel_border);
        let brand = ui::row().h(64.0 * s).pad(22.0 * s, 0.0).gap(10.0 * s).child(ui::text("\u{E713}", 15.0 * s, t.accent).font(Font::Icons)).child(ui::text("Settings", 15.0 * s, t.text).bold());
        let version = ui::row().h(40.0 * s).pad(22.0 * s, 0.0).child(ui::text(concat!("Beacon ", env!("CARGO_PKG_VERSION")), 11.0 * s, t.text_dim));
        let left = ui::col().bg(t.sunken).child(brand).child(side.grow());
        let left = if footer_h > 0.0 { left.child(version) } else { left };
        let right = ui::col().grow().child(header).child(line().h(1.0)).child(body).child(line().h(1.0)).child(footer);
        let panel = ui::row().id(panel_id).w(width).h(height).bg(t.panel).border(1.0, t.panel_border).child(left.fill_h()).child(line().w(1.0).fill_h()).child(right.fill_h());
        let root = ui::col().child(panel);
        match self.kb.and_then(|kb| self.id_of(kb)) {
            Some(id) => root.ring(id, t.accent),
            None => root,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The dialog laid out in a window, driven as the mouse and keyboard would.
    struct Rig {
        st: Settings,
        config: Config,
        theme: Theme,
        bindings: Vec<Binding>,
        mono: Vec<String>,
        all: Vec<String>,
        shells: Vec<(String, String)>,
        shaders: Vec<String>,
        profiles: Vec<crate::profiles::Profile>,
        imports: Vec<(String, String)>,
        fonts: Fonts,
        glyphs: beacon_render::Glyphs,
        frame: Frame,
    }

    macro_rules! cx {
        ($r:ident) => {
            Cx { s: 1.0, theme: &$r.theme, config: &$r.config, window: (940.0, 680.0), bindings: &$r.bindings, mono_fonts: &$r.mono, all_fonts: &$r.all, fonts: &$r.fonts, shells: &$r.shells, shaders: &$r.shaders, profiles: &$r.profiles, imports: &$r.imports, file: "config.toml" }
        };
    }

    const NO_MODS: ModifiersState = ModifiersState::empty();

    impl Rig {
        fn new() -> Self {
            let config = Config::default();
            let names = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
            let mut rig = Rig {
                st: Settings { advanced: true, ..Settings::new() },
                theme: config.theme(),
                bindings: keys::Keymap::new(&config.keys).0.bindings(),
                config,
                mono: names(&["Cascadia Mono", "Consolas", "Courier New"]),
                all: names(&["Arial", "Cascadia Mono", "Consolas", "Courier New", "Segoe UI"]),
                shells: vec![("PowerShell 7".into(), "pwsh.exe".into()), ("Command Prompt".into(), "cmd.exe".into())],
                shaders: names(&["shaders/glow.glsl"]),
                profiles: Vec::new(),
                imports: vec![("Windows Terminal".to_string(), r"C:\Users\me\settings.json".to_string())],
                fonts: Fonts::platform_default(),
                glyphs: beacon_render::Glyphs::new(16.0, Fonts::platform_default()),
                frame: Frame::default(),
            };
            rig.layout();
            rig
        }

        fn layout(&mut self) {
            let tree = self.st.tree(&cx!(self));
            self.frame = ui::render(&tree, (1200.0, 780.0), None, &mut self.glyphs, &mut Vec::new());
        }

        /// Take the config as the file would now hold it.
        fn load(&mut self, file: &str) {
            self.config = Config::parse(file).unwrap();
            self.theme = self.config.theme();
            self.bindings = keys::Keymap::new(&self.config.keys).0.bindings();
            self.layout();
        }

        /// Where a control is, as a fraction across it and half way down.
        fn point(&self, ctl: Ctl, across: f32) -> (f32, f32) {
            let rect = self.st.id_of(ctl).and_then(|id| self.frame.rect(id)).unwrap_or_else(|| panic!("{ctl:?} is not on the page"));
            (rect.x + rect.w * across, rect.y + rect.h / 2.0)
        }

        /// Whether a control is in view.
        fn shown(&self, ctl: Ctl) -> bool {
            self.st.id_of(ctl).and_then(|id| self.frame.rect(id)).is_some()
        }

        /// Turn the wheel until a control is in view.
        fn scroll_to(&mut self, ctl: Ctl) {
            for _ in 0..60 {
                if self.shown(ctl) {
                    return;
                }
                self.st.wheel(-1.0, &cx!(self));
                self.layout();
            }
            panic!("{ctl:?} never came into view");
        }

        fn click(&mut self, ctl: Ctl) -> Vec<Edit> {
            self.scroll_to(ctl);
            let at = self.point(ctl, 0.5);
            let edits = self.st.press(&self.frame, at, &cx!(self));
            self.st.release();
            self.layout();
            edits
        }

        fn key(&mut self, code: Option<KeyCode>, mods: ModifiersState, edit: Option<EditKey>, text: Option<&str>) -> Vec<Edit> {
            let edits = self.st.key(code, mods, edit, text, &cx!(self));
            self.layout();
            edits
        }

        fn press_key(&mut self, edit: EditKey) -> Vec<Edit> {
            self.key(None, NO_MODS, Some(edit), None)
        }

        fn type_text(&mut self, text: &str) {
            assert!(self.key(None, NO_MODS, None, Some(text)).is_empty());
        }
    }

    #[test]
    fn a_setting_the_command_line_set_says_so() {
        let mut config = Config::default();
        assert_eq!(overridden_by(Slot::Slider(Slider::Opacity), &config), None);
        config.overridden.push(("window.opacity".into(), "--opacity"));
        config.overridden.push(("session.persist".into(), "--session"));
        assert_eq!(overridden_by(Slot::Slider(Slider::Opacity), &config), Some("--opacity"));
        assert_eq!(overridden_by(Slot::Toggle(Toggle::Persist), &config), Some("--session"));
        assert_eq!(overridden_by(Slot::Slider(Slider::TabOpacity), &config), None);
    }

    #[test]
    fn clicking_and_dragging_controls_edits_the_settings() {
        let mut rig = Rig::new();
        assert_eq!(rig.click(Ctl::Toggle(Toggle::Shader)), vec![set(&["window", "shader"], true)]);
        assert_eq!(rig.click(Ctl::Backdrop(Backdrop::Acrylic)), vec![set(&["window", "backdrop"], "acrylic")]);

        // Press the middle of the opacity slider, then drag past its right end.
        rig.scroll_to(Ctl::Slider(Slider::Opacity));
        let middle = rig.point(Ctl::Slider(Slider::Opacity), 0.5);
        assert_eq!(rig.st.press(&rig.frame, middle, &cx!(rig)), vec![set(&["window", "opacity"], 0.6)]);
        assert!(rig.st.dragging());
        assert_eq!(rig.st.drag(&rig.frame, (middle.0 + 500.0, middle.1 + 90.0), &cx!(rig)), vec![set(&["window", "opacity"], 1.0)]);
        rig.st.release();
        assert!(rig.st.drag(&rig.frame, middle, &cx!(rig)).is_empty(), "nothing moves once the button is up");

        // A text field: click, type, Enter saves; Escape drops what was typed.
        rig.click(Ctl::Page(Page::Agents));
        assert!(rig.click(Ctl::Field(Field::AgentRepo)).is_empty());
        rig.type_text(r"C:\work\app");
        assert_eq!(rig.press_key(EditKey::Enter), vec![set(&["agent", "repo"], r"C:\work\app")]);
        rig.click(Ctl::Field(Field::AgentRepo));
        rig.type_text("x");
        assert!(rig.press_key(EditKey::Escape).is_empty());
        assert!(!rig.st.closed, "the first Escape only leaves the field");
        rig.press_key(EditKey::Escape);
        assert!(rig.st.closed);
    }

    #[test]
    fn a_theme_is_chosen_from_its_card_and_clears_single_colours() {
        let mut rig = Rig::new();
        let ember = crate::theme::PRESETS.iter().position(|p| p.id == "ember").unwrap();
        assert_eq!(rig.click(Ctl::Theme(ember)), vec![set(&["theme", "name"], "ember")]);
        rig.load("[theme]\nname = \"ember\"\naccent = \"#00ff00\"\ntext = \"#ffffff\"\n");
        assert_eq!(rig.theme.term_bg, crate::theme::PRESETS[ember].theme().term_bg, "the theme took effect");
        let paper = crate::theme::PRESETS.iter().position(|p| p.id == "paper").unwrap();
        assert_eq!(rig.click(Ctl::Theme(paper)), vec![set(&["theme", "name"], "paper"), unset(&["theme", "accent"]), unset(&["theme", "text"])]);
        // The light theme lays out and draws like any other.
        rig.load("[theme]\nname = \"paper\"\n");
        assert!(rig.theme.light && rig.shown(Ctl::Theme(paper)));
    }

    #[test]
    fn changed_settings_offer_the_way_back_to_the_default() {
        let mut rig = Rig::new();
        for slot in [Slot::Slider(Slider::Opacity), Slot::Toggle(Toggle::Shader), Slot::Backdrop, Slot::Drop(Drop::Shader(0))] {
            assert!(rig.st.id_of(Ctl::Reset(slot)).is_none(), "{slot:?} is at its default");
        }
        rig.load("[window]\nopacity = 0.8\nshader = true\nbackdrop = \"mica\"\ndim-inactive = 0.1\n[font]\nline-height = 1.5\n");
        assert_eq!(rig.click(Ctl::Reset(Slot::Slider(Slider::Opacity))), vec![unset(&["window", "opacity"])]);
        assert_eq!(rig.click(Ctl::Reset(Slot::Toggle(Toggle::Shader))), vec![unset(&["window", "shader"])]);
        assert_eq!(rig.click(Ctl::Reset(Slot::Backdrop)), vec![unset(&["window", "backdrop"])]);
        assert_eq!(rig.click(Ctl::Reset(Slot::Slider(Slider::Dim))), vec![unset(&["window", "dim-inactive"])]);
        rig.click(Ctl::Page(Page::Text));
        assert_eq!(rig.click(Ctl::Reset(Slot::Slider(Slider::LineHeight))), vec![unset(&["font", "line-height"])]);
    }

    #[test]
    fn colours_are_picked_typed_and_reset() {
        let mut rig = Rig::new();
        rig.click(Ctl::Page(Page::Colors));
        assert!(!rig.shown(Ctl::Hue(0)), "no picker until a swatch is clicked");
        assert!(rig.click(Ctl::Swatch(3)).is_empty());
        assert_eq!(rig.click(Ctl::Hue(0)), vec![set(&["theme", "accent"], format!("#{:06x}", hsv_to_rgb(0.0, rig.st.hsv[1], rig.st.hsv[2])))]);
        assert_eq!(rig.click(Ctl::Shade(SHADE_COLS - 1, 0)), vec![set(&["theme", "accent"], "#ff0000")]);

        rig.click(Ctl::Field(Field::Color(0)));
        for _ in 0..7 {
            rig.press_key(EditKey::Backspace);
        }
        rig.type_text("#102030");
        // Clicking elsewhere saves the field.
        assert_eq!(rig.click(Ctl::Panel), vec![set(&["theme", "background"], "#102030")]);
        rig.press_key(EditKey::Escape); // the click landed on a tile and opened its picker

        assert!(rig.st.id_of(Ctl::Reset(Slot::Color(0))).is_none(), "nothing to reset while the file sets no colour");
        rig.load("[theme]\nbackground = \"#102030\"\n");
        assert_eq!(rig.click(Ctl::Reset(Slot::Color(0))), vec![unset(&["theme", "background"])]);
    }

    #[test]
    fn text_colours_are_changed_from_their_tiles() {
        let mut rig = Rig::new();
        rig.click(Ctl::Page(Page::Colors));
        let (red, bright_blue) = (TEXT_COLORS + 1, TEXT_COLORS + 12);
        assert_eq!((color_name(red), color_name(bright_blue)), ("Red".to_string(), "Bright blue".to_string()));
        // A tile opens its colour under the row, picker in view.
        assert!(rig.click(Ctl::Swatch(bright_blue)).is_empty());
        assert!(rig.shown(Ctl::Field(Field::Color(bright_blue))) && rig.shown(Ctl::Shade(0, SHADE_ROWS - 1)));
        assert_eq!(rig.click(Ctl::Shade(SHADE_COLS - 1, 0)).first().map(|e| e.path.join(".")), Some("theme.palette.bright-blue".to_string()));
        rig.click(Ctl::Field(Field::Color(bright_blue)));
        for _ in 0..7 {
            rig.press_key(EditKey::Backspace);
        }
        rig.type_text("3366ff");
        assert_eq!(rig.press_key(EditKey::Enter), vec![set(&["theme", "palette", "bright-blue"], "#3366ff")]);

        // The file takes it, the theme shows it, and it can be put back.
        let file = apply("", &[set(&["theme", "palette", "bright-blue"], "#3366ff"), set(&["theme", "palette", "red"], "#ee0000")]).unwrap();
        rig.load(&file);
        assert_eq!((rig.theme.palette[12], rig.theme.palette[1]), (0x3366ff, 0xee0000));
        // Its row is still open, and now offers the way back.
        assert_eq!(rig.click(Ctl::Reset(Slot::Color(bright_blue))), vec![unset(&["theme", "palette", "bright-blue"])]);
        // Choosing a theme drops them all.
        rig.click(Ctl::Page(Page::Appearance));
        assert_eq!(rig.click(Ctl::Theme(1)), vec![set(&["theme", "name"], crate::theme::PRESETS[1].id), unset(&["theme", "palette"])]);
        assert!(!apply(&file, &[unset(&["theme", "palette"])]).unwrap().contains("red"));

        // Found by name from the search, where the tiles work the same.
        rig.type_text("magenta");
        assert!(rig.shown(Ctl::Swatch(TEXT_COLORS + 5)) && !rig.shown(Ctl::Swatch(0)));
        rig.click(Ctl::Swatch(TEXT_COLORS + 5));
        assert!(rig.shown(Ctl::Hue(0)));
    }

    #[test]
    fn fonts_are_chosen_from_a_filtered_list() {
        let mut rig = Rig::new();
        rig.click(Ctl::Page(Page::Text));
        rig.click(Ctl::DropOpen(Drop::TerminalFont));
        rig.type_text("co");
        // "Consolas" and "Courier New" match; Down then Enter takes the second.
        rig.press_key(EditKey::Down);
        assert_eq!(rig.press_key(EditKey::Enter), vec![set(&["font", "family"], "Courier New")]);
        assert!(!rig.shown(Ctl::DropPick(0)), "the list closed");

        // A font list takes only what it offers.
        rig.click(Ctl::DropOpen(Drop::TerminalFont));
        rig.type_text("No Such Font");
        assert!(rig.press_key(EditKey::Enter).is_empty());

        // The wheel works the list while the pointer is over it, the page otherwise.
        rig.click(Ctl::DropOpen(Drop::InterfaceFont));
        let over = rig.point(Ctl::DropPick(0), 0.5);
        rig.st.hover(&rig.frame, over);
        let page = rig.st.scroll;
        rig.st.wheel(-1.0, &cx!(rig));
        assert_eq!(rig.st.scroll, page, "five fonts fit the list, so nothing moves");
        rig.st.hover(&rig.frame, (over.0 - 500.0, over.1));
        rig.st.wheel(-1.0, &cx!(rig));
        assert!(rig.st.scroll > page, "beside the list the wheel is the page's");
        rig.click(Ctl::DropOpen(Drop::InterfaceFont));
        // The interface list opens below the fold and is scrolled into view.
        rig.click(Ctl::DropOpen(Drop::InterfaceFont));
        assert!(rig.shown(Ctl::DropOpen(Drop::InterfaceFont)) && rig.shown(Ctl::DropPick(0)));
        assert_eq!(rig.click(Ctl::DropPick(4)), vec![set(&["font", "ui-family"], "Segoe UI")], "the interface list offers every font");
        assert_eq!(rig.click(Ctl::Step(Slider::FontSize, 1)), vec![set(&["font", "size"], 17.0)]);
    }

    #[test]
    fn lists_offer_what_is_installed_and_take_what_is_typed() {
        let mut rig = Rig::new();
        rig.click(Ctl::Page(Page::Terminal));
        rig.click(Ctl::DropOpen(Drop::Shell));
        // The shell in effect is marked, so Enter alone changes nothing.
        let choices = rig.st.choices(&cx!(rig));
        assert_eq!(choices[rig.st.list_marked].1, rig.config.shell);
        rig.type_text("power");
        assert_eq!(rig.press_key(EditKey::Enter), vec![set(&["shell"], "pwsh.exe")], "found by its name, set as its command");
        rig.click(Ctl::DropOpen(Drop::Shell));
        rig.type_text("wsl.exe -d Ubuntu");
        assert_eq!(rig.press_key(EditKey::Enter), vec![set(&["shell"], "wsl.exe -d Ubuntu")], "what is typed is taken as it is");
        // A command set by hand is in the list afterwards.
        rig.load("shell = \"wsl.exe -d Ubuntu\"\n");
        assert!(Drop::Shell.options(&cx!(rig)).iter().any(|(_, value)| value == "wsl.exe -d Ubuntu"));

        rig.click(Ctl::Page(Page::Agents));
        rig.click(Ctl::DropOpen(Drop::Agent));
        rig.type_text("codex");
        let run = if cfg!(windows) { "cmd.exe /k codex" } else { "codex" };
        assert_eq!(rig.press_key(EditKey::Enter), vec![set(&["agent", "command"], run)]);

        // The shader list: files of the shaders folder, and the built-in one as "nothing set".
        rig.load("[window]\nshader-file = \"shaders/glow.glsl\"\n");
        rig.click(Ctl::Page(Page::Appearance));
        // The list is long now, with the effects that come with Beacon: found by typing.
        rig.click(Ctl::DropOpen(Drop::Shader(0)));
        rig.type_text("old monitor");
        assert_eq!(rig.press_key(EditKey::Enter), vec![unset(&["window", "shader-file"])]);
        rig.click(Ctl::DropOpen(Drop::Shader(0)));
        rig.type_text("glow.glsl");
        assert_eq!(rig.press_key(EditKey::Enter), vec![set(&["window", "shader-file"], "shaders/glow.glsl")]);
        rig.click(Ctl::DropOpen(Drop::Shader(0)));
        rig.type_text("synthwave");
        assert_eq!(rig.press_key(EditKey::Enter), vec![set(&["window", "shader-file"], "builtin:synthwave")]);

        // Two more shaders, each with a setting of its own. With one of
        // them chosen, the first no longer offers the effect built in.
        rig.load("[window]\nshader-file-3 = \"builtin:vignette\"\n");
        rig.click(Ctl::DropOpen(Drop::Shader(1)));
        rig.type_text("scanlines");
        assert_eq!(rig.press_key(EditKey::Enter), vec![set(&["window", "shader-file-2"], "builtin:scanlines")]);
        rig.click(Ctl::DropOpen(Drop::Shader(2)));
        rig.type_text("none");
        assert_eq!(rig.press_key(EditKey::Enter), vec![unset(&["window", "shader-file-3"])]);
        let first = |rig: &Rig| Drop::Shader(0).options(&cx!(rig))[0].0.clone();
        assert_eq!(first(&rig), "None");
        rig.load("[window]\nshader-file = \"builtin:glow\"\n");
        assert_eq!(first(&rig), "Old monitor");
        assert_eq!(Drop::Shader(1).options(&cx!(rig))[0].0, "None");
    }

    #[test]
    fn launch_in_focus_mode_can_be_set_and_reset_in_either_view() {
        let mut rig = Rig::new();
        rig.click(Ctl::Advanced(false));
        let toggle = Toggle::FocusMode;
        let edits = rig.click(Ctl::Toggle(toggle));
        assert_eq!(edits, vec![set(&["window", "focus-mode"], true)]);
        rig.load(&apply("", &edits).unwrap());
        assert!(rig.config.window.focus_mode);
        rig.click(Ctl::Advanced(true));
        assert_eq!(rig.click(Ctl::Reset(Slot::Toggle(toggle))), vec![unset(&["window", "focus-mode"])]);
    }

    #[test]
    fn simple_and_advanced_share_settings_and_search() {
        let mut rig = Rig::new();
        rig.st = Settings::new();
        rig.load("[window]\ntab-opacity = 0.45\n");
        assert!(rig.shown(Ctl::Theme(0)));
        assert!(!rig.st.order.contains(&Ctl::Slider(Slider::TabOpacity)));
        assert!(!rig.st.order.contains(&Ctl::Page(Page::Profiles)));
        rig.click(Ctl::DropOpen(Drop::Shader(0)));
        rig.key(Some(KeyCode::KeyF), ModifiersState::CONTROL, None, None);
        assert!(rig.st.open.is_none() && matches!(rig.st.focus, Some((Field::Search, _))));
        rig.type_text("window.tab-opacity");
        assert!(rig.shown(Ctl::Slider(Slider::TabOpacity)));
        assert_eq!(rig.click(Ctl::Reset(Slot::Slider(Slider::TabOpacity))), vec![unset(&["window", "tab-opacity"])]);
        rig.click(Ctl::ClearSearch);
        rig.click(Ctl::Page(Page::Terminal));
        assert_eq!(rig.click(Ctl::Toggle(Toggle::Persist)), vec![set(&["session", "persist"], false)]);
        assert!(rig.click(Ctl::Advanced(true)).is_empty());
        assert_eq!(rig.st.page, Page::Terminal);
        assert!(rig.st.order.contains(&Ctl::Toggle(Toggle::Updates)));
        for (page, ..) in PAGES {
            assert!(rig.shown(Ctl::Page(page)));
        }
        rig.click(Ctl::Page(Page::Profiles));
        rig.click(Ctl::Advanced(false));
        assert!(rig.shown(Ctl::Theme(0)));
        assert_eq!(rig.config.window.tab_opacity, 0.45);
    }

    #[test]
    fn compact_navigation_and_theme_cards_fit_at_minimum_size() {
        let mut rig = Rig::new();
        for scale in [1.0, 1.25, 2.0] {
            let mut cx = cx!(rig);
            cx.s = scale;
            cx.window = (640.0 * scale, 420.0 * scale);
            let tree = rig.st.tree(&cx);
            rig.frame = ui::render(&tree, cx.window, None, &mut rig.glyphs, &mut Vec::new());
            let rect = |ctl| rig.frame.rect(rig.st.id_of(ctl).unwrap()).unwrap();
            let last = rect(Ctl::Page(Page::Keys));
            assert!(last.y + last.h <= 420.0 * scale);
            assert!(rect(Ctl::Theme(2)).y > rect(Ctl::Theme(0)).y);
            assert!(rect(Ctl::Theme(1)).w > 150.0 * scale);
        }
    }

    #[test]
    fn typing_searches_every_page() {
        let mut rig = Rig::new();
        rig.type_text("opacity");
        assert_eq!(rig.st.query, "opacity");
        assert!(rig.shown(Ctl::Slider(Slider::Opacity)) && rig.shown(Ctl::Slider(Slider::TabOpacity)));
        assert!(!rig.shown(Ctl::Slider(Slider::Padding)) && !rig.shown(Ctl::Theme(0)));
        assert!(!rig.shown(Ctl::Step(Slider::FontSize, 1)), "the font size is not about opacity");
    }

    #[test]
    fn search_finds_settings_by_page_name_words_and_shortcut() {
        let mut rig = Rig::new();
        rig.type_text("font");
        assert!(rig.shown(Ctl::DropOpen(Drop::TerminalFont)) && rig.shown(Ctl::Slider(Slider::FontSize)));
        assert!(!rig.shown(Ctl::Slider(Slider::Opacity)) && !rig.shown(Ctl::Theme(0)));
        // A list opened from the results appears under its setting.
        rig.click(Ctl::DropOpen(Drop::TerminalFont));
        assert!(rig.shown(Ctl::DropPick(0)));
        assert_eq!(rig.click(Ctl::DropPick(1)), vec![set(&["font", "family"], "Consolas")]);
        assert_eq!(rig.st.query, "font", "choosing keeps the search");

        rig.click(Ctl::ClearSearch);
        assert!(rig.st.query.is_empty() && rig.shown(Ctl::Theme(0)), "back on the page");
        rig.type_text("ctrl+shift+t");
        let new_tab = keys::actions().position(|(name, _)| name == "new-tab").unwrap();
        assert!(rig.shown(Ctl::KeyAdd(new_tab)) && !rig.shown(Ctl::KeyAdd(new_tab + 1)), "found by its shortcut");
        // Escape clears the search first, then closes the dialog.
        rig.press_key(EditKey::Escape);
        assert!(rig.st.query.is_empty() && !rig.st.closed);
        rig.type_text("zzzz");
        assert!(!rig.shown(Ctl::Theme(0)) && rig.shown(Ctl::ClearSearch), "nothing matches, and that is said");
        rig.click(Ctl::Page(Page::Colors));
        assert!(rig.st.query.is_empty() && rig.shown(Ctl::Swatch(0)), "choosing a page leaves the search");
    }

    #[test]
    fn shortcuts_are_recorded_and_removed() {
        let mut rig = Rig::new();
        rig.click(Ctl::Page(Page::Keys));
        let new_tab = keys::actions().position(|(name, _)| name == "new-tab").unwrap();
        let (ctrl_alt, ctrl_shift) = (ModifiersState::CONTROL | ModifiersState::ALT, ModifiersState::CONTROL | ModifiersState::SHIFT);

        rig.click(Ctl::KeyAdd(new_tab));
        assert!(rig.st.recording());
        assert!(rig.key(Some(KeyCode::ControlLeft), ModifiersState::CONTROL, None, None).is_empty(), "a modifier alone is not a shortcut");
        assert!(rig.key(Some(KeyCode::KeyT), NO_MODS, None, Some("t")).is_empty(), "nor is a plain letter");
        assert!(rig.st.recording() && rig.st.query.is_empty(), "and it is not taken for a search");
        assert_eq!(rig.key(Some(KeyCode::KeyT), ctrl_alt, None, None), vec![set(&["keys", "ctrl+alt+t"], "new-tab")]);
        assert!(!rig.st.recording());

        // Recording the built-in shortcut again needs no entry in the file.
        rig.click(Ctl::KeyAdd(new_tab));
        assert_eq!(rig.key(Some(KeyCode::KeyT), ctrl_shift, None, None), vec![unset(&["keys", "ctrl+shift+t"])]);
        // Escape stops recording without closing the dialog.
        rig.click(Ctl::KeyAdd(new_tab));
        rig.key(Some(KeyCode::Escape), NO_MODS, Some(EditKey::Escape), None);
        assert!(!rig.st.recording() && !rig.st.closed);

        // Another spelling of the same keys in the file goes, or it would
        // still win over what was recorded.
        let file = "[keys]\n\"Shift + Ctrl+T\" = \"new-tab\"\n\"alt+left\" = \"none\"\n";
        rig.load(file);
        let split = keys::actions().position(|(name, _)| name == "split-right").unwrap();
        rig.click(Ctl::KeyAdd(split));
        let edits = rig.key(Some(KeyCode::KeyT), ctrl_shift, None, None);
        assert_eq!(edits, vec![unset(&["keys", "Shift + Ctrl+T"]), set(&["keys", "ctrl+shift+t"], "split-right")]);
        let config = Config::parse(&apply(file, &edits).unwrap()).unwrap();
        assert_eq!((config.keys.len(), keys::Keymap::new(&config.keys).0.get(KeyCode::KeyT, ctrl_shift)), (2, Some(crate::shell::Action::SplitRight)));
        rig.click(Ctl::KeyAdd(new_tab));
        assert_eq!(rig.key(Some(KeyCode::KeyT), ctrl_shift, None, None), vec![unset(&["keys", "Shift + Ctrl+T"]), unset(&["keys", "ctrl+shift+t"])], "and when it goes back to the built-in one");
        rig.load("");

        // Removing a built-in shortcut switches it off; removing an added one deletes it.
        let builtin = rig.bindings.iter().position(|b| b.label == "Ctrl+Shift+T").unwrap();
        assert_eq!(rig.click(Ctl::KeyRemove(builtin)), vec![set(&["keys", "ctrl+shift+t"], "none")]);
        rig.load("[keys]\n\"ctrl+alt+t\" = \"new-tab\"\n");
        let added = rig.bindings.iter().position(|b| b.label == "Ctrl+Alt+T").unwrap();
        assert_eq!(rig.click(Ctl::KeyRemove(added)), vec![unset(&["keys", "ctrl+alt+t"])]);
        assert_eq!(rig.click(Ctl::KeysReset), vec![unset(&["keys"])]);
    }

    #[test]
    fn pages_taller_than_the_dialog_scroll_to_their_last_row() {
        let mut rig = Rig::new();
        rig.click(Ctl::Page(Page::Keys));
        let last = keys::actions().count() - 1;
        assert!(!rig.shown(Ctl::KeyAdd(last)), "the last action starts out of view");
        for _ in 0..60 {
            rig.st.wheel(-3.0, &cx!(rig));
            rig.layout();
        }
        assert!(rig.shown(Ctl::KeyAdd(last)));
        assert!(rig.shown(Ctl::KeyAdd(last - 3)), "and the page stays full");
        assert_eq!(rig.st.scroll, rig.st.extent.0 - rig.st.extent.1, "it stops at the end of the page");

        // The scroll bar: a press near its top goes back up, a drag to its end goes down.
        let bar = rig.frame.rect(rig.st.id_of(Ctl::Scroll).unwrap()).unwrap();
        rig.st.press(&rig.frame, (bar.x + 2.0, bar.y + 1.0), &cx!(rig));
        rig.layout();
        assert!(rig.st.scroll == 0.0 && rig.shown(Ctl::KeyAdd(0)) && rig.st.dragging());
        rig.st.drag(&rig.frame, (bar.x + 2.0, bar.y + bar.h), &cx!(rig));
        rig.st.release();
        rig.layout();
        assert!(rig.shown(Ctl::KeyAdd(last)) && !rig.shown(Ctl::KeyAdd(0)));

        // The wheel moves the page by less than a row, and rows cut by
        // the edge are still there to click.
        rig.st.wheel(0.25, &cx!(rig));
        rig.layout();
        assert_eq!(rig.st.scroll, rig.st.extent.0 - rig.st.extent.1 - 16.0);
        assert!(!rig.st.show_file);
        rig.click(Ctl::ShowFile);
        assert!(rig.st.show_file, "the application is asked to show the config file");
        rig.click(Ctl::Close);
        assert!(rig.st.closed);
    }

    #[test]
    fn the_keyboard_reaches_and_works_every_control() {
        let mut rig = Rig::new();
        let tab = |rig: &mut Rig, mods| rig.key(Some(KeyCode::Tab), mods, None, None);
        let tab_to = |rig: &mut Rig, ctl: Ctl| {
            for _ in 0..200 {
                if rig.st.kb == Some(ctl) {
                    return;
                }
                rig.key(Some(KeyCode::Tab), NO_MODS, None, None);
            }
            panic!("Tab never reached {ctl:?}");
        };
        tab(&mut rig, NO_MODS);
        assert_eq!(rig.st.kb, Some(Ctl::Field(Field::Search)), "Tab starts at the search box");
        tab(&mut rig, ModifiersState::SHIFT);
        assert_eq!(rig.st.kb, Some(Ctl::Close), "and Shift+Tab goes the other way round");

        // A control below the fold is scrolled to; Space works it.
        assert!(!rig.shown(Ctl::Toggle(Toggle::Shader)));
        tab_to(&mut rig, Ctl::Toggle(Toggle::Shader));
        assert!(rig.shown(Ctl::Toggle(Toggle::Shader)));
        assert_eq!(rig.key(Some(KeyCode::Space), NO_MODS, None, Some(" ")), vec![set(&["window", "shader"], true)]);
        assert!(rig.st.query.is_empty(), "the space is not taken for a search");
        // The arrows move a slider; Enter picks a theme.
        tab_to(&mut rig, Ctl::Slider(Slider::Opacity));
        assert_eq!(rig.press_key(EditKey::Left), vec![set(&["window", "opacity"], 0.85)]);
        tab_to(&mut rig, Ctl::Theme(2));
        assert_eq!(rig.press_key(EditKey::Enter), vec![set(&["theme", "name"], crate::theme::PRESETS[2].id)]);

        // Enter on a page goes there and the keyboard stays on it;
        // Enter on a drop-down opens its list, where typing filters.
        tab_to(&mut rig, Ctl::Page(Page::Terminal));
        rig.press_key(EditKey::Enter);
        assert_eq!(rig.st.kb, Some(Ctl::Page(Page::Terminal)));
        tab_to(&mut rig, Ctl::DropOpen(Drop::Shell));
        rig.press_key(EditKey::Enter);
        rig.type_text("power");
        assert_eq!(rig.press_key(EditKey::Enter), vec![set(&["shell"], "pwsh.exe")]);
        // Tab out of a field saves it.
        rig.click(Ctl::Page(Page::Agents));
        rig.click(Ctl::Field(Field::AgentRepo));
        rig.type_text("D:\\repo");
        assert_eq!(tab(&mut rig, NO_MODS), vec![set(&["agent", "repo"], "D:\\repo")]);
        // The mouse takes the ring away again.
        assert!(rig.st.kb.is_some());
        rig.click(Ctl::Panel);
        assert!(rig.st.kb.is_none());

        // The paging keys move the page.
        rig.click(Ctl::Page(Page::Keys));
        rig.key(Some(KeyCode::PageDown), NO_MODS, None, None);
        assert!(rig.st.scroll > 300.0);
        rig.press_key(EditKey::End);
        assert_eq!(rig.st.scroll, rig.st.extent.0 - rig.st.extent.1);
        rig.press_key(EditKey::Home);
        assert_eq!(rig.st.scroll, 0.0);
    }

    #[test]
    fn lists_and_pickers_float_and_close_on_a_click_elsewhere() {
        let mut rig = Rig::new();
        rig.click(Ctl::Page(Page::Colors));
        let page = rig.st.extent.0;
        rig.click(Ctl::Swatch(9));
        assert!(rig.shown(Ctl::Hue(0)) && rig.shown(Ctl::Shade(0, SHADE_ROWS - 1)), "the whole picker is in the window");
        assert_eq!(rig.st.extent.0, page, "and the page is no taller for it");
        rig.click(Ctl::Panel);
        assert!(!rig.shown(Ctl::Hue(0)), "a click elsewhere puts it away");
        rig.click(Ctl::Swatch(9));
        rig.press_key(EditKey::Escape);
        assert!(!rig.shown(Ctl::Hue(0)) && !rig.st.closed, "so does Escape, before it closes the dialog");

        rig.click(Ctl::Page(Page::Terminal));
        let page = rig.st.extent.0;
        rig.click(Ctl::DropOpen(Drop::Shell));
        assert!(rig.shown(Ctl::DropPick(0)));
        assert_eq!(rig.st.extent.0, page);
        // The list lies over the setting below it, and is what gets the click there.
        let over = rig.point(Ctl::DropPick(1), 0.5);
        assert_eq!(rig.st.press(&rig.frame, over, &cx!(rig)), vec![set(&["shell"], "cmd.exe")]);
        rig.layout();
        assert!(!rig.shown(Ctl::DropPick(0)));
    }

    #[test]
    fn terminal_options_are_chosen_side_by_side() {
        let mut rig = Rig::new();
        rig.click(Ctl::Page(Page::Terminal));
        assert_eq!(rig.click(Ctl::Choice(Choice::Cursor, 1)), vec![set(&["terminal", "cursor"], "bar")]);
        assert_eq!(rig.click(Ctl::Toggle(Toggle::Blink)), vec![set(&["terminal", "cursor-blink"], true)]);
        assert_eq!(rig.click(Ctl::Choice(Choice::Scrollback, 4)), vec![set(&["terminal", "scrollback"], Val::Whole(100_000))]);
        assert_eq!(rig.click(Ctl::Choice(Choice::Bell, 3)), vec![set(&["terminal", "bell"], "both")]);
        // What the dialog writes is what the config reads, and it can be put back.
        let file = apply("", &[set(&["terminal", "scrollback"], Val::Whole(100_000)), set(&["terminal", "cursor"], "bar"), set(&["terminal", "bell"], "both")]).unwrap();
        rig.load(&file);
        assert_eq!((rig.config.terminal.scrollback, rig.config.terminal.cursor, rig.config.terminal.bell), (100_000, crate::config::Cursor::Bar, crate::config::Bell::Both));
        assert_eq!(rig.click(Ctl::Reset(Slot::Choice(Choice::Scrollback))), vec![unset(&["terminal", "scrollback"])]);
        assert_eq!(rig.click(Ctl::Reset(Slot::Choice(Choice::Cursor))), vec![unset(&["terminal", "cursor"])]);
        // Found by what they are about, and the cursor has a colour of its own.
        rig.type_text("cursor");
        assert!(rig.shown(Ctl::Choice(Choice::Cursor, 0)) && rig.shown(Ctl::Toggle(Toggle::Blink)) && rig.shown(Ctl::Swatch(10)));
        assert!(!rig.shown(Ctl::Choice(Choice::Bell, 0)));
    }

    #[test]
    fn shaders_are_listed_from_the_folder_beside_the_config() {
        let dir = std::env::temp_dir().join(format!("beacon-shaders-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("shaders")).unwrap();
        for name in ["b.glsl", "a.GLSL", "notes.txt"] {
            std::fs::write(dir.join("shaders").join(name), "").unwrap();
        }
        assert_eq!(list_shaders(Some(&dir)), ["shaders/a.GLSL", "shaders/b.glsl"]);
        assert!(list_shaders(Some(&dir.join("missing"))).is_empty() && list_shaders(None).is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn colours_convert_both_ways() {
        for rgb in [0x000000, 0xffffff, 0x82aaff, 0xe5484d, 0x0b1020, 0x00ff00, 0x123456] {
            let [h, s, v] = rgb_to_hsv(rgb);
            let back = hsv_to_rgb(h, s, v);
            for shift in [16, 8, 0] {
                assert!((((rgb >> shift) & 255) as i32 - ((back >> shift) & 255) as i32).abs() <= 1, "{rgb:06x} came back as {back:06x}");
            }
        }
        assert_eq!(hsv_to_rgb(0.0, 1.0, 1.0), 0xff0000);
        assert_eq!(hsv_to_rgb(120.0, 1.0, 1.0), 0x00ff00);
        assert_eq!(hsv_to_rgb(240.0, 1.0, 0.5), 0x000080);
    }

    #[test]
    fn edits_change_the_file_and_keep_the_rest() {
        let file = "# my settings\nshell = \"pwsh.exe\"\n\n[window]\nopacity = 0.9 # see-through\npadding = 4\n\n[keys]\n\"alt+left\" = \"none\"\n";
        let out = apply(file, &[set(&["window", "opacity"], 0.5), set(&["font", "size"], 18.0), set(&["keys", "ctrl+alt+t"], "new-tab"), unset(&["window", "padding"]), unset(&["theme", "accent"])]).unwrap();
        assert!(out.starts_with("# my settings\nshell = \"pwsh.exe\"\n"), "{out}");
        assert!(out.contains("opacity = 0.5 # see-through\n"), "{out}");
        assert!(!out.contains("padding"), "{out}");
        assert!(out.contains("[font]\nsize = 18.0\n"), "{out}");
        assert!(out.contains("\"ctrl+alt+t\" = \"new-tab\"") && out.contains("\"alt+left\" = \"none\""), "{out}");
        assert!(!out.contains("theme"), "removing from a missing table adds nothing: {out}");
        let config = Config::parse(&out).unwrap();
        assert_eq!((config.window.opacity, config.font.size, config.keys.len()), (0.5, 18.0, 2));

        assert_eq!(apply("", &[set(&["session", "persist"], true)]).unwrap(), "[session]\npersist = true\n");
        assert_eq!(apply("[keys]\na = \"b\"\n", &[unset(&["keys"])]).unwrap(), "");
        assert!(apply("window = 3\n", &[set(&["window", "opacity"], 0.5)]).is_err(), "not a table");
        assert!(apply("shell = \n", &[set(&["shell"], "x")]).is_err(), "a broken file is left alone");
    }

    #[test]
    fn hex_colours_parse_strictly() {
        assert_eq!(parse_hex("#1a2B3c"), Some(0x1a2b3c));
        assert_eq!(parse_hex(" 82aaff "), Some(0x82aaff));
        assert_eq!(parse_hex("#fff"), None);
        assert_eq!(parse_hex("#gggggg"), None);
        assert_eq!(parse_hex(""), None);
    }

    #[test]
    fn sliders_snap_and_stay_in_range() {
        assert_eq!(Slider::Opacity.edit(0.853), set(&["window", "opacity"], 0.85));
        assert_eq!(Slider::Opacity.edit(0.0), set(&["window", "opacity"], 0.2), "never fully invisible");
        assert_eq!(Slider::Opacity.edit(7.0), set(&["window", "opacity"], 1.0));
        assert_eq!(Slider::Padding.edit(12.4), set(&["window", "padding"], 12.0));
        assert_eq!(Slider::FontSize.edit(15.3), set(&["font", "size"], 15.5));
    }

    #[test]
    fn profiles_are_saved_loaded_and_deleted_from_their_page() {
        use crate::profiles::Profile;
        let ops = |edits: Vec<Edit>| edits.iter().filter_map(|e| e.profile().map(|(what, name)| format!("{what} {name}"))).collect::<Vec<_>>();
        let mut rig = Rig::new();
        rig.click(Ctl::Page(Page::Profiles));
        // A name is needed, and one a file cannot have is refused.
        assert!(rig.click(Ctl::ProfileSave).is_empty());
        rig.click(Ctl::Field(Field::Profile));
        rig.type_text("a/b");
        assert!(rig.press_key(EditKey::Enter).is_empty());
        rig.click(Ctl::Field(Field::Profile));
        for _ in 0..3 {
            rig.press_key(EditKey::Backspace);
        }
        rig.type_text("Work");
        // Leaving the field saves nothing; the button does.
        assert!(rig.click(Ctl::Panel).is_empty());
        assert_eq!(ops(rig.click(Ctl::ProfileSave)), ["save Work"]);

        rig.profiles = vec![Profile { name: "Play".into(), in_use: false }, Profile { name: "Work".into(), in_use: true }];
        rig.layout();
        assert!(!rig.shown(Ctl::ProfileLoad(1)), "the one in use has nothing to load");
        assert_eq!(ops(rig.click(Ctl::ProfileLoad(0))), ["load Play"]);
        assert_eq!(ops(rig.click(Ctl::ProfileUpdate(0))), ["save Play"]);
        // Deleting asks once; a click elsewhere takes the question back.
        assert!(rig.click(Ctl::ProfileDelete(0)).is_empty());
        assert!(rig.click(Ctl::Panel).is_empty());
        assert!(rig.click(Ctl::ProfileDelete(0)).is_empty());
        assert_eq!(ops(rig.click(Ctl::ProfileDelete(0))), ["delete Play"]);
        // None of this is a change to the file.
        assert_eq!(apply("", &[profile_edit("save", "Work")]).unwrap(), "");
    }

    #[test]
    fn layouts_are_made_named_and_given_tabs_on_the_sessions_page() {
        use crate::config::{LayoutConfig, LayoutTab};
        let mut rig = Rig::new();
        rig.click(Ctl::Page(Page::Sessions));
        assert!(rig.shown(Ctl::Toggle(Toggle::Persist)), "keeping shells is set here");
        // What the file would hold after these edits, read back as the config.
        let mut file = String::from("shell = \"pwsh.exe\"  # mine\n");
        let mut write = |rig: &mut Rig, edits: Vec<Edit>| {
            file = apply(&file, &edits).unwrap();
            rig.config = Config::parse(&file).unwrap();
            rig.layout();
            file.clone()
        };
        let edits = rig.click(Ctl::LayoutAdd);
        write(&mut rig, edits);
        assert_eq!(rig.config.layout, [LayoutConfig { name: "work".into(), tabs: vec![LayoutTab::default()] }]);
        // Its name, and where its first tab starts and what it runs.
        rig.click(Ctl::Field(Field::LayoutName(0)));
        for _ in 0..4 {
            rig.press_key(EditKey::Backspace);
        }
        rig.type_text("api");
        let edits = rig.press_key(EditKey::Enter);
        write(&mut rig, edits);
        rig.click(Ctl::Field(Field::TabDir(0, 0)));
        rig.type_text(r"C:\work\api");
        let edits = rig.press_key(EditKey::Enter);
        write(&mut rig, edits);
        rig.click(Ctl::Field(Field::TabCommand(0, 0)));
        rig.type_text("nvim");
        let edits = rig.press_key(EditKey::Enter);
        write(&mut rig, edits);
        let edits = rig.click(Ctl::LayoutTabAdd(0));
        let text = write(&mut rig, edits);
        assert_eq!(rig.config.layout, [LayoutConfig { name: "api".into(), tabs: vec![LayoutTab { dir: Some("C:/work/api".into()), command: Some("nvim".into()) }, LayoutTab::default()] }]);
        assert!(text.starts_with("shell = \"pwsh.exe\"  # mine\n") && text.contains("[[layout]]\nname = \"api\"\ntabs = [{ dir = \"C:/work/api\", command = \"nvim\" }, {}]"), "{text}");
        // A second layout cannot take the first's name.
        let edits = rig.click(Ctl::LayoutAdd);
        write(&mut rig, edits);
        rig.click(Ctl::Field(Field::LayoutName(1)));
        for _ in 0..4 {
            rig.press_key(EditKey::Backspace);
        }
        rig.type_text("api");
        assert!(rig.press_key(EditKey::Enter).is_empty());
        assert_eq!(rig.config.layout[1].name, "work");
        // Tabs and layouts go; the last one takes the tables out of the file.
        let edits = rig.click(Ctl::LayoutTabRemove(0, 0));
        write(&mut rig, edits);
        assert_eq!(rig.config.layout[0].tabs, [LayoutTab::default()]);
        let edits = rig.click(Ctl::LayoutDelete(1));
        write(&mut rig, edits);
        let edits = rig.click(Ctl::LayoutDelete(0));
        assert_eq!(write(&mut rig, edits), "shell = \"pwsh.exe\"  # mine\n");
    }

    #[test]
    fn another_terminals_look_is_imported_from_the_profiles_page() {
        let mut rig = Rig::new();
        rig.click(Ctl::Page(Page::Profiles));
        let edits = rig.click(Ctl::Import(0));
        assert_eq!(edits.iter().map(|e| e.profile()).collect::<Vec<_>>(), [Some(("import", r"C:\Users\me\settings.json"))]);
    }

    #[test]
    fn the_arrow_keys_try_out_each_choice_of_a_list() {
        let mut rig = Rig::new();
        rig.click(Ctl::Page(Page::Appearance));
        rig.click(Ctl::DropOpen(Drop::Shader(0)));
        // Each step is in effect at once, and the list stays open.
        assert_eq!(rig.press_key(EditKey::Down), vec![set(&["window", "shader-file"], "builtin:glow")]);
        assert_eq!(rig.press_key(EditKey::Down), vec![set(&["window", "shader-file"], "builtin:scanlines")]);
        assert!(rig.st.open.is_some());
        // Back on the one in effect there is nothing to change.
        rig.press_key(EditKey::Up);
        assert!(rig.press_key(EditKey::Up).is_empty());
        // Escape puts back what was there when the list opened.
        rig.press_key(EditKey::Down);
        assert_eq!(rig.press_key(EditKey::Escape), vec![unset(&["window", "shader-file"])]);
        assert!(rig.st.open.is_none());
        // With nothing tried, Escape changes nothing.
        rig.click(Ctl::DropOpen(Drop::Shader(0)));
        assert!(rig.press_key(EditKey::Escape).is_empty());
    }

    #[test]
    fn escape_from_a_list_leaves_the_file_saying_what_it_said() {
        // The font in effect is the default, which the file does not name.
        let mut rig = Rig::new();
        rig.fonts.mono = "Consolas".into();
        rig.click(Ctl::Page(Page::Text));
        rig.click(Ctl::DropOpen(Drop::TerminalFont));
        assert_eq!(rig.press_key(EditKey::Down), vec![set(&["font", "family"], "Courier New")]);
        assert_eq!(rig.press_key(EditKey::Escape), vec![unset(&["font", "family"])], "the default is not written into the file");
        // One the file names is put back by name.
        rig.load("[font]\nfamily = \"Consolas\"\n");
        rig.click(Ctl::DropOpen(Drop::TerminalFont));
        rig.press_key(EditKey::Down);
        assert_eq!(rig.press_key(EditKey::Escape), vec![set(&["font", "family"], "Consolas")]);
        // The shell, which always has a value.
        rig.load("");
        rig.shells.push(("The default".into(), rig.config.shell.clone()));
        rig.click(Ctl::Page(Page::Terminal));
        rig.click(Ctl::DropOpen(Drop::Shell));
        let tried = rig.press_key(EditKey::Up);
        assert_eq!(tried.len(), 1, "{tried:?}");
        assert_eq!(rig.press_key(EditKey::Escape), vec![unset(&["shell"])]);

        // A wheel turned sideways does not move an open list.
        rig.all = (0..20).map(|n| format!("Font {n:02}")).collect();
        rig.click(Ctl::Page(Page::Text));
        rig.click(Ctl::DropOpen(Drop::InterfaceFont));
        let over = rig.point(Ctl::DropPick(rig.st.list_first), 0.5);
        rig.st.hover(&rig.frame, over);
        rig.st.wheel(-2.0, &cx!(rig));
        let first = rig.st.list_first;
        assert!(first > 0);
        rig.st.wheel(0.0, &cx!(rig));
        rig.st.wheel(-0.0, &cx!(rig));
        assert_eq!(rig.st.list_first, first);
    }

    #[test]
    fn action_names_read_as_labels() {
        assert_eq!(action_label("focus-left"), "Focus left");
        assert_eq!(action_label("quit"), "Quit");
    }
}
