//! Glyph atlas: shapes and rasterises text on demand, and holds the
//! procedural sprites, in one shelf-packed RGBA texture.
//!
//! Two kinds of text share the atlas: terminal cells (one grapheme, fixed
//! cell metrics) and UI text runs (a whole string in a proportional font).

#[cfg(windows)]
use crate::KIND_LCD;
use crate::{Instance, KIND_COLOR, KIND_MASK, sprites};
use cosmic_text::{Attrs, Buffer, CacheKey, Family, FontSystem, Metrics, Shaping, Style, SwashCache, SwashContent, Weight};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

pub const ATLAS_SIZE: u32 = 2048;

/// The most graphemes other than ASCII kept per style: a program can
/// print any number of different ones over time.
const CELL_GRAPHEMES_MAX: usize = 8192;

/// The least time between two atlases started over for being full, so
/// that one frame with more glyphs than fit does not draw without end.
const REFILL_EVERY: Duration = Duration::from_secs(1);

/// A number no atlas has had before, here or in another [`Glyphs`].
fn next_generation() -> u64 {
    static LAST: AtomicU64 = AtomicU64::new(0);
    LAST.fetch_add(1, Ordering::Relaxed) + 1
}

#[derive(Clone, Copy)]
struct GlyphQuad {
    dx: f32,
    dy: f32,
    w: f32,
    h: f32,
    uv: [f32; 4],
    kind: u32,
}

/// Cell size, baseline and line thickness, in physical pixels.
#[derive(Clone, Copy, Debug)]
pub struct CellMetrics {
    pub w: f32,
    pub h: f32,
    pub baseline: f32,
    /// Thickness of light box-drawing lines and underlines.
    pub line: f32,
}

/// Which font a UI text run uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum Font {
    /// Proportional interface font.
    #[default]
    Ui,
    /// The terminal's monospace font.
    Mono,
    /// Symbol font for window controls and icons.
    Icons,
}

/// Font family names. Defaults are per platform.
#[derive(Clone, Debug)]
pub struct Fonts {
    pub mono: String,
    pub ui: String,
    pub icons: String,
    /// Height of a terminal line, as a multiple of the font size.
    pub line_height: f32,
}

impl Fonts {
    pub fn platform_default() -> Self {
        if cfg!(windows) {
            Fonts { mono: "Cascadia Mono".into(), ui: "Segoe UI Variable".into(), icons: "Segoe Fluent Icons".into(), line_height: 1.3 }
        } else if cfg!(target_os = "macos") {
            // Apple Symbols has none of the icons at their code points.
            Fonts { mono: "Menlo".into(), ui: "Helvetica Neue".into(), icons: BUILT_IN_ICONS.into(), line_height: 1.3 }
        } else {
            Fonts { mono: "DejaVu Sans Mono".into(), ui: "DejaVu Sans".into(), icons: BUILT_IN_ICONS.into(), line_height: 1.3 }
        }
    }

    /// These families where they are installed. In place of one that is
    /// not: the system's own choice of its kind, or the first installed
    /// of the families commonly there; for icons, the font built in.
    fn installed(mut self, db: &cosmic_text::fontdb::Database) -> Self {
        let has = |name: &str| db.faces().any(|face| face.families.iter().any(|(family, _)| family.eq_ignore_ascii_case(name)));
        let pick = |wanted: &mut String, generic: Family, common: &[&str]| {
            if !has(wanted)
                && let Some(found) = std::iter::once(db.family_name(&generic)).chain(common.iter().copied()).find(|name| has(name))
            {
                *wanted = found.to_string();
            }
        };
        pick(&mut self.mono, Family::Monospace, &["Cascadia Mono", "Consolas", "Menlo", "Noto Sans Mono", "DejaVu Sans Mono", "Liberation Mono"]);
        pick(&mut self.ui, Family::SansSerif, &["Segoe UI", "Helvetica Neue", "Noto Sans", "Cantarell", "DejaVu Sans", "Liberation Sans"]);
        pick(&mut self.icons, Family::Name(BUILT_IN_ICONS), &[]);
        self
    }
}

/// The icons the program draws, for where the system has no font with
/// them: see `assets/icons`.
const BUILT_IN_ICONS: &str = "Beacon Icons";
const BUILT_IN_ICONS_FONT: &[u8] = include_bytes!("../../../assets/icons/beacon-icons.ttf");

