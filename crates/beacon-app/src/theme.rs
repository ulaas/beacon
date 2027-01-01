//! Colours of the window chrome and the terminal defaults.

use beacon_ui::{Color, rgb, rgba};

/// What the operating system draws behind a translucent window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Backdrop {
    /// The desktop and other windows, unblurred.
    #[default]
    None,
    /// Windows 11 Mica: tinted, heavily blurred wallpaper.
    Mica,
    /// Windows 11 Acrylic: blurred view of what is behind the window.
    Acrylic,
    /// Windows 11 tabbed Mica variant.
    Tabbed,
}

impl Backdrop {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s.to_ascii_lowercase().as_str() {
            "none" => Backdrop::None,
            "mica" => Backdrop::Mica,
            "acrylic" | "blur" => Backdrop::Acrylic,
            "tabbed" => Backdrop::Tabbed,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug)]
pub struct Theme {
    /// Title bar and window background.
    pub chrome: Color,
    pub tab_active: Color,
    pub hover: Color,
    pub hover_strong: Color,
    pub text: Color,
    pub text_dim: Color,
    pub accent: Color,
    pub danger: Color,
    /// Marks a tab whose program waits for the user.
    pub waiting: Color,
    /// Floating panels such as the command palette.
    pub panel: Color,
    pub panel_border: Color,
    pub selected: Color,
    /// Dims the window behind a modal panel.
    pub scrim: Color,
    /// Background of text fields and other parts set into a panel.
    pub sunken: Color,
    /// Background of a raised row on a panel.
    pub raised: Color,
    /// Terminal default colours, 0xRRGGBB.
    pub term_bg: u32,
    pub term_fg: u32,
    /// The terminal's cursor.
    pub cursor: u32,
    /// Background of selected terminal text, 0xRRGGBB.
    pub selection: u32,
    /// The sixteen colours programs name: black, red, green, yellow,
    /// blue, magenta, cyan, white, then their bright forms.
    pub palette: [u32; 16],
    /// Dark text on a light background.
    pub light: bool,
}

/// The colours a built-in theme is made from; the rest are derived.
/// The sixteen colours terminal programs ask for by number, as the
/// config file names them.
pub const PALETTE_NAMES: [&str; 16] = ["black", "red", "green", "yellow", "blue", "magenta", "cyan", "white", "bright-black", "bright-red", "bright-green", "bright-yellow", "bright-blue", "bright-magenta", "bright-cyan", "bright-white"];

pub struct Preset {
    /// The name in the config file.
    pub id: &'static str,
    /// The name shown to the user.
    pub name: &'static str,
    light: bool,
    chrome: u32,
    tab: u32,
    panel: u32,
    text: u32,
    text_dim: u32,
    accent: u32,
    danger: u32,
    waiting: u32,
    term_bg: u32,
    term_fg: u32,
    selection: u32,
    palette: [u32; 16],
}

