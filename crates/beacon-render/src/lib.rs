//! Terminal renderer.
//!
//! [`Painter`] turns a libghostty render state into draw instances;
//! [`Renderer`] draws them into an offscreen frame and runs the
//! post-process shader into the final target.

#[cfg(windows)]
mod dwrite;
mod glyphs;
mod gpu;
mod sprites;

pub use glyphs::{CellMetrics, Font, Fonts, Glyphs};
pub use gpu::{CursorInputs, CustomShader, Motion, PaneDraw, PaneSurface, Renderer, check_custom_shader};

use beacon_vt::{CellStyle, RenderState, Rgb, Underline};
use bytemuck::{Pod, Zeroable};

/// One instanced quad.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct Instance {
    pub pos: [f32; 2],
    pub size: [f32; 2],
    pub uv_pos: [f32; 2],
    pub uv_size: [f32; 2],
    pub color: [f32; 4],
    pub kind: u32,
    /// Pixels outside this rectangle (left, top, right, bottom) are not drawn.
    pub clip: [f32; 4],
}

/// The [`Instance::clip`] of a quad that is drawn whole.
pub const NO_CLIP: [f32; 4] = [-1e9, -1e9, 1e9, 1e9];

pub const KIND_SOLID: u32 = 0;
pub(crate) const KIND_MASK: u32 = 1;
pub(crate) const KIND_COLOR: u32 = 2;
/// A glyph with separate coverage for the red, green and blue sub-pixels.
/// Only the Windows rasteriser makes them so far.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const KIND_LCD: u32 = 5;
/// Filled rounded rectangle; `uv_pos` = (corner radius, unused).
pub const KIND_ROUNDED: u32 = 3;
/// Stroked rounded rectangle; `uv_pos` = (corner radius, stroke width).
pub const KIND_ROUNDED_STROKE: u32 = 4;

fn rgba(c: Rgb) -> [f32; 4] {
    [c.r as f32 / 255.0, c.g as f32 / 255.0, c.b as f32 / 255.0, 1.0]
}

fn solid(x: f32, y: f32, w: f32, h: f32, color: [f32; 4]) -> Instance {
    Instance { pos: [x, y], size: [w, h], uv_pos: [0.0; 2], uv_size: [0.0; 2], color, kind: KIND_SOLID, clip: NO_CLIP }
}

/// How bright a colour is to the eye, from 0 to 1 (WCAG relative luminance).
fn luminance(c: Rgb) -> f32 {
    let channel = |v: u8| {
        let v = v as f32 / 255.0;
        if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * channel(c.r) + 0.7152 * channel(c.g) + 0.0722 * channel(c.b)
}

/// How far apart two colours are to the eye, from 1 (the same) to 21
/// (black on white).
pub fn contrast(a: Rgb, b: Rgb) -> f32 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// The text colour `fg` as it can be read on `bg`: itself when the two
/// are at least `min` apart, and otherwise moved towards black or white,
/// whichever stands out more there, only as far as it takes.
pub fn readable(fg: Rgb, bg: Rgb, min: f32) -> Rgb {
    if min <= 1.0 || contrast(fg, bg) >= min {
        return fg;
    }
    let (black, white) = (Rgb { r: 0, g: 0, b: 0 }, Rgb { r: 255, g: 255, b: 255 });
    let end = if contrast(white, bg) >= contrast(black, bg) { white } else { black };
    let mix = |t: f32| {
        let part = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * t).round() as u8;
        Rgb { r: part(fg.r, end.r), g: part(fg.g, end.g), b: part(fg.b, end.b) }
    };
    // Black or white itself may not reach it; nothing does better.
    if contrast(end, bg) < min {
        return end;
    }
    let (mut low, mut high) = (0.0f32, 1.0f32);
    for _ in 0..8 {
        let middle = (low + high) / 2.0;
        if contrast(mix(middle), bg) >= min { high = middle } else { low = middle }
    }
    mix(high)
}

