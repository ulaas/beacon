//! User configuration, read from a TOML file. See `config.example.toml`.

use crate::theme::{Backdrop, Theme};
use beacon_render::Fonts;
use beacon_ui::rgb;
use serde::Deserialize;
use std::path::{Path, PathBuf};

/// A colour written as "#rrggbb".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hex(pub u32);

impl<'de> Deserialize<'de> for Hex {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        let digits = s.strip_prefix('#').unwrap_or(&s);
        match u32::from_str_radix(digits, 16) {
            Ok(v) if digits.len() == 6 => Ok(Hex(v)),
            _ => Err(serde::de::Error::custom(format!("expected a colour like \"#1a2b3c\", got \"{s}\""))),
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct Config {
    /// Settings the command line set for this run, over what the file
    /// says: the setting's place in the file, and the flag that set it.
    #[serde(skip)]
    pub overridden: Vec<(String, &'static str)>,
    /// Command line started in each new tab.
    pub shell: String,
    pub font: FontConfig,
    pub window: WindowConfig,
    pub theme: ThemeConfig,
    pub terminal: TerminalConfig,
    pub session: SessionConfig,
    pub agent: AgentConfig,
    pub updates: UpdatesConfig,
    /// Sessions that start with tabs of their own: `[[layout]]` tables.
    pub layout: Vec<LayoutConfig>,
    /// Shortcut changes: key combination to action name, or "none".
    pub keys: std::collections::BTreeMap<String, String>,
    /// Directory of the file this was read from, for relative paths.
    #[serde(skip)]
    pub dir: Option<PathBuf>,
    /// What [`THEME_FILE`] beside that file says, where there is one.
    #[serde(skip)]
    pub given: Option<ThemeConfig>,
    /// Why it cannot be read, where it cannot.
    #[serde(skip)]
    pub not_given: Option<String>,
}

/// Colours another program gives, beside the settings file: what the
/// settings have under `[theme]`, without that heading. They stand over
/// the theme chosen; single colours of the user's own stand over them.
pub const THEME_FILE: &str = "theme.toml";

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct FontConfig {
    pub family: Option<String>,
    pub ui_family: Option<String>,
    /// Terminal font size in logical pixels.
    pub size: f32,
    /// Height of a terminal line, as a multiple of the font size.
    pub line_height: f32,
}

/// The tabs a session of this name starts with, when it is new.
#[derive(Clone, Debug, Default, Deserialize, serde::Serialize, PartialEq)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct LayoutConfig {
    pub name: String,
    pub tabs: Vec<LayoutTab>,
}

#[derive(Clone, Debug, Default, Deserialize, serde::Serialize, PartialEq)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct LayoutTab {
    /// Where the tab's shell starts; `~` is the home directory.
    pub dir: Option<PathBuf>,
    /// What runs in it instead of the shell.
    pub command: Option<String>,
}

/// `path` with its leading `~` made the home directory. None when it
/// has none, or there is no home directory to put there.
fn from_home(path: &Path) -> Option<PathBuf> {
    let rest = path.strip_prefix("~").ok()?;
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).filter(|home| !home.is_empty()).map(PathBuf::from)?;
    Some(if rest.as_os_str().is_empty() { home } else { home.join(rest) })
}

