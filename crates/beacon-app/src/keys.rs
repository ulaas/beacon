//! Keyboard shortcuts: chords, the built-in bindings, and the user's
//! changes from the `[keys]` section of the config file.

use crate::{panes::Move, shell::Action};
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use winit::keyboard::{KeyCode, ModifiersState};

/// A key together with the modifiers held. Keys are physical positions,
/// so bindings do not move when the keyboard layout changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Chord {
    ctrl: bool,
    shift: bool,
    alt: bool,
    sup: bool,
    key: KeyCode,
}

/// Key names as written in the config file, with how they are displayed.
const KEYS: &[(&str, KeyCode, &str)] = &[
    ("a", KeyCode::KeyA, "A"),
    ("b", KeyCode::KeyB, "B"),
    ("c", KeyCode::KeyC, "C"),
    ("d", KeyCode::KeyD, "D"),
    ("e", KeyCode::KeyE, "E"),
    ("f", KeyCode::KeyF, "F"),
    ("g", KeyCode::KeyG, "G"),
    ("h", KeyCode::KeyH, "H"),
    ("i", KeyCode::KeyI, "I"),
    ("j", KeyCode::KeyJ, "J"),
    ("k", KeyCode::KeyK, "K"),
    ("l", KeyCode::KeyL, "L"),
    ("m", KeyCode::KeyM, "M"),
    ("n", KeyCode::KeyN, "N"),
    ("o", KeyCode::KeyO, "O"),
    ("p", KeyCode::KeyP, "P"),
    ("q", KeyCode::KeyQ, "Q"),
    ("r", KeyCode::KeyR, "R"),
    ("s", KeyCode::KeyS, "S"),
    ("t", KeyCode::KeyT, "T"),
    ("u", KeyCode::KeyU, "U"),
    ("v", KeyCode::KeyV, "V"),
    ("w", KeyCode::KeyW, "W"),
    ("x", KeyCode::KeyX, "X"),
    ("y", KeyCode::KeyY, "Y"),
    ("z", KeyCode::KeyZ, "Z"),
    ("0", KeyCode::Digit0, "0"),
    ("1", KeyCode::Digit1, "1"),
    ("2", KeyCode::Digit2, "2"),
    ("3", KeyCode::Digit3, "3"),
    ("4", KeyCode::Digit4, "4"),
    ("5", KeyCode::Digit5, "5"),
    ("6", KeyCode::Digit6, "6"),
    ("7", KeyCode::Digit7, "7"),
    ("8", KeyCode::Digit8, "8"),
    ("9", KeyCode::Digit9, "9"),
    ("f1", KeyCode::F1, "F1"),
    ("f2", KeyCode::F2, "F2"),
    ("f3", KeyCode::F3, "F3"),
    ("f4", KeyCode::F4, "F4"),
    ("f5", KeyCode::F5, "F5"),
    ("f6", KeyCode::F6, "F6"),
    ("f7", KeyCode::F7, "F7"),
    ("f8", KeyCode::F8, "F8"),
    ("f9", KeyCode::F9, "F9"),
    ("f10", KeyCode::F10, "F10"),
    ("f11", KeyCode::F11, "F11"),
    ("f12", KeyCode::F12, "F12"),
    ("left", KeyCode::ArrowLeft, "Left"),
    ("right", KeyCode::ArrowRight, "Right"),
    ("up", KeyCode::ArrowUp, "Up"),
    ("down", KeyCode::ArrowDown, "Down"),
    ("pageup", KeyCode::PageUp, "PageUp"),
    ("pagedown", KeyCode::PageDown, "PageDown"),
    ("home", KeyCode::Home, "Home"),
    ("end", KeyCode::End, "End"),
    ("insert", KeyCode::Insert, "Insert"),
    ("delete", KeyCode::Delete, "Delete"),
    ("tab", KeyCode::Tab, "Tab"),
    ("enter", KeyCode::Enter, "Enter"),
    ("space", KeyCode::Space, "Space"),
    ("escape", KeyCode::Escape, "Esc"),
    ("backspace", KeyCode::Backspace, "Backspace"),
    ("minus", KeyCode::Minus, "-"),
    ("equal", KeyCode::Equal, "="),
    ("comma", KeyCode::Comma, ","),
    ("period", KeyCode::Period, "."),
    ("slash", KeyCode::Slash, "/"),
    ("backslash", KeyCode::Backslash, "\\"),
    ("semicolon", KeyCode::Semicolon, ";"),
    ("quote", KeyCode::Quote, "'"),
    ("backquote", KeyCode::Backquote, "`"),
    ("bracketleft", KeyCode::BracketLeft, "["),
    ("bracketright", KeyCode::BracketRight, "]"),
];