/// Whether `text` is drawn to join its neighbours or fill its cell, as
/// lines, blocks and the arrows of a prompt are: such a thing is a
/// shape in its colour, not text to read, and keeps the colour it has.
fn is_shape(text: &str) -> bool {
    text.chars().next().is_some_and(|c| matches!(c as u32, 0x2500..=0x259F | 0xE0A0..=0xE0D7 | 0x1FB00..=0x1FBFF))
}

struct PaintCell {
    x: u16,
    y: u16,
    style: CellStyle,
    fg: Option<Rgb>,
    bg: Option<Rgb>,
    text: std::ops::Range<usize>,
}

/// Builds the instance list for one terminal frame.
pub struct Painter {
    pub glyphs: Glyphs,
    /// Background colour of selected cells.
    pub selection: beacon_vt::Rgb,
    pub instances: Vec<Instance>,
    /// Whether the pane being painted has the keyboard: without it the
    /// cursor is an outline and does not blink.
    pub focused: bool,
    /// The half of the blink a blinking cursor is in.
    pub cursor_on: bool,
    /// Whether the program's cursor is drawn at all: not where another
    /// one takes its place.
    pub show_cursor: bool,
    /// The cursor's colour; the text colour when not set.
    pub cursor: Option<beacon_vt::Rgb>,
    /// How far text is kept from its background, see [`readable`]; 1 leaves
    /// every colour as the program chose it.
    pub min_contrast: f32,
    cells: Vec<PaintCell>,
    text: String,
}

impl Painter {
    /// `selection` is the background of selected cells; set it from the theme.
    pub fn new(font_px: f32, fonts: Fonts) -> Self {
        Painter { glyphs: Glyphs::new(font_px, fonts), selection: beacon_vt::Rgb { r: 0x2c, g: 0x44, b: 0x7a }, instances: Vec::new(), focused: true, cursor_on: true, show_cursor: true, cursor: None, min_contrast: 1.0, cells: Vec::new(), text: String::new() }
    }

    /// Change the terminal font's size in physical pixels, for zooming
    /// and a change of scale: see [`Glyphs::set_font_px`]. Everything
    /// else stays as it is set.
    pub fn set_font_px(&mut self, font_px: f32) {
        self.glyphs.set_font_px(font_px);
    }

    /// Change the size and the font families: see [`Glyphs::set_fonts`].
    pub fn set_fonts(&mut self, font_px: f32, fonts: Fonts) {
        self.glyphs.set_fonts(font_px, fonts);
    }

