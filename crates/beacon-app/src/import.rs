//! Bringing the look over from another terminal: the colours, the font
//! and its size, the window's opacity and padding, read from the
//! settings file that terminal keeps; and with them the shortcuts set
//! there for things Beacon does too. Windows Terminal, Alacritty,
//! Ghostty and kitty are known, including local Ghostty themes.

use crate::settings::Edit;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    WindowsTerminal,
    Alacritty,
    Ghostty,
    Kitty,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::WindowsTerminal => "Windows Terminal",
            Kind::Alacritty => "Alacritty",
            Kind::Ghostty => "Ghostty",
            Kind::Kitty => "kitty",
        }
    }
}

/// A terminal's settings file found on this computer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Source {
    pub kind: Kind,
    pub path: PathBuf,
}

/// The settings files of the terminals known here that this computer has.
pub fn sources() -> Vec<Source> {
    let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    let home = var("USERPROFILE").or_else(|| var("HOME"));
    let config = var("XDG_CONFIG_HOME").or_else(|| home.as_ref().map(|h| h.join(".config")));
    let mut all: Vec<(Kind, Option<PathBuf>)> = Vec::new();
    for package in ["Microsoft.WindowsTerminal_8wekyb3d8bbwe", "Microsoft.WindowsTerminalPreview_8wekyb3d8bbwe"] {
        all.push((Kind::WindowsTerminal, var("LOCALAPPDATA").map(|d| d.join("Packages").join(package).join("LocalState").join("settings.json"))));
    }
    all.push((Kind::WindowsTerminal, var("LOCALAPPDATA").map(|d| d.join("Microsoft").join("Windows Terminal").join("settings.json"))));
    all.push((Kind::Alacritty, var("APPDATA").map(|d| d.join("alacritty").join("alacritty.toml"))));
    all.push((Kind::Alacritty, config.as_ref().map(|d| d.join("alacritty").join("alacritty.toml"))));
    all.push((Kind::Alacritty, home.as_ref().map(|d| d.join(".alacritty.toml"))));
    all.push((Kind::Ghostty, config.as_ref().map(|d| d.join("ghostty").join("config"))));
    all.push((Kind::Ghostty, home.as_ref().map(|d| d.join("Library/Application Support/com.mitchellh.ghostty/config"))));
    all.push((Kind::Kitty, config.as_ref().map(|d| d.join("kitty").join("kitty.conf"))));
    let mut found: Vec<Source> = Vec::new();
    for (kind, path) in all {
        if let Some(path) = path.filter(|p| p.is_file())
            && !found.iter().any(|s| s.path == path)
        {
            found.push(Source { kind, path });
        }
    }
    found
}

/// What a terminal's settings say that Beacon has a setting for.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Found {
    pub background: Option<u32>,
    pub foreground: Option<u32>,
    pub cursor: Option<u32>,
    pub selection: Option<u32>,
    pub palette: [Option<u32>; 16],
    pub font: Option<String>,
    pub size: Option<f32>,
    /// From 0, see-through, to 1, solid.
    pub opacity: Option<f32>,
    pub padding: Option<f32>,
    /// Shortcuts: a key combination as Beacon writes one, and the name of
    /// what it does there.
    pub keys: Vec<(String, &'static str)>,
    /// How many shortcuts were for something Beacon does not do, or on
    /// keys it cannot bind.
    pub keys_left: usize,
    /// What could not be brought over, for the user to read.
    pub notes: Vec<String>,
}

/// A colour as these files write one: `#rgb`, `#rrggbb`, `#rrggbbaa`,
/// `0xrrggbb` or the six digits alone.
fn color(text: &str) -> Option<u32> {
    let text = text.trim().trim_matches(['"', '\'']);
    let digits = text.strip_prefix('#').or_else(|| text.strip_prefix("0x")).or_else(|| text.strip_prefix("0X")).unwrap_or(text);
    if !digits.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    match digits.len() {
        3 => {
            let v = u32::from_str_radix(digits, 16).ok()?;
            Some(((v >> 8) & 0xf) * 0x11_0000 + ((v >> 4) & 0xf) * 0x1100 + (v & 0xf) * 0x11)
        }
        6 => u32::from_str_radix(digits, 16).ok(),
        8 => u32::from_str_radix(&digits[..6], 16).ok(),
        _ => None,
    }
}

/// The first number in `text`.
fn number(text: &str) -> Option<f32> {
    let start = text.find(|c: char| c.is_ascii_digit() || c == '.')?;
    let rest = &text[start..];
    let end = rest.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(rest.len());
    rest[..end].parse().ok()
}

/// The first of a list of font families, without its quotes.
fn family(text: &str) -> Option<String> {
    let first = text.split(',').next()?.trim().trim_matches(['"', '\'']).trim();
    (!first.is_empty()).then(|| first.to_string())
}