/// The built-in themes; the first is the default.
pub const PRESETS: [Preset; 8] = [
    Preset {
        id: "midnight",
        name: "Midnight",
        light: false,
        chrome: 0x070b17,
        tab: 0x1a2238,
        panel: 0x111829,
        text: 0xd6deeb,
        text_dim: 0x7a86a8,
        accent: 0x82aaff,
        danger: 0xe5484d,
        waiting: 0xf5b942,
        term_bg: 0x0b1020,
        term_fg: 0xd6deeb,
        selection: 0x2c447a,
        palette: [0x1b2233, 0xef6b73, 0x8fd694, 0xf2cc7a, 0x82aaff, 0xc792ea, 0x7fdbca, 0xc5cee0, 0x4a5578, 0xff8b92, 0xa9e5ad, 0xffdf9e, 0xa6c4ff, 0xdcb4f5, 0xa3ebde, 0xf2f5fb],
    },
    Preset {
        id: "graphite",
        name: "Graphite",
        light: false,
        chrome: 0x16171a,
        tab: 0x2a2c31,
        panel: 0x1e2024,
        text: 0xdddee2,
        text_dim: 0x8b8e97,
        accent: 0x9db4d6,
        danger: 0xe5484d,
        waiting: 0xe8b64c,
        term_bg: 0x1b1c1f,
        term_fg: 0xd8d9dd,
        selection: 0x3a4350,
        palette: [0x2a2c31, 0xe0787b, 0x9ccf8a, 0xe3c378, 0x8fb0de, 0xc39ad6, 0x7cc7c4, 0xc9cbd1, 0x5b5e67, 0xf0989a, 0xb5e0a5, 0xf0d595, 0xadc7ee, 0xd6b5e5, 0x9ddbd8, 0xf1f2f4],
    },
    Preset {
        id: "ember",
        name: "Ember",
        light: false,
        chrome: 0x1a1210,
        tab: 0x33231d,
        panel: 0x241915,
        text: 0xefe2d6,
        text_dim: 0xa08b7c,
        accent: 0xff9d5c,
        danger: 0xf0564a,
        waiting: 0xf5c264,
        term_bg: 0x1f1512,
        term_fg: 0xecdccd,
        selection: 0x5a3524,
        palette: [0x33231d, 0xf0705f, 0xb5c46a, 0xf5c264, 0x7aa6c9, 0xd98fb0, 0x8cc5a8, 0xdccbbb, 0x6b5347, 0xff9485, 0xcddb8b, 0xffd88a, 0x9dc3e3, 0xedb0cb, 0xaedcc3, 0xfbf1e7],
    },
    Preset {
        id: "forest",
        name: "Forest",
        light: false,
        chrome: 0x0d1512,
        tab: 0x1d2e27,
        panel: 0x14201b,
        text: 0xd7e6dc,
        text_dim: 0x7f9a8b,
        accent: 0x6fd3a0,
        danger: 0xe8585f,
        waiting: 0xe6cf7a,
        term_bg: 0x101a16,
        term_fg: 0xd3e3d8,
        selection: 0x24503e,
        palette: [0x1d2e27, 0xe8747c, 0x7ed692, 0xe6cf7a, 0x6fb3d9, 0xc49bd8, 0x64d4c4, 0xc3d4c9, 0x4b6457, 0xf59aa0, 0xa2e6b1, 0xf2df9c, 0x95cbe8, 0xd9b8e8, 0x90e5d9, 0xeef6f1],
    },
    Preset {
        id: "aurora",
        name: "Aurora",
        light: false,
        chrome: 0x120e1c,
        tab: 0x2a2142,
        panel: 0x1b1530,
        text: 0xe3dcf2,
        text_dim: 0x8f86ab,
        accent: 0xb79cff,
        danger: 0xf0567c,
        waiting: 0xf1cf85,
        term_bg: 0x161126,
        term_fg: 0xe0d8f0,
        selection: 0x43347a,
        palette: [0x2a2142, 0xf47a9a, 0x86dba8, 0xf1cf85, 0x8aa8ff, 0xc79bff, 0x7fd6e8, 0xcfc6e3, 0x5a4e7d, 0xff9db5, 0xa8ebc2, 0xfbe0a6, 0xadc2ff, 0xdbbcff, 0xa4e5f2, 0xf5f1fc],
    },
    Preset {
        id: "ocean",
        name: "Ocean",
        light: false,
        chrome: 0x08161b,
        tab: 0x153038,
        panel: 0x0e2027,
        text: 0xd3e8ec,
        text_dim: 0x7697a0,
        accent: 0x4fc8d8,
        danger: 0xef5f5f,
        waiting: 0xecd07c,
        term_bg: 0x0a1b21,
        term_fg: 0xd0e6ea,
        selection: 0x1d5560,
        palette: [0x153038, 0xef7a7a, 0x7fd4a0, 0xecd07c, 0x5fb0e8, 0xb89be0, 0x4fc8d8, 0xc0d6da, 0x46666f, 0xfb9c9c, 0xa3e5bb, 0xf6e09f, 0x8cc9f2, 0xd0b8ee, 0x82dde9, 0xedf7f8],
    },
    Preset {
        id: "paper",
        name: "Paper",
        light: true,
        chrome: 0xe9e7e2,
        tab: 0xfbfaf7,
        panel: 0xf6f4ef,
        text: 0x2b2d33,
        text_dim: 0x74777f,
        accent: 0x2f6fde,
        danger: 0xd83b3b,
        waiting: 0xb97600,
        term_bg: 0xfbfaf7,
        term_fg: 0x2b2d33,
        selection: 0xc5d7f7,
        palette: [0x2b2d33, 0xc63d46, 0x2f8a4c, 0xa87410, 0x2f6fde, 0x9446b8, 0x1b8a94, 0xd5d3cd, 0x6c6f78, 0xd94a55, 0x2e9455, 0xb07a10, 0x4680ea, 0xa558cb, 0x1c949e, 0xfbfaf7],
    },
    Preset {
        id: "sand",
        name: "Sand",
        light: true,
        chrome: 0xe8dfcf,
        tab: 0xf7f0e3,
        panel: 0xf1e8d8,
        text: 0x3a3128,
        text_dim: 0x857868,
        accent: 0xb5541f,
        danger: 0xc8372b,
        waiting: 0xa8700f,
        term_bg: 0xf7f0e3,
        term_fg: 0x3a3128,
        selection: 0xe6cfa8,
        palette: [0x3a3128, 0xbf3f2f, 0x5f7f1f, 0xa8700f, 0x2f6f9f, 0x9a4a86, 0x2f8574, 0xd8cdb9, 0x7a6c5c, 0xcf4f3d, 0x678a22, 0xb07814, 0x3f80b0, 0xab5c98, 0x35907e, 0xf7f0e3],
    },
];