/// The locale name the font fallback list understands for `locale`.
fn han_locale(locale: &str) -> String {
    let l = locale.to_ascii_lowercase().replace('_', "-");
    let lang = l.split('-').next().unwrap_or("");
    match lang {
        "ja" => "ja".into(),
        "ko" => "ko".into(),
        "zh" if l.contains("-hk") => "zh-HK".into(),
        "zh" if l.contains("-tw") || l.contains("-mo") || l.contains("hant") => "zh-TW".into(),
        "zh" => "zh-CN".into(),
        _ => locale.to_string(),
    }
}

// One cache per combination of bold and italic. ASCII cells are indexed
// directly. Other graphemes only need an owned string on a cache miss.
#[derive(Default)]
struct CellCache {
    ascii: Vec<Option<Vec<GlyphQuad>>>,
    other: HashMap<String, Vec<GlyphQuad>>,
}

#[derive(Hash, PartialEq, Eq)]
struct RunStyle {
    font: Font,
    px_bits: u32,
    bold: bool,
}

/// One rasterised glyph in the atlas, shared by every run that uses it.
#[derive(Clone, Copy)]
struct Raster {
    left: i32,
    top: i32,
    w: u32,
    h: u32,
    uv: [f32; 4],
    kind: u32,
}

#[derive(Default)]
struct Run {
    quads: Vec<GlyphQuad>,
    width: f32,
    height: f32,
}

pub struct Glyphs {
    fonts: FontSystem,
    swash: SwashCache,
    font_px: f32,
    families: Fonts,
    pub metrics: CellMetrics,
    cells: [CellCache; 4],
    runs: HashMap<RunStyle, HashMap<String, Run>>,
    /// How far down a run of each font, size and weight is moved to sit
    /// in the middle of its line: see `lift`.
    lifts: HashMap<(Font, u32, bool), f32>,
    rasters: HashMap<CacheKey, Option<Raster>>,
    /// Box-drawing and block sprites: one for every style of text.
    sprites: HashMap<char, GlyphQuad>,
    curly: Option<GlyphQuad>,
    /// A run made while the atlas was full, which is not kept.
    spill: Run,
    pixels: Vec<u8>,
    shelf_x: u32,
    shelf_y: u32,
    shelf_h: u32,
    /// The rows of the atlas written since the last upload: first, and one past the last.
    dirty: Option<(u32, u32)>,
    /// Something found no room in the atlas since the last frame ended.
    full: bool,
    refilled: Option<Instant>,
    generation: u64,
    /// The platform's own rasteriser, where there is one.
    #[cfg(windows)]
    native: Option<crate::dwrite::DWrite>,
    /// Whether glyphs are rasterised with sub-pixel (LCD) coverage.
    subpixel: bool,
}

impl Glyphs {
    /// `font_px` is the terminal font size in physical pixels.
    pub fn new(font_px: f32, families: Fonts) -> Self {
        let mut fonts = FontSystem::new();
        // Chinese, Japanese and Korean share code points but not glyph
        // shapes; the fallback list picks by exact locale name, so reduce
        // the system's locale to the names it knows.
        let wanted = han_locale(fonts.locale());
        if wanted != fonts.locale() {
            let (_, db) = fonts.into_locale_and_db();
            fonts = FontSystem::new_with_locale_and_db(wanted, db);
        }
        fonts.db_mut().load_font_data(BUILT_IN_ICONS_FONT.to_vec());
        let families = families.installed(fonts.db());
        let metrics = Self::cell_metrics(&mut fonts, font_px, &families);
        Glyphs {
            fonts,
            swash: SwashCache::new(),
            font_px,
            families,
            metrics,
            cells: Default::default(),
            runs: HashMap::new(),
            lifts: HashMap::new(),
            rasters: HashMap::new(),
            sprites: HashMap::new(),
            curly: None,
            spill: Run::default(),
            pixels: vec![0; (ATLAS_SIZE * ATLAS_SIZE * 4) as usize],
            shelf_x: 1,
            shelf_y: 1,
            shelf_h: 0,
            dirty: Some((0, ATLAS_SIZE)),
            full: false,
            refilled: None,
            generation: next_generation(),
            #[cfg(windows)]
            native: crate::dwrite::DWrite::new(),
            subpixel: false,
        }
    }