/// A key combination as another terminal writes one, its parts given
/// apart, in Beacon's spelling; nothing when Beacon cannot bind it.
fn chord<'a>(parts: impl IntoIterator<Item = &'a str>) -> Option<String> {
    let mut words: Vec<&str> = Vec::new();
    let mut digit = String::new();
    for part in parts {
        let part = part.trim().to_ascii_lowercase();
        let word = match part.as_str() {
            "ctrl" | "control" => "ctrl",
            "shift" => "shift",
            "alt" | "opt" | "option" => "alt",
            "win" | "super" | "cmd" | "command" => "super",
            "," | "comma" => "comma",
            "." | "period" => "period",
            "/" | "slash" => "slash",
            "\\" | "backslash" => "backslash",
            ";" | "semicolon" => "semicolon",
            "'" | "quote" | "apostrophe" => "quote",
            "`" | "backquote" | "backtick" | "grave" | "grave_accent" => "backquote",
            "[" | "bracketleft" | "bracket_left" | "left_bracket" | "lbracket" => "bracketleft",
            "]" | "bracketright" | "bracket_right" | "right_bracket" | "rbracket" => "bracketright",
            "-" | "minus" | "hyphen" => "minus",
            "=" | "equal" | "equals" | "plus" => "equal",
            "pgup" | "pageup" | "page_up" => "pageup",
            "pgdn" | "pagedown" | "page_down" => "pagedown",
            "esc" | "escape" => "escape",
            "enter" | "return" => "enter",
            "del" | "delete" => "delete",
            "ins" | "insert" => "insert",
            "left" | "arrow_left" | "arrowleft" => "left",
            "right" | "arrow_right" | "arrowright" => "right",
            "up" | "arrow_up" | "arrowup" => "up",
            "down" | "arrow_down" | "arrowdown" => "down",
            "tab" | "space" | "home" | "end" | "backspace" => KEY_WORDS.iter().find(|w| **w == part)?,
            other => {
                // A letter, a digit (Alacritty writes Key0) or a function key.
                let other = other.strip_prefix("key").filter(|d| d.len() == 1).unwrap_or(other);
                let plain = other.len() == 1 && other.chars().all(|c| c.is_ascii_alphanumeric());
                let function = other.strip_prefix('f').is_some_and(|n| n.parse::<u8>().is_ok_and(|n| (1..=12).contains(&n)));
                if !plain && !function {
                    return None;
                }
                digit = other.to_string();
                ""
            }
        };
        words.push(word);
    }
    let text = words.iter().map(|w| if w.is_empty() { digit.as_str() } else { w }).collect::<Vec<_>>().join("+");
    // Modifiers first, as Beacon's own are written, and only what it can bind.
    crate::keys::Chord::parse(&text)?;
    let mut out: Vec<&str> = ["ctrl", "shift", "alt", "super"].into_iter().filter(|m| words.contains(m)).collect();
    out.extend(words.iter().map(|w| if w.is_empty() { digit.as_str() } else { w }).filter(|w| !["ctrl", "shift", "alt", "super"].contains(w)));
    Some(out.join("+"))
}

const KEY_WORDS: [&str; 5] = ["tab", "space", "home", "end", "backspace"];

/// What a command of Windows Terminal is called in Beacon.
fn windows_terminal_action(command: &serde_json::Value) -> Option<&'static str> {
    let name = command.as_str().or_else(|| command.get("action").and_then(|a| a.as_str()))?;
    let word = |key: &str| command.get(key).and_then(|v| v.as_str()).unwrap_or("");
    Some(match name {
        "copy" => "copy",
        "paste" => "paste",
        "newTab" => "new-tab",
        "nextTab" => "next-tab",
        "prevTab" => "previous-tab",
        "closeTab" => "close-tab",
        "closePane" => "close-pane",
        "find" => "find",
        "commandPalette" => "command-palette",
        "openSettings" => "settings",
        "togglePaneZoom" => "zoom-pane",
        "resetFontSize" => "reset-font-size",
        "scrollUpPage" => "scroll-page-up",
        "scrollDownPage" => "scroll-page-down",
        "markMode" => "vi-mode",
        "quit" | "closeWindow" => "quit",
        "splitPane" => match word("split") {
            "down" | "horizontal" | "up" => "split-down",
            _ => "split-right",
        },
        "moveFocus" => match word("direction") {
            "left" => "focus-left",
            "right" => "focus-right",
            "up" => "focus-up",
            "down" => "focus-down",
            _ => return None,
        },
        "adjustFontSize" => match command.get("delta").and_then(|d| d.as_f64()) {
            Some(by) if by > 0.0 => "increase-font-size",
            Some(by) if by < 0.0 => "decrease-font-size",
            _ => return None,
        },
        "scrollToMark" => match word("direction") {
            "previous" => "previous-prompt",
            "next" => "next-prompt",
            _ => return None,
        },
        _ => return None,
    })
}

/// What an action of Ghostty is called in Beacon.
fn ghostty_action(action: &str) -> Option<&'static str> {
    let (name, how) = action.split_once(':').unwrap_or((action, ""));
    Some(match (name, how) {
        ("copy_to_clipboard", _) => "copy",
        ("paste_from_clipboard", _) => "paste",
        ("new_tab", _) => "new-tab",
        ("next_tab", _) => "next-tab",
        ("previous_tab", _) => "previous-tab",
        ("close_tab", _) => "close-tab",
        ("close_surface", _) => "close-pane",
        ("new_split", "down" | "up") => "split-down",
        ("new_split", _) => "split-right",
        ("goto_split", "left") => "focus-left",
        ("goto_split", "right") => "focus-right",
        ("goto_split", "up" | "top") => "focus-up",
        ("goto_split", "down" | "bottom") => "focus-down",
        ("toggle_split_zoom", _) => "zoom-pane",
        ("increase_font_size", _) => "increase-font-size",
        ("decrease_font_size", _) => "decrease-font-size",
        ("reset_font_size", _) => "reset-font-size",
        ("scroll_page_up", _) => "scroll-page-up",
        ("scroll_page_down", _) => "scroll-page-down",
        ("jump_to_prompt", by) if by.starts_with('-') => "previous-prompt",
        ("jump_to_prompt", _) => "next-prompt",
        ("open_config", _) => "settings",
        ("toggle_command_palette", _) => "command-palette",
        ("toggle_maximize", _) => "toggle-maximize",
        ("quit" | "close_window", _) => "quit",
        _ => return None,
    })
}