/// Action names as written in the config file.
const ACTIONS: &[(&str, Action)] = &[
    ("command-palette", Action::TogglePalette),
    ("new-tab", Action::NewTab),
    ("close-tab", Action::CloseCurrentTab),
    ("next-tab", Action::NextTab),
    ("previous-tab", Action::PrevTab),
    ("split-right", Action::SplitRight),
    ("split-down", Action::SplitDown),
    ("close-pane", Action::ClosePane),
    ("zoom-pane", Action::ZoomPane),
    ("increase-font-size", Action::FontBigger),
    ("decrease-font-size", Action::FontSmaller),
    ("reset-font-size", Action::FontReset),
    ("focus-left", Action::FocusPane(Move::Left)),
    ("focus-right", Action::FocusPane(Move::Right)),
    ("focus-up", Action::FocusPane(Move::Up)),
    ("focus-down", Action::FocusPane(Move::Down)),
    ("copy", Action::Copy),
    ("paste", Action::Paste),
    ("scroll-page-up", Action::ScrollPageUp),
    ("scroll-page-down", Action::ScrollPageDown),
    ("previous-prompt", Action::PrevPrompt),
    ("next-prompt", Action::NextPrompt),
    ("toggle-shader", Action::ToggleShader),
    ("toggle-maximize", Action::ToggleMaximize),
    ("minimize", Action::Minimize),
    ("quit", Action::CloseWindow),
    ("settings", Action::ToggleSettings),
    ("new-agent", Action::NewAgent),
    ("review-agents", Action::Review),
    ("toggle-sidebar", Action::ToggleSidebar),
    ("sessions", Action::Sessions),
    ("find", Action::Find),
    ("vi-mode", Action::ViMode),
    ("new-session", Action::NewSession),
    ("rename-session", Action::RenameSession),
    ("next-session", Action::NextSession),
    ("previous-session", Action::PrevSession),
    ("last-session", Action::LastSession),
    ("detach", Action::Detach),
    ("move-tab", Action::MoveTab),
    ("pane-window", Action::PaneWindow),
    ("machine-sessions", Action::Machine),
    ("rename-tab", Action::RenameTab),
    ("tab-list", Action::TabList),
    ("vertical-tabs", Action::VerticalTabs),
    ("scroll-bottom", Action::ScrollBottom),
    ("copy-directory", Action::CopyDirectory),
    ("focus-mode", Action::FocusMode),
];