    /// The cell of the monospace font at this size.
    fn cell_metrics(fonts: &mut FontSystem, font_px: f32, families: &Fonts) -> CellMetrics {
        let cell_h = (font_px * families.line_height.clamp(1.0, 2.0)).round();
        let mut buf = Buffer::new(fonts, Metrics::new(font_px, cell_h));
        buf.set_text("M", &Attrs::new().family(Family::Name(&families.mono)), Shaping::Advanced, None);
        buf.shape_until_scroll(fonts, false);
        let (mut w, mut baseline) = (font_px * 0.6, font_px);
        if let Some(run) = buf.layout_runs().next() {
            baseline = run.line_y;
            if let Some(g) = run.glyphs.first() {
                w = g.w;
            }
        }
        CellMetrics { w: w.round(), h: cell_h, baseline: baseline.round(), line: (font_px / 14.0).round().max(1.0) }
    }

    /// Change the terminal font's size, in physical pixels, as zooming
    /// and a change of the display's scale do. Everything read from the
    /// system stays: this costs a fraction of making it all anew.
    pub fn set_font_px(&mut self, font_px: f32) {
        if font_px != self.font_px {
            self.font_px = font_px;
            self.resize();
        }
    }

    /// Change the size and the families (and with them the line height)
    /// together, for when the settings change. A family that is not
    /// installed is replaced as in [`Glyphs::new`]. Fonts installed
    /// since this was made are not seen: that takes a new one.
    pub fn set_fonts(&mut self, font_px: f32, families: Fonts) {
        self.families = families.installed(self.fonts.db());
        self.font_px = font_px;
        self.resize();
    }

    fn resize(&mut self) {
        self.metrics = Self::cell_metrics(&mut self.fonts, self.font_px, &self.families);
        // Its images are of glyphs at sizes that may never be asked for again.
        self.swash = SwashCache::new();
        self.reset();
    }

    /// Forget every glyph drawn and start the atlas over.
    fn reset(&mut self) {
        self.cells = Default::default();
        self.runs.clear();
        self.lifts.clear();
        self.rasters.clear();
        self.sprites.clear();
        self.curly = None;
        self.pixels.fill(0);
        (self.shelf_x, self.shelf_y, self.shelf_h) = (1, 1, 0);
        // All of it: what the old glyphs left must not show beside the new.
        self.dirty = Some((0, ATLAS_SIZE));
        self.full = false;
        self.generation = next_generation();
    }

    /// A number that changes whenever the atlas is started over: on a
    /// change of size, fonts or sub-pixel text, and after a frame that
    /// found the atlas full. Instances made before the change point at
    /// places that now hold other glyphs, so whoever keeps instances
    /// from one frame to the next compares this after
    /// [`crate::Renderer::upload_atlas`] and, when it differs, makes
    /// them all again and draws another frame. No two atlases share a
    /// number, not even those of different `Glyphs`.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// The rows of the atlas to upload, if any changed since the last call.
    pub(crate) fn take_dirty(&mut self) -> Option<std::ops::Range<u32>> {
        self.dirty.take().map(|(first, end)| first..end)
    }

    /// Call when a frame's instances are all made and the atlas is
    /// uploaded. A frame that found the atlas full was drawn without
    /// some glyphs; the atlas starts over, so that the next frame has
    /// room for what it shows, see [`Glyphs::generation`].
    pub(crate) fn end_frame(&mut self) {
        if std::mem::take(&mut self.full) && self.refilled.is_none_or(|at| at.elapsed() >= REFILL_EVERY) {
            self.refilled = Some(Instant::now());
            self.reset();
        }
    }

    /// The font families installed: the fixed-width ones, and all of
    /// them, each sorted by name.
    pub fn families(&self) -> (Vec<String>, Vec<String>) {
        let (mut mono, mut all) = (std::collections::BTreeSet::new(), std::collections::BTreeSet::new());
        for face in self.fonts.db().faces() {
            let Some((name, _)) = face.families.first() else { continue };
            if name.starts_with('.') || name.starts_with('@') {
                continue; // hidden system fonts and vertical variants
            }
            if face.monospaced {
                mono.insert(name.clone());
            }
            all.insert(name.clone());
        }
        (mono.into_iter().collect(), all.into_iter().collect())
    }