/// What an action of kitty, with the words after it, is called in Beacon.
fn kitty_action(action: &str) -> Option<&'static str> {
    let mut words = action.split_whitespace();
    let name = words.next()?;
    let rest: Vec<&str> = words.collect();
    Some(match name {
        "copy_to_clipboard" | "copy_or_interrupt" => "copy",
        "paste_from_clipboard" => "paste",
        "new_tab" | "new_tab_with_cwd" => "new-tab",
        "next_tab" => "next-tab",
        "previous_tab" => "previous-tab",
        "close_tab" => "close-tab",
        "close_window" => "close-pane",
        "new_window" | "new_window_with_cwd" => "split-right",
        "launch" if rest.contains(&"--location=hsplit") => "split-down",
        "launch" if rest.contains(&"--location=vsplit") => "split-right",
        "neighboring_window" => match rest.first().copied() {
            Some("left") => "focus-left",
            Some("right") => "focus-right",
            Some("up" | "top") => "focus-up",
            Some("down" | "bottom") => "focus-down",
            _ => return None,
        },
        "change_font_size" => match rest.last().copied() {
            Some("0") => "reset-font-size",
            Some(by) if by.starts_with('-') => "decrease-font-size",
            Some(_) => "increase-font-size",
            None => return None,
        },
        "scroll_page_up" => "scroll-page-up",
        "scroll_page_down" => "scroll-page-down",
        "scroll_to_prompt" if rest.first().is_some_and(|by| by.starts_with('-')) => "previous-prompt",
        "scroll_to_prompt" => "next-prompt",
        "toggle_maximized" => "toggle-maximize",
        "edit_config_file" => "settings",
        "quit" => "quit",
        _ => return None,
    })
}

/// What an action of Alacritty is called in Beacon.
fn alacritty_action(action: &str) -> Option<&'static str> {
    Some(match action {
        "Copy" => "copy",
        "Paste" => "paste",
        "ToggleViMode" => "vi-mode",
        "IncreaseFontSize" => "increase-font-size",
        "DecreaseFontSize" => "decrease-font-size",
        "ResetFontSize" => "reset-font-size",
        "ScrollPageUp" => "scroll-page-up",
        "ScrollPageDown" => "scroll-page-down",
        "SearchForward" | "SearchBackward" => "find",
        "ToggleMaximized" => "toggle-maximize",
        "Minimize" => "minimize",
        "Quit" => "quit",
        _ => return None,
    })
}

impl Found {
    /// Note a shortcut of the other terminal: kept when Beacon has the
    /// action and can bind the keys, counted as left out otherwise.
    fn key(&mut self, keys: Option<String>, action: Option<&'static str>) {
        match (keys, action) {
            (Some(keys), Some(action)) => {
                self.keys.retain(|(old, _)| *old != keys);
                self.keys.push((keys, action));
            }
            _ => self.keys_left += 1,
        }
    }

    fn keys_note(&mut self) {
        if self.keys_left > 0 {
            let (n, were) = (self.keys_left, if self.keys_left == 1 { "shortcut is" } else { "shortcuts are" });
            self.notes.push(format!("{n} of its {were} for something Beacon does not do, or on keys it cannot bind, and left out."));
        }
    }
}

/// JSON as Windows Terminal writes it, with its comments and the commas
/// it allows before a closing bracket taken out.
fn plain_json(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut quoted = false;
    while let Some(c) = chars.next() {
        if quoted {
            out.push(c);
            match c {
                '\\' => out.extend(chars.next()),
                '"' => quoted = false,
                _ => {}
            }
        } else if c == '"' {
            quoted = true;
            out.push(c);
        } else if c == '/' && chars.peek() == Some(&'/') {
            for c in chars.by_ref() {
                if c == '\n' {
                    out.push('\n');
                    break;
                }
            }
        } else if c == '/' && chars.peek() == Some(&'*') {
            chars.next();
            let mut last = ' ';
            for c in chars.by_ref() {
                if last == '*' && c == '/' {
                    break;
                }
                last = c;
            }
        } else if c == '}' || c == ']' {
            // A comma before this, with only space between, goes.
            let kept = out.trim_end().len();
            if out[..kept].ends_with(',') {
                out.replace_range(kept - 1..kept, "");
            }
            out.push(c);
        } else {
            out.push(c);
        }
    }
    out
}

/// The colour schemes Windows Terminal comes with, which it does not
/// write to its settings file, in the form it writes its own.
const STOCK: &str = include_str!("wt-schemes.json");