/// Bindings in effect when the config file says nothing.
const DEFAULTS: &[(&str, &str)] = &[
    ("ctrl+shift+p", "command-palette"),
    ("ctrl+shift+t", "new-tab"),
    ("ctrl+tab", "next-tab"),
    ("ctrl+shift+tab", "previous-tab"),
    ("ctrl+shift+e", "split-right"),
    ("ctrl+shift+o", "split-down"),
    ("ctrl+shift+w", "close-pane"),
    ("ctrl+shift+z", "zoom-pane"),
    ("ctrl+equal", "increase-font-size"),
    ("ctrl+minus", "decrease-font-size"),
    ("ctrl+0", "reset-font-size"),
    ("alt+left", "focus-left"),
    ("alt+right", "focus-right"),
    ("alt+up", "focus-up"),
    ("alt+down", "focus-down"),
    // With nothing selected Ctrl+C is the shell's, to interrupt: see main.rs.
    ("ctrl+c", "copy"),
    ("ctrl+v", "paste"),
    ("ctrl+shift+c", "copy"),
    ("ctrl+shift+v", "paste"),
    ("shift+insert", "paste"),
    ("shift+pageup", "scroll-page-up"),
    ("shift+pagedown", "scroll-page-down"),
    ("ctrl+shift+pageup", "previous-prompt"),
    ("ctrl+shift+pagedown", "next-prompt"),
    ("f11", "focus-mode"),
    ("ctrl+f12", "toggle-shader"),
    ("ctrl+comma", "settings"),
    ("ctrl+shift+a", "new-agent"),
    ("ctrl+shift+r", "review-agents"),
    ("ctrl+shift+b", "toggle-sidebar"),
    ("ctrl+shift+s", "sessions"),
    ("ctrl+shift+f", "find"),
    ("ctrl+shift+space", "vi-mode"),
    ("ctrl+shift+bracketright", "next-session"),
    ("ctrl+shift+bracketleft", "previous-session"),
    ("ctrl+shift+l", "last-session"),
];

/// A shortcut in effect.
#[derive(Clone, Debug)]
pub struct Binding {
    /// The chord as the config file writes it.
    pub chord: String,
    /// The chord as shown to the user.
    pub label: String,
    pub action: Action,
}

/// Every action with its config name, in a fixed order.
pub fn actions() -> impl Iterator<Item = (&'static str, Action)> {
    ACTIONS.iter().copied()
}

/// The action a chord has when the config file says nothing about it.
pub fn default_action(chord: &str) -> Option<&'static str> {
    let chord = Chord::parse(chord)?;
    DEFAULTS.iter().find(|(text, _)| Chord::parse(text) == Some(chord)).map(|(_, name)| *name)
}

/// Whether a chord is one of the built-in shortcuts.
pub fn is_default(chord: &str) -> bool {
    default_action(chord).is_some()
}

impl Chord {
    pub fn new(key: KeyCode, mods: ModifiersState) -> Self {
        Chord { ctrl: mods.control_key(), shift: mods.shift_key(), alt: mods.alt_key(), sup: mods.super_key(), key }
    }

    /// The chord as the config file writes it, such as "ctrl+shift+t".
    /// None for keys that have no name there (a modifier on its own).
    pub fn config_text(&self) -> Option<String> {
        let key = KEYS.iter().find(|(_, k, _)| *k == self.key)?.0;
        let mut text = String::new();
        for (on, name) in [(self.ctrl, "ctrl+"), (self.alt, "alt+"), (self.shift, "shift+"), (self.sup, "super+")] {
            if on {
                text.push_str(name);
            }
        }
        Some(text + key)
    }

    /// Whether binding this chord leaves the keyboard usable for typing:
    /// it has Ctrl, Alt or Super, or is a function key, or Shift with a
    /// navigation key.
    pub fn bindable(&self) -> bool {
        use KeyCode::*;
        let function = matches!(self.key, F1 | F2 | F3 | F4 | F5 | F6 | F7 | F8 | F9 | F10 | F11 | F12);
        let navigation = matches!(self.key, Insert | Delete | Home | End | PageUp | PageDown | ArrowLeft | ArrowRight | ArrowUp | ArrowDown);
        self.ctrl || self.alt || self.sup || function || (self.shift && navigation)
    }

    /// Parse text such as "ctrl+shift+t" or "alt+left".
    pub fn parse(text: &str) -> Option<Self> {
        let mut chord = Chord { ctrl: false, shift: false, alt: false, sup: false, key: KeyCode::Fn };
        let mut key = None;
        for part in text.split('+').map(|p| p.trim().to_ascii_lowercase()) {
            match part.as_str() {
                "ctrl" | "control" => chord.ctrl = true,
                "shift" => chord.shift = true,
                "alt" | "option" => chord.alt = true,
                "super" | "win" | "cmd" => chord.sup = true,
                name => {
                    if key.is_some() {
                        return None; // two keys in one chord
                    }
                    key = Some(KEYS.iter().find(|(n, ..)| *n == name)?.1);
                }
            }
        }
        chord.key = key?;
        Some(chord)
    }
}