    /// Ask for sub-pixel (LCD) text. It is only used where the platform
    /// rasteriser and the system's settings provide it, and only makes
    /// sense on an opaque background that is not post-processed.
    /// Changing it draws every glyph again.
    pub fn set_subpixel(&mut self, on: bool) {
        #[cfg(windows)]
        let on = on && self.native.as_ref().is_some_and(|n| n.lcd_available);
        #[cfg(not(windows))]
        let on = false && on;
        if on != self.subpixel {
            self.subpixel = on;
            self.reset();
        }
    }

    /// Gamma and contrast to blend glyph coverage with: the system's
    /// text settings where they are known.
    pub fn text_blend(&self) -> [f32; 2] {
        #[cfg(windows)]
        if let Some(n) = &self.native {
            return [n.gamma, if self.subpixel { n.contrast } else { n.gray_contrast }];
        }
        [1.8, 0.5]
    }

    pub(crate) fn pixels(&self) -> &[u8] {
        &self.pixels
    }

    /// Room for `w` by `h` pixels. None when there is none left: `full`
    /// is set then, nothing made from here on is kept, and the atlas
    /// starts over when the frame ends.
    fn alloc(&mut self, w: u32, h: u32) -> Option<(u32, u32)> {
        if w + 2 > ATLAS_SIZE || h + 2 > ATLAS_SIZE {
            return None; // larger than the atlas itself: an empty one has no room either
        }
        if self.shelf_x + w + 1 > ATLAS_SIZE {
            self.shelf_x = 1;
            self.shelf_y += self.shelf_h + 1;
            self.shelf_h = 0;
        }
        if self.shelf_y + h + 1 > ATLAS_SIZE {
            self.full = true;
            return None;
        }
        let at = (self.shelf_x, self.shelf_y);
        self.shelf_x += w + 1;
        self.shelf_h = self.shelf_h.max(h);
        // Shelves only go down, so the rows written since an upload are one band.
        let (first, end) = self.dirty.unwrap_or((at.1, at.1));
        self.dirty = Some((first.min(at.1), end.max(at.1 + h)));
        Some(at)
    }

    fn uv(ax: u32, ay: u32, w: u32, h: u32) -> [f32; 4] {
        let a = ATLAS_SIZE as f32;
        [ax as f32 / a, ay as f32 / a, w as f32 / a, h as f32 / a]
    }

    /// Store an alpha mask; returns its quad positioned at the origin.
    fn insert_mask(&mut self, mask: &[u8], w: u32, h: u32) -> Option<GlyphQuad> {
        let (ax, ay) = self.alloc(w, h)?;
        for row in 0..h {
            for col in 0..w {
                let dst = (((ay + row) * ATLAS_SIZE + ax + col) * 4) as usize;
                self.pixels[dst..dst + 4].copy_from_slice(&[255, 255, 255, mask[(row * w + col) as usize]]);
            }
        }
        Some(GlyphQuad { dx: 0.0, dy: 0.0, w: w as f32, h: h as f32, uv: Self::uv(ax, ay, w, h), kind: KIND_MASK })
    }

    /// Shape `text` on one line and rasterise its glyphs into the atlas.
    /// Quads are relative to the line's top-left. `baseline` overrides the
    /// font's own baseline (terminal cells use the grid's). Returns the
    /// quads and the advance width.
    #[allow(clippy::too_many_arguments)]
    fn shape_raster(&mut self, text: &str, font: Font, bold: bool, italic: bool, px: f32, line_h: f32, baseline: Option<f32>) -> (Vec<GlyphQuad>, f32) {
        let family = match font {
            Font::Ui => self.families.ui.clone(),
            Font::Mono => self.families.mono.clone(),
            Font::Icons => self.families.icons.clone(),
        };
        let mut attrs = Attrs::new().family(Family::Name(&family));
        if bold {
            attrs = attrs.weight(Weight::BOLD);
        }
        if italic {
            attrs = attrs.style(Style::Italic);
        }
        let mut buf = Buffer::new(&mut self.fonts, Metrics::new(px, line_h));
        buf.set_text(text, &attrs, Shaping::Advanced, None);
        buf.shape_until_scroll(&mut self.fonts, false);
        let mut width = 0.0f32;
        let mut line_y = px;
        let mut glyphs = Vec::new();
        if let Some(run) = buf.layout_runs().next() {
            width = run.glyphs.iter().map(|g| g.x + g.w).fold(0.0, f32::max);
            line_y = run.line_y;
            glyphs.extend(run.glyphs.iter().map(|g| g.physical((0.0, 0.0), 1.0)));
        }
        let base = baseline.unwrap_or(line_y.round());

        let mut quads = Vec::new();
        for phys in glyphs {
            let raster = match self.rasters.get(&phys.cache_key) {
                Some(r) => *r,
                None => {
                    let r = self.raster_glyph(phys.cache_key);
                    // A glyph that found no room is not a blank one.
                    if r.is_some() || !self.full {
                        self.rasters.insert(phys.cache_key, r);
                    }
                    r
                }
            };
            let Some(r) = raster else { continue };
            quads.push(GlyphQuad { dx: (phys.x + r.left) as f32, dy: base + (phys.y - r.top) as f32, w: r.w as f32, h: r.h as f32, uv: r.uv, kind: r.kind });
        }
        (quads, width)
    }