    /// Rebuild `instances` from `frame`, with the grid's top-left at
    /// `origin`. Returns the background colour to clear with.
    pub fn paint(&mut self, frame: &mut RenderState, origin: [f32; 2]) -> beacon_vt::Result<[f32; 3]> {
        self.instances.clear();
        self.cells.clear();
        self.text.clear();
        let (default_bg, default_fg) = frame.default_colors()?;
        let m = self.glyphs.metrics;

        let (cells, text, selection) = (&mut self.cells, &mut self.text, self.selection);
        frame.for_each_cell(|c| {
            if (c.text.is_empty() || c.text == " ") && c.bg.is_none() && c.style == CellStyle::default() && !c.selected {
                return;
            }
            // Selected cells get the selection colour behind their own text colour.
            let (style, bg) = if c.selected { (CellStyle { inverse: false, ..c.style }, Some(selection)) } else { (c.style, c.bg) };
            let start = text.len();
            text.push_str(c.text);
            cells.push(PaintCell { x: c.x, y: c.y, style, fg: c.fg, bg, text: start..text.len() });
        })?;

        let pos = |c: &PaintCell| (origin[0] + c.x as f32 * m.w, origin[1] + c.y as f32 * m.h);

        // Pass 1: backgrounds, so glyphs that overhang a cell are not clipped.
        for c in &self.cells {
            let bg = if c.style.inverse { Some(c.fg.unwrap_or(default_fg)) } else { c.bg };
            if let Some(bg) = bg {
                let (x, y) = pos(c);
                // A selection or a solid terminal row needs one rectangle per
                // contiguous colour run. Gaps and row boundaries end the run.
                let color = rgba(bg);
                if let Some(last) = self.instances.last_mut()
                    && last.pos[1] == y && last.pos[0] + last.size[0] == x && last.color == color
                {
                    last.size[0] += m.w;
                } else {
                    self.instances.push(solid(x, y, m.w, m.h, color));
                }
            }
        }

        // Most neighbouring characters share their colours. Contrast
        // correction involves several power functions and a binary search.
        let mut previous = None;
        // Pass 2: text and decorations.
        for c in &self.cells {
            let (x, y) = pos(c);
            let s = c.style;
            let text = &self.text[c.text.clone()];
            let (ink, behind) = if s.inverse { (c.bg.unwrap_or(default_bg), c.fg.unwrap_or(default_fg)) } else { (c.fg.unwrap_or(default_fg), c.bg.unwrap_or(default_bg)) };
            if (s.invisible || text.is_empty() || text == " ") && s.underline == Underline::None && !s.strikethrough && !s.overline {
                continue;
            }
            let mut fg = if self.min_contrast <= 1.0 || is_shape(text) {
                rgba(ink)
            } else if let Some((a, b, fg)) = previous && (a, b) == (ink, behind) {
                fg
            } else {
                let fg = rgba(readable(ink, behind, self.min_contrast));
                previous = Some((ink, behind, fg));
                fg
            };
            if s.faint {
                fg[3] = 0.5;
            }
            if !s.invisible && !text.is_empty() && text != " " {
                self.glyphs.push(text, s.bold, s.italic, x, y, fg, &mut self.instances);
            }

            let t = m.line;
            let line_color = s.underline_color.map(rgba).unwrap_or(fg);
            let under_y = (m.baseline + t + 1.0).min(m.h - t);
            match s.underline {
                Underline::None => {}
                Underline::Single => self.instances.push(solid(x, y + under_y, m.w, t, line_color)),
                Underline::Double => {
                    let top = (under_y - t).min(m.h - 3.0 * t);
                    self.instances.push(solid(x, y + top, m.w, t, line_color));
                    self.instances.push(solid(x, y + top + 2.0 * t, m.w, t, line_color));
                }
                Underline::Curly => self.glyphs.push_curly(x, y + under_y + t, line_color, &mut self.instances),
                Underline::Dotted => {
                    let mut dx = 0.0;
                    while dx < m.w {
                        self.instances.push(solid(x + dx, y + under_y, t, t, line_color));
                        dx += 2.0 * t;
                    }
                }
                Underline::Dashed => {
                    let dash = (m.w * 0.6).round();
                    self.instances.push(solid(x, y + under_y, dash, t, line_color));
                }
            }
            if s.strikethrough {
                self.instances.push(solid(x, y + (m.baseline * 0.68).round(), m.w, t, fg));
            }
            if s.overline {
                self.instances.push(solid(x, y, m.w, t, fg));
            }
        }

        if self.show_cursor && let Some((cx, cy)) = frame.cursor()? {
            let (shape, blinking) = frame.cursor_look()?;
            let shape = if self.focused { shape } else { beacon_vt::CursorShape::Hollow };
            let (x, y) = (origin[0] + cx as f32 * m.w, origin[1] + cy as f32 * m.h);
            let color = |alpha: f32| {
                let c = rgba(self.cursor.unwrap_or(default_fg));
                [c[0], c[1], c[2], alpha]
            };
            // Thin shapes are a sixth of a cell wide, and never under 2 pixels.
            let thin = (m.w / 6.0).round().max(2.0);
            if !blinking || !self.focused || self.cursor_on {
                match shape {
                    beacon_vt::CursorShape::Block => self.instances.push(solid(x, y, m.w, m.h, color(0.6))),
                    beacon_vt::CursorShape::Bar => self.instances.push(solid(x, y, thin, m.h, color(0.9))),
                    beacon_vt::CursorShape::Underline => self.instances.push(solid(x, y + m.h - thin, m.w, thin, color(0.9))),
                    beacon_vt::CursorShape::Hollow => {
                        let t = m.line.max(1.0);
                        self.instances.extend([solid(x, y, m.w, t, color(0.7)), solid(x, y + m.h - t, m.w, t, color(0.7)), solid(x, y + t, t, m.h - 2.0 * t, color(0.7)), solid(x + m.w - t, y + t, t, m.h - 2.0 * t, color(0.7))]);
                    }
                }
            }
        }

        let c = rgba(default_bg);
        Ok([c[0], c[1], c[2]])
    }
}