impl Preset {
    /// The preset with this config name, in any letter case.
    pub fn find(id: &str) -> Option<&'static Preset> {
        PRESETS.iter().find(|p| p.id.eq_ignore_ascii_case(id.trim()))
    }

    /// The one that colours given from elsewhere are put over.
    pub fn plain(light: bool) -> &'static Preset {
        PRESETS.iter().find(|p| p.light == light).unwrap_or(&PRESETS[0])
    }

    pub fn theme(&self) -> Theme {
        // Hover and borders are a wash of the colour that contrasts with
        // the background: white on dark themes, black on light ones.
        let ink = if self.light { 0x000000 } else { 0xffffff };
        Theme {
            chrome: rgb(self.chrome),
            tab_active: rgb(self.tab),
            hover: rgba(ink, 0.07),
            hover_strong: rgba(ink, 0.12),
            text: rgb(self.text),
            text_dim: rgb(self.text_dim),
            accent: rgb(self.accent),
            danger: rgb(self.danger),
            waiting: rgb(self.waiting),
            panel: rgb(self.panel),
            panel_border: rgba(ink, if self.light { 0.14 } else { 0.10 }),
            selected: rgba(self.accent, if self.light { 0.20 } else { 0.16 }),
            scrim: rgba(0x000000, if self.light { 0.30 } else { 0.45 }),
            sunken: rgba(0x000000, if self.light { 0.06 } else { 0.28 }),
            raised: rgba(ink, 0.035),
            cursor: self.term_fg,
            term_bg: self.term_bg,
            term_fg: self.term_fg,
            selection: self.selection,
            palette: self.palette,
            light: self.light,
        }
    }
}

/// Whether text on this colour, 0xRRGGBB, is to be dark.
pub fn is_light(rgb: u32) -> bool {
    let (r, g, b) = (rgb >> 16 & 255, rgb >> 8 & 255, rgb & 255);
    r * 299 + g * 587 + b * 114 > 140_000
}

impl Theme {
    pub fn midnight() -> Self {
        PRESETS[0].theme()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Relative luminance of 0xRRGGBB, 0 to 1.
    fn luminance(rgb: u32) -> f32 {
        let channel = |v: u32| {
            let c = (v & 255) as f32 / 255.0;
            if c <= 0.03928 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * channel(rgb >> 16) + 0.7152 * channel(rgb >> 8) + 0.0722 * channel(rgb)
    }

    fn contrast(a: u32, b: u32) -> f32 {
        let (hi, lo) = (luminance(a).max(luminance(b)), luminance(a).min(luminance(b)));
        (hi + 0.05) / (lo + 0.05)
    }

    #[test]
    fn presets_have_unique_names_and_are_found_by_them() {
        for (i, p) in PRESETS.iter().enumerate() {
            assert!(PRESETS.iter().skip(i + 1).all(|q| q.id != p.id && q.name != p.name), "{}", p.id);
            assert_eq!(Preset::find(&p.id.to_uppercase()).map(|f| f.id), Some(p.id));
            assert_eq!(is_light(p.term_bg), p.light, "{}", p.id);
            assert_eq!(p.theme().light, luminance(p.term_bg) > 0.5, "{} is marked light or dark wrongly", p.id);
        }
        assert!(Preset::find("no-such-theme").is_none());
        assert_eq!(Theme::midnight().term_bg, 0x0b1020);
    }

    #[test]
    fn every_preset_is_readable() {
        for p in &PRESETS {
            assert!(contrast(p.term_fg, p.term_bg) >= 7.0, "{}: terminal text", p.id);
            assert!(contrast(p.text, p.panel) >= 7.0 && contrast(p.text, p.chrome) >= 7.0, "{}: interface text", p.id);
            assert!(contrast(p.text_dim, p.panel) >= 3.0, "{}: secondary text on panels is {}", p.id, contrast(p.text_dim, p.panel));
            assert!(contrast(p.accent, p.panel) >= 3.0, "{}: accent", p.id);
            assert!(contrast(p.term_fg, p.selection) >= 4.5, "{}: selected text is {}", p.id, contrast(p.term_fg, p.selection));
            // The named colours, other than the two that match the background's end.
            for (n, colour) in p.palette.iter().enumerate() {
                let blends_in = if p.light { n == 7 || n == 15 } else { n == 0 };
                if !blends_in {
                    assert!(contrast(*colour, p.term_bg) >= if n == 8 { 2.0 } else { 3.0 }, "{}: colour {n} is {}", p.id, contrast(*colour, p.term_bg));
                }
            }
        }
    }
}