impl fmt::Display for Chord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (on, name) in [(self.ctrl, "Ctrl"), (self.alt, "Alt"), (self.shift, "Shift"), (self.sup, "Super")] {
            if on {
                write!(f, "{name}+")?;
            }
        }
        f.write_str(KEYS.iter().find(|(_, k, _)| *k == self.key).map_or("?", |(.., label)| label))
    }
}

pub struct Keymap {
    map: HashMap<Chord, Action>,
    /// How the config file spells the chords it binds.
    written: HashMap<Chord, String>,
}

impl Keymap {
    /// The default bindings with the user's `overrides` applied: a chord
    /// mapped to an action name binds it, and to "none" unbinds it.
    /// Entries that cannot be understood are returned as messages.
    pub fn new(overrides: &BTreeMap<String, String>) -> (Self, Vec<String>) {
        let action = |name: &str| ACTIONS.iter().find(|(n, _)| *n == name).map(|(_, a)| *a);
        let mut map = HashMap::new();
        for (chord, name) in DEFAULTS {
            map.insert(Chord::parse(chord).expect("default chord"), action(name).expect("default action"));
        }
        let mut problems = Vec::new();
        let mut written = HashMap::new();
        for (chord_text, name) in overrides {
            let Some(chord) = Chord::parse(chord_text) else {
                problems.push(format!("[keys] \"{chord_text}\" is not a key combination (example: \"ctrl+shift+t\")"));
                continue;
            };
            let name = name.trim().to_ascii_lowercase();
            if name == "none" {
                map.remove(&chord);
            } else if let Some(a) = action(&name) {
                map.insert(chord, a);
                written.insert(chord, chord_text.clone());
            } else {
                let known: Vec<&str> = ACTIONS.iter().map(|(n, _)| *n).collect();
                problems.push(format!("[keys] \"{name}\" is not an action; use \"none\" or one of: {}", known.join(", ")));
            }
        }
        (Keymap { map, written }, problems)
    }

    pub fn get(&self, key: KeyCode, mods: ModifiersState) -> Option<Action> {
        self.map.get(&Chord::new(key, mods)).copied()
    }

    /// Every shortcut in effect, in a stable order.
    pub fn bindings(&self) -> Vec<Binding> {
        let mut all: Vec<Binding> = self.map.iter().filter_map(|(c, a)| Some(Binding { chord: self.written.get(c).cloned().or_else(|| c.config_text())?, label: c.to_string(), action: *a })).collect();
        all.sort_by(|a, b| (a.label.len(), &a.label).cmp(&(b.label.len(), &b.label)));
        all
    }