    /// Rasterise one glyph into the atlas. None for blank glyphs or a full atlas.
    fn raster_glyph(&mut self, key: CacheKey) -> Option<Raster> {
        #[cfg(windows)]
        if let Some(native) = &mut self.native {
            use crate::dwrite::Outcome;
            match native.raster(self.fonts.db(), key, self.subpixel) {
                Outcome::Blank => return None,
                Outcome::Unsupported => {}
                Outcome::Image(c) => {
                    let (ax, ay) = self.alloc(c.w, c.h)?;
                    for row in 0..c.h {
                        for col in 0..c.w {
                            let dst = (((ay + row) * ATLAS_SIZE + ax + col) * 4) as usize;
                            let i = (row * c.w + col) as usize;
                            let px = if c.lcd { [c.data[i * 3], c.data[i * 3 + 1], c.data[i * 3 + 2], c.data[i * 3 + 1]] } else { [255, 255, 255, c.data[i]] };
                            self.pixels[dst..dst + 4].copy_from_slice(&px);
                        }
                    }
                    return Some(Raster { left: c.left, top: c.top, w: c.w, h: c.h, uv: Self::uv(ax, ay, c.w, c.h), kind: if c.lcd { KIND_LCD } else { KIND_MASK } });
                }
            }
        }
        let image = self.swash.get_image(&mut self.fonts, key).clone()?;
        let (w, h) = (image.placement.width, image.placement.height);
        if w == 0 || h == 0 {
            return None;
        }
        let (ax, ay) = self.alloc(w, h)?;
        let kind = if matches!(image.content, SwashContent::Color) { KIND_COLOR } else { KIND_MASK };
        for row in 0..h {
            for col in 0..w {
                let dst = (((ay + row) * ATLAS_SIZE + ax + col) * 4) as usize;
                let i = (row * w + col) as usize;
                let px = match image.content {
                    SwashContent::Mask => [255, 255, 255, image.data[i]],
                    SwashContent::Color => [image.data[i * 4], image.data[i * 4 + 1], image.data[i * 4 + 2], image.data[i * 4 + 3]],
                    SwashContent::SubpixelMask => [255, 255, 255, image.data[i * 4 + 1]],
                };
                self.pixels[dst..dst + 4].copy_from_slice(&px);
            }
        }
        Some(Raster { left: image.placement.left, top: image.placement.top, w, h, uv: Self::uv(ax, ay, w, h), kind })
    }

    fn rasterize_cell(&mut self, text: &str, bold: bool, italic: bool) -> Vec<GlyphQuad> {
        // Box drawing and blocks: our own cell-sized sprites.
        let m = self.metrics;
        let mut chars = text.chars();
        if let (Some(ch), None) = (chars.next(), chars.next()) {
            // A sprite is the same in bold and in italic: one place in the atlas for all.
            if let Some(quad) = self.sprites.get(&ch) {
                return vec![*quad];
            }
            if let Some(mask) = sprites::sprite(ch, m.w as u32, m.h as u32, m.line as u32) {
                let quad = self.insert_mask(&mask, m.w as u32, m.h as u32);
                self.sprites.extend(quad.map(|quad| (ch, quad)));
                return quad.into_iter().collect();
            }
        }
        self.shape_raster(text, Font::Mono, bold, italic, self.font_px, m.h, Some(m.baseline)).0
    }