impl LayoutTab {
    /// The directory, with a leading `~` made the home directory.
    pub fn place(&self) -> Option<PathBuf> {
        let dir = self.dir.as_ref()?;
        if dir.starts_with("~") { from_home(dir) } else { Some(dir.clone()) }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct SessionConfig {
    /// Keep shells running in a background process when the window
    /// closes, and bring them back in the next window. On unless it is
    /// switched off.
    pub persist: bool,
    /// The daemon's pipe, when not the user's default one.
    #[serde(skip)]
    pub pipe: Option<String>,
    /// Where a daemon on a pipe of its own writes its sessions down.
    #[serde(skip)]
    pub kept: Option<PathBuf>,
    /// The session the window asks for, when the command line names one.
    #[serde(skip)]
    pub attach: Option<String>,
}

impl Default for SessionConfig {
    fn default() -> Self {
        SessionConfig { persist: true, pipe: None, kept: None, attach: None }
    }
}

/// The shape of the terminal's cursor.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Cursor {
    #[default]
    Block,
    Bar,
    Underline,
}

/// What happens when a program rings the bell or asks for attention.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Bell {
    None,
    /// The system's sound.
    Sound,
    /// The taskbar button flashes while the window is in the background.
    #[default]
    Flash,
    Both,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct TerminalConfig {
    /// Lines of output each pane keeps to scroll back through.
    pub scrollback: u32,
    pub cursor: Cursor,
    pub cursor_blink: bool,
    pub bell: Bell,
    /// Have the shells known to Beacon report the directory they are in,
    /// and mark their prompts.
    pub shell_integration: bool,
}

impl Default for TerminalConfig {
    fn default() -> Self {
        TerminalConfig { scrollback: 10_000, cursor: Cursor::Block, cursor_blink: false, bell: Bell::Flash, shell_integration: true }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct AgentConfig {
    /// The command line an agent's pane runs, in the agent's worktree.
    pub command: String,
    /// The repository agents are started in from the window, when it is
    /// not the directory Beacon was started from.
    pub repo: Option<PathBuf>,
}

impl Default for AgentConfig {
    fn default() -> Self {
        // Through the shell, so the pane stays open in the worktree when
        // the agent ends or is not installed.
        AgentConfig { command: if cfg!(windows) { "cmd.exe /k claude".into() } else { "claude".into() }, repo: None }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct UpdatesConfig {
    /// Look once a day whether a newer Beacon has been released. Nothing
    /// is downloaded until you ask for the update.
    pub check: bool,
}

impl Default for UpdatesConfig {
    fn default() -> Self {
        UpdatesConfig { check: true }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct WindowConfig {
    /// Start new windows with only the terminal panes visible.
    pub focus_mode: bool,
    pub status_bar: bool,
    pub vertical_tabs: bool,
    /// Opacity of the window and terminal background, 0.0 to 1.0.
    pub opacity: f32,
    /// Opacity of the active tab's highlight, 0.0 to 1.0.
    pub tab_opacity: f32,
    pub backdrop: Backdrop,
    /// Post-process shader effect on the terminal.
    pub shader: bool,
    /// A Ghostty / Shadertoy style GLSL file to use as that effect
    /// instead of the built-in one.
    pub shader_file: Option<PathBuf>,
    /// Two more, each applied to what the one before it draws.
    #[serde(rename = "shader-file-2")]
    pub shader_file_2: Option<PathBuf>,
    #[serde(rename = "shader-file-3")]
    pub shader_file_3: Option<PathBuf>,
    /// Space between the pane's edge and the terminal grid, logical pixels.
    pub padding: f32,
    /// How much panes without keyboard focus are dimmed, 0.0 to 0.8.
    pub dim_inactive: f32,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct ThemeConfig {
    /// A built-in theme to start from; the colours below change it.
    pub name: Option<String>,
    pub background: Option<Hex>,
    pub foreground: Option<Hex>,
    pub chrome: Option<Hex>,
    pub tab: Option<Hex>,
    pub accent: Option<Hex>,
    pub text: Option<Hex>,
    pub text_dim: Option<Hex>,
    pub panel: Option<Hex>,
    pub danger: Option<Hex>,
    pub selection: Option<Hex>,
    /// The terminal's cursor; the terminal text colour when unset.
    pub cursor: Option<Hex>,
    /// How far apart text and its background are kept, as a contrast
    /// ratio from 1 to 21. Text closer than this to what it is on is
    /// made darker or lighter until it is not. 1 changes nothing.
    pub minimum_contrast: f32,
    /// Single colours of the sixteen that programs ask for by number,
    /// by the names of [`crate::theme::PALETTE_NAMES`].
    pub palette: std::collections::BTreeMap<String, Hex>,
}

fn default_shell() -> String {
    if cfg!(windows) {
        return "cmd.exe".into();
    }
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into());
    // On macOS a terminal starts a login shell, as Terminal does: what is
    // set up for every session (Homebrew, for one) is in its login files.
    if cfg!(target_os = "macos") { format!("{shell} -l") } else { shell }
}

impl Default for Config {
    fn default() -> Self {
        Config { overridden: Vec::new(), shell: default_shell(), font: FontConfig::default(), window: WindowConfig::default(), theme: ThemeConfig::default(), terminal: TerminalConfig::default(), session: SessionConfig::default(), agent: AgentConfig::default(), updates: UpdatesConfig::default(), layout: Vec::new(), keys: Default::default(), dir: None, given: None, not_given: None }
    }
}

impl Default for FontConfig {
    fn default() -> Self {
        FontConfig { family: None, ui_family: None, size: 16.0, line_height: 1.3 }
    }
}

impl Default for WindowConfig {
    fn default() -> Self {
        WindowConfig { focus_mode: false, status_bar: true, vertical_tabs: false, opacity: 0.9, tab_opacity: 1.0, backdrop: Backdrop::None, shader: false, shader_file: None, shader_file_2: None, shader_file_3: None, padding: 10.0, dim_inactive: 0.35 }
    }
}

impl WindowConfig {
    /// Whether the window needs an alpha-capable surface at all.
    pub fn translucent(&self) -> bool {
        self.opacity < 1.0
    }
}

impl WindowConfig {
    /// The three shader settings, in the order they are applied.
    pub fn shader_slots(&self) -> [Option<&PathBuf>; 3] {
        [self.shader_file.as_ref(), self.shader_file_2.as_ref(), self.shader_file_3.as_ref()]
    }
}

impl Config {
    /// Where the configuration file lives on this platform.
    pub fn default_path() -> Option<PathBuf> {
        let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
        if cfg!(windows) {
            Some(var("APPDATA")?.join("Beacon").join("config.toml"))
        } else if cfg!(target_os = "macos") {
            Some(var("HOME")?.join("Library/Application Support/Beacon/config.toml"))
        } else {
            Some(var("XDG_CONFIG_HOME").or_else(|| var("HOME").map(|h| h.join(".config")))?.join("beacon").join("config.toml"))
        }
    }

    pub fn parse(text: &str) -> Result<Config, toml::de::Error> {
        let mut c: Config = toml::from_str(text)?;
        c.normalize();
        Ok(c)
    }

    /// Bring out-of-range values back into range. One that is no number
    /// at all (`nan`, `inf`: clamping leaves a NaN as it is) becomes the
    /// default.
    pub fn normalize(&mut self) {
        let (window, font) = (WindowConfig::default(), FontConfig::default());
        let within = |value: &mut f32, min: f32, max: f32, default: f32| *value = if value.is_finite() { value.clamp(min, max) } else { default };
        within(&mut self.window.opacity, 0.0, 1.0, window.opacity);
        within(&mut self.window.tab_opacity, 0.0, 1.0, window.tab_opacity);
        within(&mut self.window.padding, 0.0, 200.0, window.padding);
        within(&mut self.font.size, 6.0, 96.0, font.size);
        within(&mut self.font.line_height, 1.0, 2.0, font.line_height);
        within(&mut self.window.dim_inactive, 0.0, 0.8, window.dim_inactive);
        within(&mut self.theme.minimum_contrast, 1.0, 21.0, 1.0);
        self.terminal.scrollback = self.terminal.scrollback.min(1_000_000);
    }

    /// What the file says that means nothing, though it reads as TOML:
    /// a theme or a text colour by a name there is none of. Messages for
    /// the user, as [`crate::keys::Keymap::new`] gives them for `[keys]`.
    pub fn problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        if let Some(name) = self.theme.name.as_deref().filter(|name| crate::theme::Preset::find(name).is_none()) {
            let known: Vec<&str> = crate::theme::PRESETS.iter().map(|p| p.id).collect();
            problems.push(format!("[theme] \"{name}\" is not a theme, so {} is used; use one of: {}", known[0], known.join(", ")));
        }
        for name in self.theme.palette.keys().filter(|name| !crate::theme::PALETTE_NAMES.contains(&name.as_str())) {
            problems.push(format!("[theme.palette] \"{name}\" is not a text colour; use one of: {}", crate::theme::PALETTE_NAMES.join(", ")));
        }
        problems.extend(self.not_given.clone());
        problems
    }

    /// The file settings come from: the one named, or the default one.
    pub fn path(explicit: Option<&Path>) -> Option<PathBuf> {
        explicit.map(Path::to_path_buf).or_else(Self::default_path)
    }

    /// Read the settings file. A missing default file means defaults; any
    /// other problem is an error, so that a reload can keep what it has.
    pub fn read(explicit: Option<&Path>) -> Result<Config, String> {
        let Some(path) = Self::path(explicit) else { return Ok(Config::default()) };
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && explicit.is_none() => String::new(),
            Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
        };
        let mut config = Self::parse(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        config.dir = path.parent().map(Path::to_path_buf);
        config.take_given();
        Ok(config)
    }

    /// Where the colours another program gives are looked for.
    pub fn theme_file(&self) -> Option<PathBuf> {
        self.dir.as_ref().map(|dir| dir.join(THEME_FILE))
    }

    /// Read them. Mistakes in that file leave the settings as they are:
    /// they are not the user's.
    fn take_given(&mut self) {
        (self.given, self.not_given) = (None, None);
        let Some(path) = self.theme_file() else { return };
        let read = match std::fs::read_to_string(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(e) => Err(e.to_string()),
            Ok(text) => toml::from_str::<ThemeConfig>(&text).map_err(|e| e.to_string()),
        };
        match read {
            Ok(given) => self.given = Some(given),
            Err(e) => self.not_given = Some(format!("{}: {e}", path.display())),
        }
    }

    /// The shaders set, in the order they are applied; a slot left empty
    /// is passed over.
    pub fn shader_files(&self) -> Vec<&PathBuf> {
        self.window.shader_slots().into_iter().flatten().collect()
    }

    /// The custom shader files among them, as [`Config::shader_path`] gives them.
    pub fn shader_paths(&self) -> Vec<PathBuf> {
        self.shader_files().into_iter().filter_map(|file| self.shader_path(file)).collect()
    }

    /// Where the shader file `file` of the settings is, with `~` expanded
    /// and relative paths taken from the config file's directory. None
    /// for an effect that comes with Beacon.
    pub fn shader_path(&self, file: &Path) -> Option<PathBuf> {
        if crate::effects::named(file).is_some() {
            return None;
        }
        if let Some(path) = from_home(file) {
            return Some(path);
        }
        Some(match (&self.dir, file.is_relative()) {
            (Some(dir), true) => dir.join(file),
            _ => file.to_path_buf(),
        })
    }

    pub fn fonts(&self) -> Fonts {
        let mut f = Fonts::platform_default();
        f.line_height = self.font.line_height;
        if let Some(name) = &self.font.family {
            f.mono = name.clone();
        }
        if let Some(name) = &self.font.ui_family {
            f.ui = name.clone();
        }
        f
    }

    /// The built-in theme with the colours given and then this file's own
    /// applied.
    pub fn theme(&self) -> Theme {
        let named = |c: &ThemeConfig| c.name.as_deref().and_then(crate::theme::Preset::find).map(|p| p.theme());
        let Some(given) = &self.given else {
            return self.theme.over(named(&self.theme).unwrap_or_else(Theme::midnight));
        };
        // What the colours do not say (washes, borders) goes by whether
        // they are light or dark, not by the theme chosen here.
        let light = given.background.is_some_and(|Hex(v)| crate::theme::is_light(v));
        let base = named(given).unwrap_or_else(|| crate::theme::Preset::plain(light).theme());
        let mut t = given.over(base);
        if let Some(Hex(accent)) = given.accent {
            t.selected = beacon_ui::rgba(accent, if t.light { 0.20 } else { 0.16 });
        }
        self.theme.over(t)
    }
}

impl ThemeConfig {
    /// `t` with these colours in it.
    fn over(&self, mut t: Theme) -> Theme {
        let c = self;
        if let Some(Hex(v)) = c.background {
            t.term_bg = v;
        }
        if let Some(Hex(v)) = c.foreground {
            (t.term_fg, t.cursor) = (v, v);
        }
        if let Some(Hex(v)) = c.cursor {
            t.cursor = v;
        }
        if let Some(Hex(v)) = c.selection {
            t.selection = v;
        }
        for (value, slot) in [(c.chrome, &mut t.chrome), (c.tab, &mut t.tab_active), (c.accent, &mut t.accent), (c.text, &mut t.text), (c.text_dim, &mut t.text_dim), (c.panel, &mut t.panel), (c.danger, &mut t.danger)] {
            if let Some(Hex(v)) = value {
                *slot = rgb(v);
            }
        }
        for (name, slot) in crate::theme::PALETTE_NAMES.iter().zip(&mut t.palette) {
            if let Some(Hex(v)) = c.palette.get(*name) {
                *slot = *v;
            }
        }
        t
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_another_program_gives_stand_between_the_theme_and_ones_own() {
        let dir = std::env::temp_dir().join(format!("beacon-given-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (file, given) = (dir.join("config.toml"), dir.join(THEME_FILE));
        std::fs::write(&file, "[theme]\nname = \"ember\"\nselection = \"#010203\"\n").unwrap();
        let read = || Config::read(Some(&file)).unwrap();
        assert_eq!(read().theme().term_bg, crate::theme::Preset::find("ember").unwrap().theme().term_bg);

        std::fs::write(&given, "background = \"#fbf1c7\"\nforeground = \"#3c3836\"\naccent = \"#076678\"\nselection = \"#d5c4a1\"\n[palette]\nred = \"#cc241d\"\n").unwrap();
        let (c, t) = (read(), read().theme());
        assert_eq!((t.term_bg, t.term_fg, t.palette[1]), (0xfbf1c7, 0x3c3836, 0xcc241d));
        assert_eq!(t.selection, 0x010203, "the user's own colour stays");
        assert!(t.light, "light by what is given, whatever the theme chosen is");
        assert_eq!(t.selected, beacon_ui::rgba(0x076678, 0.20));
        assert!(c.problems().is_empty());

        // One that cannot be read is told, and changes nothing.
        std::fs::write(&given, "background = \"beige\"\n").unwrap();
        let c = read();
        assert!(c.problems()[0].contains(THEME_FILE) && !c.theme().light);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn single_text_colours_change_the_theme() {
        let c = Config::parse("[theme]\nname = \"ember\"\n[theme.palette]\nred = \"#ff0000\"\nbright-white = \"#fefefe\"\n").unwrap();
        let (theme, ember) = (c.theme(), crate::theme::Preset::find("ember").unwrap().theme());
        assert_eq!((theme.palette[1], theme.palette[15]), (0xff0000, 0xfefefe));
        assert_eq!(theme.palette[2], ember.palette[2], "the rest stays the theme's");
    }

    #[test]
    fn terminal_options_are_read() {
        let c = Config::parse("").unwrap();
        assert_eq!(c.terminal, TerminalConfig { scrollback: 10_000, cursor: Cursor::Block, cursor_blink: false, bell: Bell::Flash, shell_integration: true });
        let c = Config::parse("[terminal]\nscrollback = 99999999\ncursor = \"bar\"\ncursor-blink = true\nbell = \"both\"\n[theme]\nforeground = \"#eeeeee\"\n").unwrap();
        assert_eq!(c.terminal, TerminalConfig { scrollback: 1_000_000, cursor: Cursor::Bar, cursor_blink: true, bell: Bell::Both, shell_integration: true });
        assert_eq!(c.theme().cursor, 0xeeeeee, "the cursor follows the text colour");
        assert_eq!(Config::parse("[theme]\ncursor = \"#ff8800\"\n").unwrap().theme().cursor, 0xff8800, "until it has one of its own");
        assert!(Config::parse("[terminal]\ncursor = \"beam\"\n").is_err());
    }

    #[test]
    fn empty_file_gives_defaults() {
        let c = Config::parse("").unwrap();
        assert_eq!((c.window.opacity, c.window.tab_opacity, c.window.backdrop, c.font.size), (0.9, 1.0, Backdrop::None, 16.0));
        assert!(c.window.translucent());
    }

    #[test]
    fn example_file_parses_to_the_defaults() {
        let c = Config::parse(include_str!("../../../config.example.toml")).unwrap();
        let d = Config::default();
        assert_eq!((c.window.opacity, c.window.padding, c.window.shader, c.font.size), (d.window.opacity, d.window.padding, d.window.shader, d.font.size));
        assert_eq!(c.theme.background, None);
    }

    #[test]
    fn settings_are_read_and_clamped() {
        let c = Config::parse("shell = \"pwsh.exe\"\n[window]\nopacity = 0.8\ntab-opacity = 7\nbackdrop = \"acrylic\"\n[theme]\naccent = \"#ff8800\"\n[font]\nfamily = \"Consolas\"\n").unwrap();
        assert_eq!((c.shell.as_str(), c.window.opacity, c.window.tab_opacity, c.window.backdrop), ("pwsh.exe", 0.8, 1.0, Backdrop::Acrylic));
        assert!(c.window.translucent());
        assert_eq!(c.theme().accent, rgb(0xff8800));
        assert_eq!(c.fonts().mono, "Consolas");
    }

    #[test]
    fn values_that_are_no_number_become_the_default() {
        let c = Config::parse("[window]\nopacity = nan\ntab-opacity = inf\npadding = -inf\ndim-inactive = nan\n[font]\nsize = nan\nline-height = inf\n[theme]\nminimum-contrast = nan\n").unwrap();
        let d = Config::default();
        assert_eq!((c.window.opacity, c.window.tab_opacity, c.window.padding, c.window.dim_inactive), (d.window.opacity, d.window.tab_opacity, d.window.padding, d.window.dim_inactive));
        assert_eq!((c.font.size, c.font.line_height, c.theme.minimum_contrast), (d.font.size, d.font.line_height, 1.0));
        assert_eq!(Config::parse("").unwrap().theme.minimum_contrast, 1.0);
    }

    #[test]
    fn names_there_are_none_of_are_problems() {
        assert!(Config::parse("[theme]\nname = \" Ember\"\n[theme.palette]\nbright-red = \"#ff0000\"\n").unwrap().problems().is_empty());
        let c = Config::parse("[theme]\nname = \"embr\"\n[theme.palette]\nredd = \"#ff0000\"\nbrightblue = \"#0000ff\"\n").unwrap();
        let problems = c.problems();
        assert_eq!(problems.len(), 3, "{problems:?}");
        assert!(problems[0].starts_with("[theme] \"embr\" is not a theme, so midnight is used; use one of: midnight, "), "{problems:?}");
        assert!(problems[1].starts_with("[theme.palette] \"brightblue\" is not a text colour; use one of: black, red, ") && problems[2].contains("\"redd\""), "{problems:?}");
        assert_eq!(c.theme().term_bg, Theme::midnight().term_bg);
    }

    #[test]
    fn a_leading_tilde_is_the_home_directory() {
        let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from).unwrap();
        assert_eq!((from_home(Path::new("~")), from_home(Path::new("~/x/y.glsl"))), (Some(home.clone()), Some(home.join("x/y.glsl"))));
        assert_eq!((from_home(Path::new("x/~")), from_home(Path::new("~x"))), (None, None));
        assert_eq!(Config::default().shader_path(Path::new("~/glow.glsl")), Some(home.join("glow.glsl")));
    }

    #[test]
    fn shader_paths_resolve_against_the_config_directory() {
        let mut c = Config::parse("[window]\nshader-file = \"shaders/glow.glsl\"\n").unwrap();
        c.dir = Some(PathBuf::from("base"));
        assert_eq!(c.shader_paths(), [PathBuf::from("base").join("shaders/glow.glsl")]);
        assert!(Config::default().shader_paths().is_empty());
        // Three slots, applied in their order; an empty one is passed
        // over, and effects that come with Beacon are not files.
        let mut c = Config::parse("[window]\nshader-file-3 = \"/opt/last.glsl\"\nshader-file = \"builtin:glow\"\n").unwrap();
        c.dir = Some(PathBuf::from("base"));
        assert_eq!(c.shader_files(), [Path::new("builtin:glow"), Path::new("/opt/last.glsl")]);
        assert_eq!(c.shader_paths(), [PathBuf::from("/opt/last.glsl")]);
    }

    #[test]
    fn mistakes_are_errors_not_silently_ignored() {
        assert!(Config::parse("[window]\nopacty = 0.5\n").is_err(), "misspelled key");
        assert!(Config::parse("[theme]\naccent = \"blue\"\n").is_err(), "bad colour");
        assert!(Config::parse("[window]\nbackdrop = \"glass\"\n").is_err(), "unknown backdrop");
        // Layouts: sessions that start with tabs of their own.
        let with = Config::parse("[[layout]]\nname = \"api\"\ntabs = [{ dir = \"C:/work/api\", command = \"nvim\" }, { dir = \"~\" }, {}]\n\n[[layout]]\nname = \"notes\"\n").unwrap();
        assert_eq!(with.layout.iter().map(|l| (l.name.as_str(), l.tabs.len())).collect::<Vec<_>>(), [("api", 3), ("notes", 0)]);
        assert_eq!((with.layout[0].tabs[0].command.as_deref(), with.layout[0].tabs[0].place()), (Some("nvim"), Some(PathBuf::from("C:/work/api"))));
        assert!(with.layout[0].tabs[1].place().is_some_and(|home| home != std::path::Path::new("~")));
        assert_eq!(with.layout[0].tabs[2].place(), None);
        assert!(Config::parse("[[layout]]\nname = \"x\"\ntab = []\n").is_err());
    }
}