fn windows_terminal(text: &str) -> Result<Found, String> {
    use serde_json::Value;
    let root: Value = serde_json::from_str(&plain_json(text)).map_err(|e| format!("it is not the JSON Windows Terminal writes: {e}"))?;
    let mut found = Found::default();
    let (defaults, list) = match root.get("profiles") {
        Some(Value::Object(profiles)) => (profiles.get("defaults").cloned(), profiles.get("list").and_then(Value::as_array).cloned().unwrap_or_default()),
        Some(Value::Array(list)) => (None, list.clone()),
        _ => (None, Vec::new()),
    };
    // The profile new tabs open with, and under it what all profiles share.
    let wanted = root.get("defaultProfile").and_then(Value::as_str).map(str::to_lowercase);
    let profile = list.iter().find(|p| wanted.is_some() && p.get("guid").and_then(Value::as_str).map(str::to_lowercase) == wanted).or(list.first()).cloned();
    let get = |key: &str| profile.as_ref().and_then(|p| p.get(key)).or_else(|| defaults.as_ref().and_then(|d| d.get(key))).cloned();
    // A profile's font may give the size alone, and leave the face to what all share.
    let font = |key: &str, old: &str| [&profile, &defaults].into_iter().flatten().find_map(|p| p.get("font").and_then(|f| f.get(key)).or_else(|| p.get(old)).cloned());
    found.font = font("face", "fontFace").as_ref().and_then(Value::as_str).and_then(family);
    found.size = font("size", "fontSize").and_then(|v| v.as_f64()).map(|v| v as f32);
    found.opacity = get("opacity").and_then(|v| v.as_f64()).map(|v| (v as f32 / 100.0).clamp(0.0, 1.0));
    found.padding = get("padding").and_then(|v| match v {
        Value::String(text) => number(&text),
        other => other.as_f64().map(|v| v as f32),
    });
    let scheme = get("colorScheme").and_then(|v| match v {
        Value::String(name) => Some(name),
        Value::Object(pair) => pair.get("dark").or(pair.get("light")).and_then(Value::as_str).map(str::to_string),
        _ => None,
    });
    let name = scheme.unwrap_or_else(|| "Campbell".to_string());
    // One in the file comes before one of the same name that it ships with.
    let stock: Value = serde_json::from_str(STOCK).unwrap_or(Value::Null);
    let named = |all: &Value| all.as_array().and_then(|all| all.iter().find(|s| s.get("name").and_then(Value::as_str) == Some(&name))).cloned();
    match root.get("schemes").and_then(named).or_else(|| named(&stock)) {
        Some(scheme) => {
            let at = |key: &str| scheme.get(key).and_then(Value::as_str).and_then(color);
            (found.background, found.foreground, found.cursor, found.selection) = (at("background"), at("foreground"), at("cursorColor"), at("selectionBackground"));
            let names = ["black", "red", "green", "yellow", "blue", "purple", "cyan", "white", "brightBlack", "brightRed", "brightGreen", "brightYellow", "brightBlue", "brightPurple", "brightCyan", "brightWhite"];
            for (slot, key) in found.palette.iter_mut().zip(names) {
                *slot = at(key);
            }
        }
        None => found.notes.push(format!("Its colour scheme \u{201c}{name}\u{201d} is not in the file and is not one Windows Terminal comes with, so the colours were left as they are.")),
    }
    // Shortcuts: beside their command, as it wrote them once, or in a
    // list of their own that names the command by its id.
    let actions = root.get("actions").and_then(Value::as_array).cloned().unwrap_or_default();
    let mut bound: Vec<(Value, Value)> = Vec::new();
    for action in &actions {
        if let (Some(keys), Some(command)) = (action.get("keys"), action.get("command")) {
            bound.push((keys.clone(), command.clone()));
        }
    }
    for binding in root.get("keybindings").and_then(Value::as_array).cloned().unwrap_or_default() {
        let id = binding.get("id").and_then(Value::as_str);
        let command = actions.iter().find(|a| id.is_some() && a.get("id").and_then(Value::as_str) == id).and_then(|a| a.get("command")).cloned();
        if let Some(keys) = binding.get("keys") {
            bound.push((keys.clone(), command.unwrap_or(Value::Null)));
        }
    }
    for (keys, command) in bound {
        // One combination, or the first of several.
        let keys = keys.as_str().or_else(|| keys.get(0).and_then(Value::as_str)).unwrap_or("");
        found.key(chord(keys.split('+')), windows_terminal_action(&command));
    }
    found.keys_note();
    Ok(found)
}

fn alacritty(text: &str) -> Result<Found, String> {
    let root: toml::Value = toml::from_str(text).map_err(|e| format!("it is not the TOML Alacritty reads: {e}"))?;
    let at = |path: &[&str]| path.iter().try_fold(&root, |value, key| value.get(key));
    let shade = |path: &[&str]| at(path).and_then(|v| v.as_str()).and_then(color);
    let real = |path: &[&str]| at(path).and_then(|v| v.as_float().or_else(|| v.as_integer().map(|n| n as f64))).map(|v| v as f32);
    let mut found = Found { background: shade(&["colors", "primary", "background"]), foreground: shade(&["colors", "primary", "foreground"]), cursor: shade(&["colors", "cursor", "cursor"]), selection: shade(&["colors", "selection", "background"]), ..Found::default() };
    let names = ["black", "red", "green", "yellow", "blue", "magenta", "cyan", "white"];
    for (n, name) in names.iter().enumerate() {
        found.palette[n] = shade(&["colors", "normal", name]);
        found.palette[n + 8] = shade(&["colors", "bright", name]);
    }
    found.font = at(&["font", "normal", "family"]).and_then(|v| v.as_str()).and_then(family);
    found.size = real(&["font", "size"]);
    found.opacity = real(&["window", "opacity"]).map(|v| v.clamp(0.0, 1.0));
    found.padding = real(&["window", "padding", "x"]);
    if at(&["general", "import"]).or(at(&["import"])).is_some() {
        found.notes.push("It reads other files too (import), which were not followed.".into());
    }
    let bindings = at(&["keyboard", "bindings"]).or(at(&["key_bindings"])).and_then(|v| v.as_array()).cloned().unwrap_or_default();
    for binding in bindings {
        let word = |key: &str| binding.get(key).and_then(|v| v.as_str()).unwrap_or("").to_string();
        let (key, mods) = (word("key"), word("mods"));
        let parts = mods.split('|').filter(|m| !m.trim().is_empty()).chain([key.as_str()]);
        found.key(chord(parts), alacritty_action(&word("action")));
    }
    found.keys_note();
    Ok(found)
}

/// Files of lines that are a key and a value: `key = value` for Ghostty,
/// `key value` for kitty. A line starting with `#` says nothing.
fn pairs(text: &str, equals: bool) -> Vec<(String, String)> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .filter_map(|line| if equals { line.split_once('=') } else { line.split_once(char::is_whitespace) })
        .map(|(key, value)| (key.trim().to_string(), value.trim().to_string()))
        .collect()
}