    /// Append the quads for a terminal cell's `text` at pixel (x, y).
    #[allow(clippy::too_many_arguments)]
    pub fn push(&mut self, text: &str, bold: bool, italic: bool, x: f32, y: f32, color: [f32; 4], out: &mut Vec<Instance>) {
        let style = usize::from(bold) + 2 * usize::from(italic);
        let place = |q: &GlyphQuad| Instance { pos: [x + q.dx, y + q.dy], size: [q.w, q.h], uv_pos: [q.uv[0], q.uv[1]], uv_size: [q.uv[2], q.uv[3]], color, kind: q.kind, clip: crate::NO_CLIP };
        let quads = if let [byte] = text.as_bytes() {
            let i = *byte as usize;
            if self.cells[style].ascii.is_empty() {
                self.cells[style].ascii.resize_with(128, || None);
            }
            if self.cells[style].ascii[i].is_none() {
                let quads = self.rasterize_cell(text, bold, italic);
                if self.full {
                    return out.extend(quads.iter().map(place)); // glyphs may be missing: not to be kept
                }
                self.cells[style].ascii[i] = Some(quads);
            }
            self.cells[style].ascii[i].as_ref().unwrap()
        } else if let Some(hit) = self.cells[style].other.get(text) {
            hit
        } else {
            let quads = self.rasterize_cell(text, bold, italic);
            if self.full {
                return out.extend(quads.iter().map(place));
            }
            // The glyphs stay in the atlas; only what says where is dropped.
            if self.cells[style].other.len() >= CELL_GRAPHEMES_MAX {
                self.cells[style].other.clear();
            }
            self.cells[style].other.entry(text.to_owned()).or_insert(quads)
        };
        out.extend(quads.iter().map(place));
    }

    fn run(&mut self, text: &str, font: Font, px: f32, bold: bool) -> &Run {
        let key = RunStyle { font, px_bits: px.to_bits(), bold };
        if !self.runs.get(&key).is_some_and(|runs| runs.contains_key(text)) {
            let height = (px * 1.35).round();
            let (mut quads, width) = self.shape_raster(text, font, bold, false, px, height, None);
            // An icon is centred by what it draws, text by its letters.
            let lift = if font == Font::Icons { centring(&quads, height) } else { self.lift(font, px, bold, height) };
            for q in &mut quads {
                q.dy += lift;
            }
            if self.full {
                // Glyphs may be missing: good for this frame only.
                self.spill = Run { quads, width: width.ceil(), height };
                return &self.spill;
            }
            let runs = self.runs.entry(key).or_default();
            // Changing titles and input fields can generate unlimited unique runs.
            if runs.len() >= 2048 {
                runs.clear();
            }
            return runs.entry(text.to_owned()).or_insert(Run { quads, width: width.ceil(), height });
        }
        &self.runs[&key][text]
    }

    /// How far down to move text of this font so that its letters sit in
    /// the middle of the line: the middle falls between that of a
    /// capital and that of a small letter, so neither looks off beside
    /// an icon or a dot centred on the same row. A font's own line has
    /// more room above, for accents, and text left there looks low.
    fn lift(&mut self, font: Font, px: f32, bold: bool, height: f32) -> f32 {
        let key = (font, px.to_bits(), bold);
        if let Some(lift) = self.lifts.get(&key) {
            return *lift;
        }
        let letters = self.shape_raster("Hx", font, bold, false, px, height, None).0;
        let lift = if letters.is_empty() {
            0.0
        } else {
            let top = letters.iter().map(|q| q.dy).sum::<f32>() / letters.len() as f32;
            let bottom = letters.iter().map(|q| q.dy + q.h).fold(f32::MIN, f32::max);
            ((height - top - bottom) / 2.0).round()
        };
        // Without both letters it is not the font's: not to be kept.
        if !self.full {
            self.lifts.insert(key, lift);
        }
        lift
    }

    /// Size in pixels of a single-line UI text run.
    pub fn measure(&mut self, text: &str, font: Font, px: f32, bold: bool) -> (f32, f32) {
        let r = self.run(text, font, px, bold);
        (r.width, r.height)
    }