#[cfg(test)]
mod contrast_tests {
    use super::*;

    fn rgb(v: u32) -> Rgb {
        Rgb { r: (v >> 16) as u8, g: (v >> 8) as u8, b: v as u8 }
    }

    #[test]
    fn solid_cells_batch_by_colour_and_row_without_covering_gaps() {
        let mut term = beacon_vt::Terminal::new(100, 4).unwrap();
        term.write(b"\x1b[?25l\x1b[41m");
        term.write(&[b' '; 80]);
        term.write(b"\x1b[0m \x1b[41m  \x1b[42m   \r\n   \x1b[0m");
        let mut frame = RenderState::new().unwrap();
        frame.update(&term).unwrap();
        let mut painter = Painter::new(14.0, Fonts::platform_default());
        painter.paint(&mut frame, [4.0, 6.0]).unwrap();
        let m = painter.glyphs.metrics;
        let rects = &painter.instances;
        assert_eq!(rects.len(), 4);
        assert_eq!(rects[0].size, [80.0 * m.w, m.h]);
        assert_eq!(rects[1].pos, [4.0 + 81.0 * m.w, 6.0]);
        assert_ne!(rects[1].color, rects[2].color);
        assert_eq!(rects[3].pos, [4.0, 6.0 + m.h]);
    }

    #[test]
    fn text_too_close_to_its_background_is_moved_until_it_reads() {
        let (white, black) = (rgb(0xffffff), rgb(0x000000));
        assert!((contrast(white, black) - 21.0).abs() < 0.01 && (contrast(white, white) - 1.0).abs() < 0.01);
        // Near-white text on a light blue, as PowerShell lists folders.
        let (text, blue) = (rgb(0xf2f5fb), rgb(0x82aaff));
        assert!(contrast(text, blue) < 3.0);
        // Off, and where it reads already, the colour is the program's.
        assert_eq!(readable(text, blue, 1.0), text);
        assert_eq!(readable(text, rgb(0x0b1020), 4.5), text);
        // Otherwise it goes the way that stands out, here to dark, and no further than asked.
        let moved = readable(text, blue, 4.5);
        assert!(contrast(moved, blue) >= 4.5 && contrast(moved, blue) < 5.0, "{moved:?} is {}", contrast(moved, blue));
        assert!(luminance(moved) < luminance(blue));
        // Dark on dark goes to light.
        let moved = readable(rgb(0x1b2233), rgb(0x0b1020), 3.0);
        assert!(contrast(moved, rgb(0x0b1020)) >= 3.0 && luminance(moved) > luminance(rgb(0x1b2233)));
        // On a middle grey not even black reaches 21: black it is.
        assert_eq!(readable(rgb(0x808080), rgb(0x808080), 21.0), black);
        // Lines, blocks and prompt arrows are shapes, not text.
        assert!(is_shape("\u{2588}") && is_shape("\u{2500}") && is_shape("\u{E0B0}") && !is_shape("a") && !is_shape(""));
    }
}