    /// One shortcut to show beside each bound action.
    pub fn hints(&self) -> HashMap<Action, String> {
        let mut all: Vec<(String, Action)> = self.map.iter().map(|(c, a)| (c.to_string(), *a)).collect();
        all.sort_by(|a, b| (a.0.len(), &a.0).cmp(&(b.0.len(), &b.0))); // the shortest, when an action has several shortcuts
        let mut hints = HashMap::new();
        for (text, action) in all {
            hints.entry(action).or_insert(text);
        }
        hints
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mods(ctrl: bool, shift: bool, alt: bool) -> ModifiersState {
        let mut m = ModifiersState::empty();
        m.set(ModifiersState::CONTROL, ctrl);
        m.set(ModifiersState::SHIFT, shift);
        m.set(ModifiersState::ALT, alt);
        m
    }

    #[test]
    fn chords_parse_and_display() {
        let c = Chord::parse("Shift + ctrl+T").unwrap();
        assert_eq!(c, Chord::new(KeyCode::KeyT, mods(true, true, false)));
        assert_eq!(c.to_string(), "Ctrl+Shift+T");
        assert_eq!(Chord::parse("alt+left").unwrap().to_string(), "Alt+Left");
        assert_eq!(Chord::parse("f12").unwrap().to_string(), "F12");
        assert!(Chord::parse("ctrl+shift").is_none(), "no key");
        assert!(Chord::parse("ctrl+a+b").is_none(), "two keys");
        assert!(Chord::parse("ctrl+banana").is_none());
    }

    #[test]
    fn chords_write_themselves_as_the_config_reads_them() {
        for (text, _) in DEFAULTS {
            let chord = Chord::parse(text).unwrap();
            assert_eq!(chord.config_text().as_deref(), Some(*text));
            assert!(chord.bindable(), "{text}");
        }
        assert_eq!(Chord::new(KeyCode::ControlLeft, mods(true, false, false)).config_text(), None, "a modifier alone");
        assert!(!Chord::parse("a").unwrap().bindable(), "would take a letter away from typing");
        assert!(!Chord::parse("shift+a").unwrap().bindable());
        assert!(Chord::parse("f5").unwrap().bindable());
        assert_eq!(default_action("Shift + CTRL + t"), Some("new-tab"));
        assert!(!is_default("ctrl+alt+t"));
    }

    #[test]
    fn bindings_list_what_is_in_effect() {
        let overrides: BTreeMap<String, String> = [("alt+left", "none"), ("Ctrl + Alt+T", "new-tab")].into_iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        let all = Keymap::new(&overrides).0.bindings();
        assert_eq!(all.len(), DEFAULTS.len());
        assert!(!all.iter().any(|b| b.label == "Alt+Left"));
        let added = all.iter().find(|b| b.label == "Ctrl+Alt+T").unwrap();
        assert_eq!((added.chord.as_str(), added.action), ("Ctrl + Alt+T", Action::NewTab), "spelled as the file spells it");
        assert_eq!(all.iter().find(|b| b.label == "Ctrl+F12").unwrap().chord, "ctrl+f12");
    }

    #[test]
    fn defaults_are_all_valid_and_resolve() {
        let (keys, problems) = Keymap::new(&BTreeMap::new());
        assert!(problems.is_empty());
        assert_eq!(keys.map.len(), DEFAULTS.len());
        assert_eq!(keys.get(KeyCode::KeyT, mods(true, true, false)), Some(Action::NewTab));
        assert_eq!(keys.get(KeyCode::F11, ModifiersState::empty()), Some(Action::FocusMode));
        assert_eq!(keys.get(KeyCode::ArrowLeft, mods(false, false, true)), Some(Action::FocusPane(Move::Left)));
        assert_eq!(keys.get(KeyCode::KeyT, mods(true, false, false)), None);
        assert_eq!(keys.hints()[&Action::Paste], "Ctrl+V");
        assert_eq!(keys.hints()[&Action::Copy], "Ctrl+C");
        assert_eq!(keys.get(KeyCode::KeyC, mods(true, false, false)), Some(Action::Copy));
        assert_eq!(keys.get(KeyCode::KeyV, mods(true, false, false)), Some(Action::Paste));
    }

    #[test]
    fn overrides_rebind_unbind_and_report_mistakes() {
        let overrides: BTreeMap<String, String> = [("alt+left", "none"), ("ctrl+alt+left", "focus-left"), ("ctrl+shift+t", "split-right"), ("ctrl+oops", "new-tab"), ("f5", "fly")].into_iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        let (keys, problems) = Keymap::new(&overrides);
        assert_eq!(keys.get(KeyCode::ArrowLeft, mods(false, false, true)), None, "unbound, so the shell receives it");
        assert_eq!(keys.get(KeyCode::ArrowLeft, mods(true, false, true)), Some(Action::FocusPane(Move::Left)));
        assert_eq!(keys.get(KeyCode::KeyT, mods(true, true, false)), Some(Action::SplitRight));
        assert_eq!(problems.len(), 2, "{problems:?}");
        assert_eq!(keys.hints()[&Action::FocusPane(Move::Left)], "Ctrl+Alt+Left");
        assert!(!keys.hints().contains_key(&Action::NewTab));
    }
}