    /// Append a single-line UI text run with its top-left at (x, y).
    #[allow(clippy::too_many_arguments)]
    pub fn push_run(&mut self, text: &str, font: Font, px: f32, bold: bool, x: f32, y: f32, color: [f32; 4], out: &mut Vec<Instance>) {
        let (x, y) = (x.round(), y.round());
        for q in &self.run(text, font, px, bold).quads {
            out.push(Instance { pos: [x + q.dx, y + q.dy], size: [q.w, q.h], uv_pos: [q.uv[0], q.uv[1]], uv_size: [q.uv[2], q.uv[3]], color, kind: q.kind, clip: crate::NO_CLIP });
        }
    }

    /// Append one cell-wide period of curly underline centred on `y_mid`.
    pub fn push_curly(&mut self, x: f32, y_mid: f32, color: [f32; 4], out: &mut Vec<Instance>) {
        if self.curly.is_none() {
            let (mask, h) = sprites::curly(self.metrics.w as u32, self.metrics.line as u32);
            self.curly = self.insert_mask(&mask, self.metrics.w as u32, h);
        }
        if let Some(q) = self.curly {
            out.push(Instance { pos: [x, (y_mid - q.h / 2.0).round()], size: [q.w, q.h], uv_pos: [q.uv[0], q.uv[1]], uv_size: [q.uv[2], q.uv[3]], color, kind: KIND_MASK, clip: crate::NO_CLIP });
        }
    }
}

/// How far down, in whole pixels, to move these quads so that what they
/// draw is in the middle of a line of this height.
fn centring(quads: &[GlyphQuad], height: f32) -> f32 {
    let top = quads.iter().map(|q| q.dy).fold(f32::MAX, f32::min);
    let bottom = quads.iter().map(|q| q.dy + q.h).fold(f32::MIN, f32::max);
    if top > bottom { 0.0 } else { ((height - top - bottom) / 2.0).round() }
}

#[cfg(test)]
mod tests {
    use super::han_locale;

    #[test]
    fn cell_cache_keeps_styles_and_graphemes_separate() {
        use super::*;
        let mut g = Glyphs::new(14.0, Fonts::platform_default());
        for bold in [false, true] {
            for italic in [false, true] {
                for text in ["A", "界", "e\u{301}", "─"] {
                    let draw = |g: &mut Glyphs| {
                        let mut out = Vec::new();
                        g.push(text, bold, italic, 0.0, 0.0, [1.0; 4], &mut out);
                        out.into_iter().map(|q| (q.pos, q.size, q.uv_pos)).collect::<Vec<_>>()
                    };
                    assert_eq!(draw(&mut g), draw(&mut g));
                }
            }
        }
        for cache in &g.cells {
            assert!(cache.ascii[b'A' as usize].is_some());
            assert_eq!(cache.other.len(), 3);
        }
    }

    #[test]
    fn a_full_atlas_starts_over_and_nothing_stays_blank() {
        use super::*;
        let mut g = Glyphs::new(14.0, Fonts::platform_default());
        let draw = |g: &mut Glyphs, text: &str, bold: bool| {
            let mut out = Vec::new();
            g.push(text, bold, false, 0.0, 0.0, [1.0; 4], &mut out);
            out.into_iter().map(|q| q.uv_pos).collect::<Vec<_>>()
        };
        assert_eq!(g.take_dirty(), Some(0..ATLAS_SIZE), "a new atlas is uploaded whole");
        // A sprite is drawn once, whatever the style of the text; only its rows are uploaded.
        let line = draw(&mut g, "─", false);
        assert_eq!((line.len(), g.sprites.len()), (1, 1));
        assert_eq!(g.take_dirty(), Some(1..1 + g.metrics.h as u32));
        assert_eq!((draw(&mut g, "─", true), g.sprites.len(), g.take_dirty()), (line.clone(), 1, None));

        // No room left: what is asked for now is missing, and not kept as missing.
        let before = g.generation();
        g.shelf_y = ATLAS_SIZE - 2;
        assert!(draw(&mut g, "│", false).is_empty() && draw(&mut g, "é", false).is_empty());
        assert!(g.full && g.cells[0].other.len() == 1 && g.rasters.values().all(Option::is_some) && !g.sprites.contains_key(&'│'));
        assert!(g.measure("title", Font::Ui, 13.0, false).1 > 0.0 && g.runs.is_empty() && g.lifts.is_empty());
        assert_eq!((draw(&mut g, "─", false), g.generation()), (line, before), "what the frame already has stays where it is");
        // The frame over, the atlas starts again, and the next frame draws it all.
        g.end_frame();
        assert_ne!(g.generation(), before);
        assert_eq!((draw(&mut g, "│", false).len(), draw(&mut g, "─", true).len()), (1, 1));
        assert!(!g.full && g.cells[0].other.contains_key("│"));
        assert_eq!(g.take_dirty(), Some(0..ATLAS_SIZE), "and is uploaded whole");

        // A frame that fills it again at once does not start it over without end.
        let after = g.generation();
        g.shelf_y = ATLAS_SIZE - 2;
        assert!(draw(&mut g, "┼", false).is_empty());
        g.end_frame();
        assert_eq!((g.generation(), g.full), (after, false));
        g.refilled = Some(Instant::now() - REFILL_EVERY);
        assert!(draw(&mut g, "┼", false).is_empty());
        g.end_frame();
        assert_ne!(g.generation(), after);
    }