fn read_ghostty_theme(config: &Path, theme: &str) -> Option<String> {
    if matches!(theme, "" | "." | "..") || theme.contains(['/', '\\', ':']) {
        return None;
    }
    let themes = config.parent()?.join("themes").canonicalize().ok()?;
    let path = themes.join(theme).canonicalize().ok()?;
    if !path.starts_with(&themes) || !path.is_file() {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

fn ghostty(text: &str, config: Option<&Path>) -> Result<Found, String> {
    let settings = pairs(text, true);
    let theme = settings.iter().rev().find_map(|(key, value)| {
        (key == "theme").then(|| value.trim_matches('"').trim().to_owned())
    });
    let theme_text = theme.as_deref().and_then(|theme| read_ghostty_theme(config?, theme));
    // Theme colours are defaults. Explicit settings still win for each colour and palette slot.
    let theme_colours = theme_text.iter().flat_map(|text| pairs(text, true)).filter(|(key, _)| {
        matches!(key.as_str(), "background" | "foreground" | "cursor-color" | "selection-background" | "palette")
    });
    let mut found = Found::default();
    for (key, value) in theme_colours.chain(settings) {
        match key.as_str() {
            "background" => found.background = color(&value),
            "foreground" => found.foreground = color(&value),
            "cursor-color" => found.cursor = color(&value),
            "selection-background" => found.selection = color(&value),
            "palette" => {
                if let Some((n, shade)) = value.split_once('=')
                    && let Some(slot) = n.trim().parse::<usize>().ok().and_then(|n| found.palette.get_mut(n))
                {
                    *slot = color(shade);
                }
            }
            "font-family" if found.font.is_none() => found.font = family(&value),
            "font-size" => found.size = number(&value),
            "background-opacity" => found.opacity = number(&value).map(|v| v.clamp(0.0, 1.0)),
            "window-padding-x" => found.padding = number(&value),
            // `keys=action`; a word and a colon before the keys says how
            // widely they hold, and `>` joins keys pressed one after another.
            "keybind" => {
                if let Some((keys, action)) = value.rsplit_once('=').filter(|(keys, _)| !keys.is_empty()) {
                    let keys = keys.rsplit(':').next().unwrap_or(keys);
                    found.key(if keys.contains('>') { None } else { chord(keys.split('+')) }, ghostty_action(action.trim()));
                }
            }
            _ => {}
        }
    }
    found.keys_note();
    if let Some(theme) = theme.filter(|_| theme_text.is_none() && found.background.is_none()) {
        found.notes.push(format!("Its theme \u{201c}{theme}\u{201d} is a file of Ghostty\u{2019}s own, which was not read, so the colours were left as they are."));
    }
    Ok(found)
}

fn kitty(text: &str) -> Result<Found, String> {
    let mut found = Found::default();
    let all = pairs(text, false);
    // The modifiers `kitty_mod` stands for, wherever in the file they are set.
    let kitty_mod = all.iter().rev().find(|(key, _)| key == "kitty_mod").map_or("ctrl+shift".to_string(), |(_, value)| value.clone());
    for (key, value) in all {
        match key.as_str() {
            "map" => {
                let (keys, action) = value.split_once(char::is_whitespace).unwrap_or((&value, ""));
                let keys = keys.replace("kitty_mod", &kitty_mod);
                found.key(if keys.contains('>') { None } else { chord(keys.split('+')) }, kitty_action(action));
            }
            "background" => found.background = color(&value),
            "foreground" => found.foreground = color(&value),
            "cursor" => found.cursor = color(&value),
            "selection_background" => found.selection = color(&value),
            "font_family" => found.font = family(&value).filter(|name| name != "monospace"),
            "font_size" => found.size = number(&value),
            "background_opacity" => found.opacity = number(&value).map(|v| v.clamp(0.0, 1.0)),
            "window_padding_width" => found.padding = number(&value),
            "include" => found.notes.push(format!("It reads {value} too, which was not followed.")),
            _ => {
                if let Some(slot) = key.strip_prefix("color").and_then(|n| n.parse::<usize>().ok()).and_then(|n| found.palette.get_mut(n)) {
                    *slot = color(&value);
                }
            }
        }
    }
    found.keys_note();
    Ok(found)
}

/// What the settings file `text` of a terminal of this kind says.
pub fn parse(kind: Kind, text: &str) -> Result<Found, String> {
    match kind {
        Kind::WindowsTerminal => windows_terminal(text),
        Kind::Alacritty => alacritty(text),
        Kind::Ghostty => ghostty(text, None),
        Kind::Kitty => kitty(text),
    }
}

pub fn read(source: &Source) -> Result<Found, String> {
    let text = std::fs::read_to_string(&source.path).map_err(|e| format!("Cannot read {}: {e}", source.path.display()))?;
    let found = match source.kind {
        Kind::Ghostty => ghostty(&text, Some(&source.path)),
        kind => parse(kind, &text),
    };
    found.map_err(|e| format!("{}: {e}", source.path.display()))
}

/// `a` with `t` of `b` mixed in.
fn mix(a: u32, b: u32, t: f32) -> u32 {
    let part = |shift: u32| {
        let (a, b) = (((a >> shift) & 0xff) as f32, ((b >> shift) & 0xff) as f32);
        ((a + (b - a) * t).round() as u32).min(255) << shift
    };
    part(16) | part(8) | part(0)
}

fn light(rgb: u32) -> bool {
    let part = |shift: u32| ((rgb >> shift) & 0xff) as f32 / 255.0;
    0.2126 * part(16) + 0.7152 * part(8) + 0.0722 * part(0) > 0.5
}

impl Found {
    pub fn is_empty(&self) -> bool {
        self.edits().is_empty()
    }

    /// The changes to Beacon's settings file that give it this look.
    /// Around the terminal's own colours the window's are made to suit:
    /// a built-in theme of the same lightness, with its bars, panels and
    /// text taken from the background and the text colour.
    pub fn edits(&self) -> Vec<Edit> {
        let hex = |rgb: u32| format!("#{rgb:06x}");
        let set = |path: &[&str], value: crate::settings::Val| Edit { path: path.iter().map(|s| s.to_string()).collect(), value: Some(value) };
        let unset = |path: &[&str]| Edit { path: path.iter().map(|s| s.to_string()).collect(), value: None };
        let mut edits = Vec::new();
        if let Some(bg) = self.background {
            let fg = self.foreground.unwrap_or(if light(bg) { 0x1f2328 } else { 0xd8dee9 });
            edits.push(set(&["theme", "name"], if light(bg) { "paper" } else { "midnight" }.into()));
            edits.push(set(&["theme", "background"], hex(bg).into()));
            edits.push(set(&["theme", "foreground"], hex(fg).into()));
            edits.push(set(&["theme", "chrome"], hex(mix(bg, 0x000000, if light(bg) { 0.07 } else { 0.28 })).into()));
            edits.push(set(&["theme", "tab"], hex(mix(bg, fg, 0.14)).into()));
            edits.push(set(&["theme", "panel"], hex(mix(bg, fg, 0.06)).into()));
            edits.push(set(&["theme", "text"], hex(fg).into()));
            edits.push(set(&["theme", "text-dim"], hex(mix(fg, bg, 0.42)).into()));
            match self.palette[12].or(self.palette[4]) {
                Some(blue) => edits.push(set(&["theme", "accent"], hex(blue).into())),
                None => edits.push(unset(&["theme", "accent"])),
            }
            // Beacon keeps the text's colour where it is selected: a
            // selection colour that text could not be read on is left out.
            let selection = self.selection.filter(|&rgb| light(rgb) != light(fg));
            for (key, value) in [("cursor", self.cursor), ("selection", selection)] {
                match value {
                    Some(rgb) => edits.push(set(&["theme", key], hex(rgb).into())),
                    None => edits.push(unset(&["theme", key])),
                }
            }
            edits.push(unset(&["theme", "danger"]));
        } else if let Some(fg) = self.foreground {
            edits.push(set(&["theme", "foreground"], hex(fg).into()));
        }
        for (name, shade) in crate::theme::PALETTE_NAMES.iter().zip(self.palette) {
            if let Some(rgb) = shade {
                edits.push(set(&["theme", "palette", name], hex(rgb).into()));
            }
        }
        if let Some(font) = &self.font {
            edits.push(set(&["font", "family"], font.as_str().into()));
        }
        if let Some(size) = self.size.filter(|s| (4.0..=96.0).contains(s)) {
            edits.push(set(&["font", "size"], ((size as f64 * 10.0).round() / 10.0).into()));
        }
        if let Some(opacity) = self.opacity {
            edits.push(set(&["window", "opacity"], ((opacity as f64 * 100.0).round() / 100.0).into()));
        }
        if let Some(padding) = self.padding.filter(|p| (0.0..=200.0).contains(p)) {
            edits.push(set(&["window", "padding"], (padding as f64).round().into()));
        }
        for (keys, action) in &self.keys {
            edits.push(set(&["keys", keys], (*action).into()));
        }
        edits
    }

    /// What was found, in a line for the user.
    pub fn summary(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        let shades = self.palette.iter().flatten().count();
        if self.background.is_some() || self.foreground.is_some() || shades > 0 {
            parts.push("its colours".into());
        }
        match (&self.font, self.size) {
            (Some(font), Some(size)) => parts.push(format!("the font {font} at {size}")),
            (Some(font), None) => parts.push(format!("the font {font}")),
            (None, Some(size)) => parts.push(format!("the font size {size}")),
            (None, None) => {}
        }
        if let Some(opacity) = self.opacity {
            parts.push(format!("opacity {}%", (opacity * 100.0).round()));
        }
        if self.padding.is_some() {
            parts.push("padding".into());
        }
        match self.keys.len() {
            0 => {}
            1 => parts.push("1 shortcut".into()),
            n => parts.push(format!("{n} shortcuts")),
        }
        parts.join(", ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn colours_are_read_in_every_way_they_are_written() {
        assert_eq!(color("#0C0c0c"), Some(0x0c0c0c));
        assert_eq!(color("\"#fa3\""), Some(0xffaa33));
        assert_eq!(color("0x1d1f21"), Some(0x1d1f21));
        assert_eq!(color("1d1f21"), Some(0x1d1f21));
        assert_eq!(color("#11223380"), Some(0x112233), "see-through colours lose that");
        for bad in ["", "#12", "red", "#gggggg", "#1234567"] {
            assert_eq!(color(bad), None, "{bad}");
        }
        assert_eq!((number("8, 8, 8, 8"), number("12.5pt"), number("none")), (Some(8.0), Some(12.5), None));
        assert_eq!(family("'Cascadia Code', Consolas").as_deref(), Some("Cascadia Code"));
    }

    #[test]
    fn windows_terminal_gives_its_default_profile_and_scheme() {
        let text = r##"// Made by hand.
        {
            "defaultProfile": "{B}",
            "profiles": {
                "defaults": { "font": { "face": "Cascadia Code", "size": 11 }, "opacity": 85, },
                "list": [
                    { "guid": "{a}", "name": "cmd", "colorScheme": "Other" },
                    { "guid": "{b}", "name": "pwsh", "colorScheme": "Mine", "padding": "12, 8", /* wide */ "font": { "size": 13.5 } },
                ],
            },
            "schemes": [
                { "name": "Mine", "background": "#101418", "foreground": "#E6E6E6", "cursorColor": "#FFFFFF", "selectionBackground": "#335577",
                  "black": "#000000", "red": "#FF5555", "purple": "#BD93F9", "brightWhite": "#FFFFFF", "url": "http://x//y" },
            ],
        }"##;
        let found = parse(Kind::WindowsTerminal, text).unwrap();
        assert_eq!((found.background, found.foreground, found.cursor, found.selection), (Some(0x101418), Some(0xe6e6e6), Some(0xffffff), Some(0x335577)));
        assert_eq!((found.palette[0], found.palette[1], found.palette[5], found.palette[15], found.palette[2]), (Some(0), Some(0xff5555), Some(0xbd93f9), Some(0xffffff), None));
        assert_eq!((found.font.as_deref(), found.size, found.opacity, found.padding), (Some("Cascadia Code"), Some(13.5), Some(0.85), Some(12.0)));
        assert!(found.notes.is_empty());

        // No scheme named: the one Windows Terminal starts with.
        let plain = parse(Kind::WindowsTerminal, r#"{ "profiles": { "list": [ { "name": "cmd" } ] } }"#).unwrap();
        assert_eq!((plain.background, plain.palette[4]), (Some(0x0c0c0c), Some(0x0037da)));
        // One it comes with is known without being in the file.
        let stock = parse(Kind::WindowsTerminal, r#"{ "profiles": { "defaults": { "colorScheme": { "dark": "One Half Dark", "light": "One Half Light" } }, "list": [] } }"#).unwrap();
        assert_eq!((stock.background, stock.foreground, stock.palette[4], stock.palette[8]), (Some(0x282c34), Some(0xdcdfe4), Some(0x61afef), Some(0x5a6374)));
        let stock = parse(Kind::WindowsTerminal, r#"{ "profiles": { "defaults": { "colorScheme": "Dark+" } } }"#).unwrap();
        assert_eq!((stock.background, stock.selection), (Some(0x1e1e1e), Some(0xffffff)));
        let text = crate::settings::apply("", &stock.edits()).unwrap();
        assert!(!text.contains("selection"), "light text could not be read on a white selection: {text}");
        // Every one of them is whole.
        let all: Value = serde_json::from_str(STOCK).unwrap();
        assert!(all.as_array().unwrap().len() >= 14);
        for scheme in all.as_array().unwrap() {
            let text = format!(r#"{{ "profiles": {{ "defaults": {{ "colorScheme": {} }} }} }}"#, scheme["name"]);
            let found = parse(Kind::WindowsTerminal, &text).unwrap();
            assert!(found.background.is_some() && found.foreground.is_some() && found.palette.iter().all(Option::is_some) && found.notes.is_empty(), "{}", scheme["name"]);
        }
        // One nobody knows is said to be missing.
        let other = parse(Kind::WindowsTerminal, r#"{ "profiles": { "defaults": { "colorScheme": "Mine Alone" } } }"#).unwrap();
        assert_eq!(other.background, None);
        assert!(other.notes[0].contains("Mine Alone") && other.is_empty());
        assert!(parse(Kind::WindowsTerminal, "not json").is_err());
    }

    #[test]
    fn alacritty_ghostty_and_kitty_are_read() {
        let found = parse(Kind::Alacritty, "[general]\nimport = [\"theme.toml\"]\n[window]\nopacity = 0.9\npadding = { x = 6, y = 4 }\n[font]\nsize = 12\nnormal = { family = \"JetBrains Mono\" }\n[colors.primary]\nbackground = \"0x1d1f21\"\nforeground = \"#c5c8c6\"\n[colors.normal]\nred = \"#cc6666\"\n[colors.bright]\nred = \"#ff3334\"\n").unwrap();
        assert_eq!((found.background, found.foreground, found.palette[1], found.palette[9]), (Some(0x1d1f21), Some(0xc5c8c6), Some(0xcc6666), Some(0xff3334)));
        assert_eq!((found.font.as_deref(), found.size, found.opacity, found.padding, found.notes.len()), (Some("JetBrains Mono"), Some(12.0), Some(0.9), Some(6.0), 1));

        let found = parse(Kind::Ghostty, "# mine\nfont-family = \"Berkeley Mono\"\nfont-family = Symbols\nfont-size = 14\nbackground = 282c34\nforeground = #ffffff\npalette = 1=#e06c75\npalette = 12=#61afef\nbackground-opacity = 0.95\nwindow-padding-x = 10\n").unwrap();
        assert_eq!((found.background, found.foreground, found.palette[1], found.palette[12]), (Some(0x282c34), Some(0xffffff), Some(0xe06c75), Some(0x61afef)));
        assert_eq!((found.font.as_deref(), found.size, found.opacity, found.padding), (Some("Berkeley Mono"), Some(14.0), Some(0.95), Some(10.0)));
        assert!(parse(Kind::Ghostty, "theme = \"nord\"\n").unwrap().notes[0].contains("nord"));

        let found = parse(Kind::Kitty, "font_family      Fira Code\nfont_size 11.0\nbackground #fdf6e3\nforeground #657b83\ncolor0 #073642\ncolor15 #fdf6e3\ncursor #586e75\nbackground_opacity 1.0\nwindow_padding_width 4 8\ninclude theme.conf\n").unwrap();
        assert_eq!((found.background, found.foreground, found.cursor, found.palette[0], found.palette[15]), (Some(0xfdf6e3), Some(0x657b83), Some(0x586e75), Some(0x073642), Some(0xfdf6e3)));
        assert_eq!((found.font.as_deref(), found.size, found.opacity, found.padding, found.notes.len()), (Some("Fira Code"), Some(11.0), Some(1.0), Some(4.0), 1));
    }

    #[test]
    fn ghostty_import_reads_local_theme_colours() {
        let dir = std::env::temp_dir().join(format!("beacon-ghostty-theme-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let themes = dir.join("themes");
        std::fs::create_dir(&themes).unwrap();
        std::fs::write(
            themes.join("My Theme"),
            "background = #123456\nforeground = #abcdef\ncursor-color = #334455\nselection-background = #223344\npalette = 1=#aa0000\npalette = 2=#00aa00\nfont-family = Theme Font\n",
        ).unwrap();
        let source = Source { kind: Kind::Ghostty, path: dir.join("config") };
        std::fs::write(
            &source.path,
            "foreground = #ffffff\ntheme = \"My Theme\"\npalette = 1=#bb0000\nfont-size = 12\n",
        ).unwrap();
        let found = read(&source).unwrap();

        std::fs::write(&source.path, "theme = Built-in Theme\n").unwrap();
        let missing = read(&source).unwrap();

        std::fs::write(dir.join("elsewhere"), "background = #112233\n").unwrap();
        std::fs::write(&source.path, "theme = ../elsewhere\n").unwrap();
        let outside = read(&source).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();

        assert_eq!(found.background, Some(0x123456));
        assert_eq!(found.foreground, Some(0xffffff));
        assert_eq!(found.cursor, Some(0x334455));
        assert_eq!(found.selection, Some(0x223344));
        assert_eq!(found.palette[1], Some(0xbb0000));
        assert_eq!(found.palette[2], Some(0x00aa00));
        assert_eq!(found.font, None);
        assert_eq!(found.size, Some(12.0));
        assert!(found.notes.is_empty());
        assert_eq!(missing.background, None);
        assert!(missing.notes[0].contains("Built-in Theme"));
        assert_eq!(outside.background, None);
    }

    #[test]
    fn shortcuts_come_over_for_what_beacon_does_too() {
        let keys = |found: &Found| found.keys.iter().map(|(k, a)| format!("{k}={a}")).collect::<Vec<_>>().join(" ");
        // Windows Terminal, in the way it writes them now and the way it did.
        let found = parse(Kind::WindowsTerminal, r#"{
            "actions": [
                { "command": { "action": "sendInput", "input": "\n" }, "id": "User.sendInput" },
                { "command": { "action": "copy", "singleLine": false }, "id": "User.copy" },
                { "command": { "action": "splitPane", "split": "auto" }, "id": "User.split" },
                { "command": { "action": "moveFocus", "direction": "left" }, "keys": "alt+left" },
                { "command": "find", "keys": ["ctrl+shift+f", "f3"] },
                { "command": "paste", "keys": "ctrl+numpad_0" }
            ],
            "keybindings": [
                { "id": "User.sendInput", "keys": "shift+enter" },
                { "id": "User.split", "keys": "alt+shift+d" },
                { "id": "User.copy", "keys": "ctrl+c" },
                { "id": "Terminal.Unknown", "keys": "ctrl+," }
            ]
        }"#).unwrap();
        assert_eq!(keys(&found), "alt+left=focus-left ctrl+shift+f=find shift+alt+d=split-right ctrl+c=copy");
        assert_eq!(found.keys_left, 3);
        assert!(found.notes.last().unwrap().starts_with("3 of its shortcuts are"), "{:?}", found.notes);
        assert!(found.summary().ends_with("4 shortcuts"));
        // They become [keys] entries the config reads without complaint.
        let text = crate::settings::apply("", &found.edits()).unwrap();
        let config = crate::config::Config::parse(&text).unwrap();
        assert!(crate::keys::Keymap::new(&config.keys).1.is_empty(), "{text}");
        assert_eq!(config.keys.get("shift+alt+d").map(String::as_str), Some("split-right"));

        let found = parse(Kind::Alacritty, "[[keyboard.bindings]]\nkey = \"V\"\nmods = \"Control|Shift\"\naction = \"Paste\"\n[[keyboard.bindings]]\nkey = \"Key0\"\nmods = \"Control\"\naction = \"ResetFontSize\"\n[[keyboard.bindings]]\nkey = \"N\"\nmods = \"Control\"\naction = \"SpawnNewInstance\"\n").unwrap();
        assert_eq!((keys(&found).as_str(), found.keys_left), ("ctrl+shift+v=paste ctrl+0=reset-font-size", 1));

        let found = parse(Kind::Ghostty, "keybind = ctrl+shift+t=new_tab\nkeybind = global:cmd+grave_accent=toggle_quick_terminal\nkeybind = super+d=new_split:right\nkeybind = ctrl+a>n=new_window\nkeybind = alt+page_up=jump_to_prompt:-1\nkeybind = ctrl+equal=increase_font_size:1\n").unwrap();
        assert_eq!((keys(&found).as_str(), found.keys_left), ("ctrl+shift+t=new-tab super+d=split-right alt+pageup=previous-prompt ctrl+equal=increase-font-size", 2));

        let found = parse(Kind::Kitty, "map kitty_mod+enter launch --location=hsplit --cwd=current\nmap ctrl+shift+left neighboring_window left\nmap kitty_mod+minus change_font_size all -2.0\nmap f11 toggle_fullscreen\nmap ctrl+a>c new_tab\nkitty_mod ctrl+alt\n").unwrap();
        assert_eq!((keys(&found).as_str(), found.keys_left), ("ctrl+alt+enter=split-down ctrl+shift+left=focus-left ctrl+alt+minus=decrease-font-size", 2));

        assert_eq!(chord("Ctrl+Shift+PgUp".split('+')).as_deref(), Some("ctrl+shift+pageup"));
        assert_eq!(chord("shift+ctrl+f5".split('+')).as_deref(), Some("ctrl+shift+f5"));
        assert_eq!((chord("ctrl+numpad_0".split('+')), chord(["ctrl"]), chord("ctrl+f13".split('+'))), (None, None, None));
    }

    /// Whatever terminals this computer has: their files are read without a mistake.
    #[test]
    fn the_settings_found_here_are_read() {
        for source in sources() {
            let found = read(&source).unwrap_or_else(|e| panic!("{}: {e}", source.kind.name()));
            eprintln!("{}: {} ({} notes)", source.kind.name(), found.summary(), found.notes.len());
            let text = crate::settings::apply("", &found.edits()).unwrap();
            crate::config::Config::parse(&text).unwrap_or_else(|e| panic!("{}: {e}", source.kind.name()));
        }
    }

    #[test]
    fn what_is_found_becomes_settings_beacon_reads() {
        let found = parse(Kind::Kitty, "background #fdf6e3\nforeground #657b83\ncolor4 #268bd2\nfont_family Fira Code\nfont_size 11.5\nbackground_opacity 0.9\n").unwrap();
        assert_eq!(found.summary(), "its colours, the font Fira Code at 11.5, opacity 90%");
        let text = crate::settings::apply("[theme]\nname = \"ember\"\ndanger = \"#ff0000\"\ncursor = \"#00ff00\"\n", &found.edits()).unwrap();
        let config = crate::config::Config::parse(&text).unwrap();
        let theme = config.theme();
        assert!(theme.light, "a light background takes a light theme around it");
        assert_eq!((theme.term_bg, theme.term_fg, theme.palette[4], theme.cursor), (0xfdf6e3, 0x657b83, 0x268bd2, 0x657b83));
        assert_eq!((config.font.family.as_deref(), config.font.size, config.window.opacity), (Some("Fira Code"), 11.5, 0.9));
        assert!(!text.contains("danger") && !text.contains("#00ff00"), "colours of the look before are gone: {text}");
        // Nothing found changes nothing.
        assert!(Found::default().is_empty() && Found::default().summary().is_empty());
    }
}