    #[test]
    fn the_size_changes_in_place_to_what_a_new_one_would_be() {
        use super::*;
        let mut g = Glyphs::new(14.0, Fonts::platform_default());
        let mut out = Vec::new();
        g.push("A", false, false, 0.0, 0.0, [1.0; 4], &mut out);
        g.push("─", false, false, 0.0, 0.0, [1.0; 4], &mut out);
        g.take_dirty();
        let before = g.generation();
        g.set_font_px(14.0);
        assert_eq!(g.generation(), before, "the same size changes nothing");
        g.set_font_px(21.0);
        let fresh = Glyphs::new(21.0, Fonts::platform_default());
        let all = |m: CellMetrics| (m.w, m.h, m.baseline, m.line);
        assert_eq!(all(g.metrics), all(fresh.metrics));
        assert!(g.generation() != before && g.generation() != fresh.generation());
        assert!(g.cells[0].ascii.is_empty() && g.sprites.is_empty() && g.rasters.is_empty());
        assert_eq!(g.take_dirty(), Some(0..ATLAS_SIZE));
        // The families and the line height change the same way.
        g.set_fonts(21.0, Fonts { line_height: 2.0, ..Fonts::platform_default() });
        assert_eq!(g.metrics.h, 42.0);
    }

    #[test]
    fn letters_and_icons_sit_in_the_middle_of_their_line() {
        use super::*;
        // The middle of what a run draws, and the middle of its line.
        fn middles(g: &mut Glyphs, text: &str, font: Font, px: f32) -> Option<(f32, f32)> {
            let r = g.run(text, font, px, false);
            let top = r.quads.iter().map(|q| q.dy).fold(f32::MAX, f32::min);
            let bottom = r.quads.iter().map(|q| q.dy + q.h).fold(f32::MIN, f32::max);
            // No font to draw with leaves nothing to place.
            (top <= bottom).then_some(((top + bottom) / 2.0, r.height / 2.0))
        }
        for scale in [1.0f32, 1.25, 1.5, 2.0] {
            let mut g = Glyphs::new(14.0, Fonts::platform_default());
            for px in [8.0, 10.0] {
                if let Some((ink, line)) = middles(&mut g, "\u{E8BB}", Font::Icons, px * scale) {
                    assert!((ink - line).abs() <= 0.5, "icon at {scale}: {ink} in a line with its middle at {line}");
                }
            }
            for font in [Font::Ui, Font::Mono] {
                if let (Some((capital, line)), Some((small, _))) = (middles(&mut g, "H", font, 12.5 * scale), middles(&mut g, "x", font, 12.5 * scale)) {
                    assert!(capital - 0.5 <= line && line <= small + 0.5, "{font:?} at {scale}: a line's middle at {line}, a capital's at {capital}, a small letter's at {small}");
                }
            }
        }
    }

    #[test]
    fn locales_reduce_to_the_names_the_fallback_list_knows() {
        for (given, wanted) in [("ja-JP", "ja"), ("ko_KR", "ko"), ("zh-Hant-TW", "zh-TW"), ("zh-HK", "zh-HK"), ("zh-Hans-CN", "zh-CN"), ("tr-TR", "tr-TR"), ("en-US", "en-US")] {
            assert_eq!(han_locale(given), wanted);
        }
    }
}
