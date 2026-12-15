//! Beacon's UI layer.
//!
//! The application describes the whole window as a tree of [`El`]s every
//! time something changes. [`render`] lays the tree out with flexbox,
//! paints it into draw instances, and returns a [`Frame`] recording where
//! interactive elements and embedded slots (terminal panes) ended up.
//! Application state lives in the application; this layer keeps none.

mod input;
pub use input::TextInput;

use unicode_segmentation::UnicodeSegmentation;
use beacon_render::{Font, Glyphs, Instance, KIND_ROUNDED, KIND_ROUNDED_STROKE, KIND_SOLID, NO_CLIP};
use taffy::prelude::*;

pub type Color = [f32; 4];

/// Opaque colour from 0xRRGGBB.
pub const fn rgb(hex: u32) -> Color {
    [((hex >> 16) & 0xff) as f32 / 255.0, ((hex >> 8) & 0xff) as f32 / 255.0, (hex & 0xff) as f32 / 255.0, 1.0]
}

/// Colour from 0xRRGGBB with the given opacity.
pub const fn rgba(hex: u32, alpha: f32) -> Color {
    let c = rgb(hex);
    [c[0], c[1], c[2], alpha]
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }

    /// The part of this rectangle inside `other`, if there is any.
    pub fn within(&self, other: &Rect) -> Option<Rect> {
        let (x, y) = (self.x.max(other.x), self.y.max(other.y));
        let (right, bottom) = ((self.x + self.w).min(other.x + other.w), (self.y + self.h).min(other.y + other.h));
        (right > x && bottom > y).then_some(Rect { x, y, w: right - x, h: bottom - y })
    }
}

/// Identifies an interactive element or a slot. The application chooses values.
pub type Id = u64;

#[derive(Clone, Debug)]
struct Text {
    content: String,
    font: Font,
    px: f32,
    bold: bool,
    color: Color,
}

/// One node of the UI tree.
#[derive(Clone, Debug, Default)]
pub struct El {
    style: Style,
    bg: Option<Color>,
    hover_bg: Option<Color>,
    hover_fg: Option<Color>,
    radius: f32,
    border: Option<(f32, Color)>,
    text: Option<Text>,
    id: Option<Id>,
    slot: Option<Id>,
    truncate: bool,
    keep_end: bool,
    /// How far the children are moved up, when this element shows only
    /// what fits inside it.
    scroll: Option<f32>,
    /// Something shown floating beside this element, over everything else.
    popup: Option<Box<El>>,
    /// On the root: the element to mark as having keyboard focus.
    ring: Option<(Id, Color)>,
    children: Vec<El>,
}

/// A container laying its children out left to right, centred vertically.
pub fn row() -> El {
    El { style: Style { display: Display::Flex, flex_direction: FlexDirection::Row, align_items: AlignItems::CENTER, ..Default::default() }, ..Default::default() }
}

/// A container laying its children out top to bottom, stretched horizontally.
pub fn col() -> El {
    El { style: Style { display: Display::Flex, flex_direction: FlexDirection::Column, ..Default::default() }, ..Default::default() }
}

/// A single line of text.
pub fn text(content: impl Into<String>, px: f32, color: Color) -> El {
    El { text: Some(Text { content: content.into(), font: Font::Ui, px, bold: false, color }), style: Style { flex_shrink: 0.0, ..Default::default() }, ..Default::default() }
}

/// An empty element that takes up the remaining space.
pub fn spacer() -> El {
    El::default().grow()
}

/// A region the application fills itself (a terminal pane).
pub fn slot(id: Id) -> El {
    El { slot: Some(id), ..Default::default() }.grow()
}

impl El {
    pub fn child(mut self, el: El) -> Self {
        self.children.push(el);
        self
    }

    pub fn children(mut self, els: impl IntoIterator<Item = El>) -> Self {
        self.children.extend(els);
        self
    }

    /// Take the remaining space along the parent's main axis.
    pub fn grow(mut self) -> Self {
        self.style.flex_grow = 1.0;
        self.style.flex_basis = length(0.0);
        self.style.min_size = Size { width: length(0.0), height: length(0.0) };
        self
    }

    pub fn w(mut self, px: f32) -> Self {
        self.style.size.width = length(px);
        self.style.flex_shrink = 0.0;
        self
    }

    pub fn h(mut self, px: f32) -> Self {
        self.style.size.height = length(px);
        self.style.flex_shrink = 0.0;
        self
    }

    pub fn max_w(mut self, px: f32) -> Self {
        self.style.max_size.width = length(px);
        self
    }

    /// Fill the parent's height (for children of a row).
    pub fn fill_h(mut self) -> Self {
        self.style.align_self = Some(AlignSelf::STRETCH);
        self
    }

    pub fn gap(mut self, px: f32) -> Self {
        self.style.gap = Size { width: length(px), height: length(px) };
        self
    }

    /// Padding: horizontal, vertical.
    pub fn pad(mut self, x: f32, y: f32) -> Self {
        self.style.padding = taffy::Rect { left: length(x), right: length(x), top: length(y), bottom: length(y) };
        self
    }

    /// Centre children on both axes.
    pub fn center(mut self) -> Self {
        self.style.align_items = AlignItems::CENTER;
        self.style.justify_content = JustifyContent::CENTER;
        self
    }

    pub fn bg(mut self, c: Color) -> Self {
        self.bg = Some(c);
        self
    }

    /// Background while the pointer is over this element. Needs [`El::id`].
    pub fn hover_bg(mut self, c: Color) -> Self {
        self.hover_bg = Some(c);
        self
    }

    /// Text colour of all descendants while the pointer is over this element.
    pub fn hover_fg(mut self, c: Color) -> Self {
        self.hover_fg = Some(c);
        self
    }

    pub fn radius(mut self, px: f32) -> Self {
        self.radius = px;
        self
    }

    pub fn border(mut self, width: f32, c: Color) -> Self {
        self.border = Some((width, c));
        self
    }

    /// Make the element interactive: it is reported by [`Frame::hit`].
    pub fn id(mut self, id: Id) -> Self {
        self.id = Some(id);
        self
    }

    pub fn min_w(mut self, px: f32) -> Self {
        self.style.min_size.width = length(px);
        self
    }

    /// Allow the element to get narrower than its content when space runs out.
    pub fn shrink(mut self) -> Self {
        self.style.flex_shrink = 1.0;
        self.style.min_size.width = length(0.0);
        self
    }

    /// Centre children across the container's cross axis only.
    pub fn align_center(mut self) -> Self {
        self.style.align_items = AlignItems::CENTER;
        self
    }

    /// For text: shrink with the available space and end in an ellipsis.
    /// Show only what fits inside this element, with its children moved
    /// up by `offset` pixels. Children keep their sizes however many
    /// there are; what is outside is neither drawn nor clickable.
    pub fn scroll(mut self, offset: f32) -> Self {
        self.scroll = Some(offset);
        self.style.overflow = taffy::Point { x: taffy::Overflow::Hidden, y: taffy::Overflow::Hidden };
        self
    }

    /// Show `el` floating under this element, or over it where there is
    /// no room below: on top of everything else, at its own size, and
    /// outside any scrolled element this one is in. Nothing is shown
    /// while this element is itself scrolled out of view.
    pub fn popup(mut self, el: El) -> Self {
        self.popup = Some(Box::new(el));
        self
    }

    /// Set on the root: draw a ring in this colour inside the element
    /// with this id, to show it has keyboard focus.
    pub fn ring(mut self, id: Id, color: Color) -> Self {
        self.ring = Some((id, color));
        self
    }

    pub fn truncate(mut self) -> Self {
        self.truncate = true;
        self.shrink()
    }

    /// Keep the text adjacent to a caret visible as the input grows.
    pub fn truncate_start(mut self) -> Self {
        self.keep_end = true;
        self.truncate()
    }

    pub fn bold(mut self) -> Self {
        if let Some(t) = &mut self.text {
            t.bold = true;
        }
        self
    }

    pub fn font(mut self, font: Font) -> Self {
        if let Some(t) = &mut self.text {
            t.font = font;
        }
        self
    }
}

/// Result of laying out and painting one frame.
#[derive(Debug, Default)]
pub struct Frame {
    hits: Vec<(Id, Rect)>,
    slots: Vec<(Id, Rect)>,
}

impl Frame {
    /// The topmost interactive element under the point.
    pub fn hit(&self, x: f32, y: f32) -> Option<Id> {
        self.hits.iter().rev().find(|(_, r)| r.contains(x, y)).map(|(id, _)| *id)
    }

    pub fn slot(&self, id: Id) -> Option<Rect> {
        self.slots.iter().find(|(s, _)| *s == id).map(|(_, r)| *r)
    }

    pub fn rect(&self, id: Id) -> Option<Rect> {
        self.hits.iter().find(|(s, _)| *s == id).map(|(_, r)| *r)
    }

    /// The interactive elements drawn over `id`, which a point on both
    /// finds first. None if `id` is not in the frame.
    pub fn above(&self, id: Id) -> Vec<Rect> {
        let Some(at) = self.hits.iter().position(|(s, _)| *s == id) else { return Vec::new() };
        self.hits[at + 1..].iter().map(|(_, r)| *r).collect()
    }

    /// Every interactive element, bottom first.
    pub fn hits(&self) -> impl Iterator<Item = (Id, Rect)> + '_ {
        self.hits.iter().copied()
    }
}

fn build(tree: &mut TaffyTree<()>, el: &El, glyphs: &mut Glyphs, room: Option<(f32, f32)>) -> NodeId {
    let mut style = el.style.clone();
    // Size the root in the layout tree, without cloning the element tree.
    if let Some((w, h)) = room {
        style.size = Size { width: length(w), height: length(h) };
    }
    if let Some(t) = &el.text {
        let (w, h) = glyphs.measure(&t.content, t.font, t.px, t.bold);
        style.size = Size { width: length(w), height: length(h) };
    }
    let children: Vec<NodeId> = el.children.iter().map(|c| build(tree, c, glyphs, None)).collect();
    tree.new_with_children(style, &children).expect("taffy node")
}

struct PaintCtx<'c, 'e> {
    tree: &'c TaffyTree<()>,
    glyphs: &'c mut Glyphs,
    out: &'c mut Vec<Instance>,
    frame: &'c mut Frame,
    pointer: Option<(f32, f32)>,
    /// The rectangle painting is confined to, inside a scrolled element.
    clip: Option<Rect>,
    ring: Option<(Id, Color)>,
    /// Pop-ups met on the way, with the rectangle of what they belong to.
    popups: Vec<(&'e El, Rect)>,
    /// Whether the pointer changed how anything here looks.
    lit: bool,
}

/// The texts cut to fit, by what decided the cut: finding one shapes
/// the text a dozen times over, and every frame shows the same ones.
#[derive(Default)]
struct Fits {
    by_look: std::collections::HashMap<FitLook, std::collections::HashMap<String, String>>,
    kept: usize,
}

/// Which atlas measured ([`Glyphs::generation`]: another font or size
/// is another atlas), the font, the size, bold, the width to fit, and
/// which end is kept.
type FitLook = (u64, Font, u32, bool, u32, bool);

thread_local! {
    static FITS: std::cell::RefCell<Fits> = std::cell::RefCell::default();
}

impl Fits {
    /// A window being resized asks for a new width every frame.
    const MOST: usize = 1024;

    fn fit(&mut self, glyphs: &mut Glyphs, t: &Text, max_w: f32, keep_end: bool) -> &str {
        let look = (glyphs.generation(), t.font, t.px.to_bits(), t.bold, max_w.to_bits(), keep_end);
        if !self.by_look.get(&look).is_some_and(|fits| fits.contains_key(&t.content)) {
            if self.kept >= Self::MOST {
                *self = Fits::default();
            }
            self.kept += 1;
            self.by_look.entry(look).or_default().insert(t.content.clone(), fit(glyphs, t, max_w, keep_end));
        }
        &self.by_look[&look][&t.content]
    }
}

/// The longest prefix or suffix of the text that fits `max_w` with an ellipsis.
fn fit(glyphs: &mut Glyphs, t: &Text, max_w: f32, keep_end: bool) -> String {
    // Cut only between grapheme clusters, never inside one.
    let ends: Vec<usize> = t.content.grapheme_indices(true).map(|(i, g)| i + g.len()).collect();
    let boundary = |n: usize| if n == 0 { 0 } else { ends[n - 1] };
    let candidate = |n: usize| if keep_end {
        format!("\u{2026}{}", &t.content[boundary(ends.len() - n)..])
    } else {
        format!("{}\u{2026}", t.content[..boundary(n)].trim_end())
    };
    let (mut lo, mut hi) = (0, ends.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if glyphs.measure(&candidate(mid), t.font, t.px, t.bold).0 <= max_w {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    if lo == 0 && glyphs.measure("\u{2026}", t.font, t.px, t.bold).0 > max_w { String::new() } else { candidate(lo) }
}

fn paint<'e>(ctx: &mut PaintCtx<'_, 'e>, el: &'e El, node: NodeId, ox: f32, oy: f32, inherited_fg: Option<Color>) {
    let l = ctx.tree.layout(node).expect("layout");
    let r = Rect { x: (ox + l.location.x).round(), y: (oy + l.location.y).round(), w: l.size.width.round(), h: l.size.height.round() };
    let hovered = el.id.is_some() && ctx.pointer.is_some_and(|(x, y)| r.contains(x, y) && ctx.clip.is_none_or(|c| c.contains(x, y)));

    ctx.lit |= hovered && (el.hover_bg.is_some() || el.hover_fg.is_some());

    let bg = if hovered { el.hover_bg.or(el.bg) } else { el.bg };
    if let Some(color) = bg {
        let kind = if el.radius > 0.0 { KIND_ROUNDED } else { KIND_SOLID };
        ctx.out.push(Instance { pos: [r.x, r.y], size: [r.w, r.h], uv_pos: [el.radius, 0.0], uv_size: [0.0; 2], color, kind, clip: NO_CLIP });
    }
    if let Some((width, color)) = el.border {
        ctx.out.push(Instance { pos: [r.x, r.y], size: [r.w, r.h], uv_pos: [el.radius, width], uv_size: [0.0; 2], color, kind: KIND_ROUNDED_STROKE, clip: NO_CLIP });
    }
    let fg = if hovered { el.hover_fg.or(inherited_fg) } else { inherited_fg };
    if let Some(t) = &el.text {
        let color = fg.unwrap_or(t.color);
        if el.truncate && ctx.glyphs.measure(&t.content, t.font, t.px, t.bold).0 > r.w + 0.5 {
            FITS.with_borrow_mut(|fits| {
                let shown = fits.fit(ctx.glyphs, t, r.w, el.keep_end);
                ctx.glyphs.push_run(shown, t.font, t.px, t.bold, r.x, r.y, color, ctx.out);
            });
        } else {
            ctx.glyphs.push_run(&t.content, t.font, t.px, t.bold, r.x, r.y, color, ctx.out);
        }
    }
    if let Some(id) = el.id {
        ctx.frame.hits.push((id, r));
    }
    if let Some(id) = el.slot {
        ctx.frame.slots.push((id, r));
    }
    if let Some(popup) = &el.popup
        && ctx.clip.is_none_or(|c| r.within(&c).is_some())
    {
        ctx.popups.push((popup, r));
    }
    // The focus ring goes on last, over the element's own border.
    let ring = ctx.ring.filter(|(id, _)| el.id == Some(*id)).map(|(_, color)| Instance { pos: [r.x, r.y], size: [r.w, r.h], uv_pos: [el.radius, 2.0], uv_size: [0.0; 2], color, kind: KIND_ROUNDED_STROKE, clip: NO_CLIP });
    let children = ctx.tree.children(node).expect("children");
    let Some(offset) = el.scroll else {
        for (child, child_node) in el.children.iter().zip(children) {
            paint(ctx, child, child_node, ox + l.location.x, oy + l.location.y, fg);
        }
        ctx.out.extend(ring);
        return;
    };
    // Paint the children moved up, then cut what they drew, and where
    // they can be clicked, down to this element.
    let outer = ctx.clip;
    let Some(window) = outer.map_or(Some(r), |c| r.within(&c)) else { return };
    let ring = ring.map(|q| Instance { clip: [window.x, window.y, window.x + window.w, window.y + window.h], ..q });
    let (first_quad, first_hit, first_slot) = (ctx.out.len(), ctx.frame.hits.len(), ctx.frame.slots.len());
    ctx.clip = Some(window);
    for (child, child_node) in el.children.iter().zip(children) {
        paint(ctx, child, child_node, ox + l.location.x, oy + l.location.y - offset.round(), fg);
    }
    ctx.clip = outer;
    let (right, bottom) = (window.x + window.w, window.y + window.h);
    let kept = retain_in(&mut ctx.out[first_quad..], |q| {
        q.clip = [q.clip[0].max(window.x), q.clip[1].max(window.y), q.clip[2].min(right), q.clip[3].min(bottom)];
        q.pos[0] < right && q.pos[1] < bottom && q.pos[0] + q.size[0] > window.x && q.pos[1] + q.size[1] > window.y
    });
    ctx.out.truncate(first_quad + kept);
    for list in [(&mut ctx.frame.hits, first_hit), (&mut ctx.frame.slots, first_slot)] {
        let (list, first) = list;
        let kept = retain_in(&mut list[first..], |(_, rect)| rect.within(&window).map(|inside| *rect = inside).is_some());
        list.truncate(first + kept);
    }
    ctx.out.extend(ring);
}

/// Keep the items `keep` says to, in order at the front of the slice,
/// and return how many those are.
fn retain_in<T: Copy>(items: &mut [T], mut keep: impl FnMut(&mut T) -> bool) -> usize {
    let mut kept = 0;
    for i in 0..items.len() {
        if keep(&mut items[i]) {
            items[kept] = items[i];
            kept += 1;
        }
    }
    kept
}

/// What changes how elements look: the pointer, and the focus ring.
type Looks = (Option<(f32, f32)>, Option<(Id, Color)>);

/// One of the trees a frame is made of: the window's, or a pop-up's.
struct Stage {
    /// Where its interactive elements start in [`Frame::hits`].
    first_hit: usize,
    /// Whether the pointer changed how anything in it looks.
    lit: bool,
}

/// Lay out `root` in a `size` window and append its draw instances to
/// `out`. `pointer` is the pointer position, used for hover styling:
/// only what a click there would reach is styled, so nothing under a
/// pop-up lights up through it.
pub fn render(root: &El, size: (f32, f32), pointer: Option<(f32, f32)>, glyphs: &mut Glyphs, out: &mut Vec<Instance>) -> Frame {
    let start = out.len();
    let (frame, stages) = render_stages(root, size, pointer, &[], glyphs, out);
    let Some((x, y)) = pointer else { return frame };
    // Where a pop-up lands is known only once what it hangs from is
    // painted. So when one turns out to take the pointer from something
    // lit under it, which is rare, the frame is painted once more with
    // the pointer kept from what is underneath.
    let under = |i: usize| stages.get(i + 1).is_some_and(|above| frame.hits[above.first_hit..].iter().any(|(_, r)| r.contains(x, y)));
    let dark: Vec<bool> = stages.iter().enumerate().map(|(i, stage)| stage.lit && under(i)).collect();
    if !dark.contains(&true) {
        return frame;
    }
    out.truncate(start);
    render_stages(root, size, pointer, &dark, glyphs, out).0
}

/// Paint the window's tree and then every pop-up, each a stage over the
/// ones before. A stage that `dark` names is painted with no pointer.
fn render_stages(root: &El, size: (f32, f32), pointer: Option<(f32, f32)>, dark: &[bool], glyphs: &mut Glyphs, out: &mut Vec<Instance>) -> (Frame, Vec<Stage>) {
    let ring = root.ring;
    let mut frame = Frame::default();
    let mut stages: Vec<Stage> = Vec::new();
    // Paint a tree whose root is `el`, with its corner at `at`, and
    // return the pop-ups found in it.
    #[allow(clippy::too_many_arguments)]
    fn stage<'e>(el: &'e El, room: Option<(f32, f32)>, place: impl FnOnce(f32, f32) -> (f32, f32, bool), cx: Looks, glyphs: &mut Glyphs, out: &mut Vec<Instance>, frame: &mut Frame, stages: &mut Vec<Stage>) -> Vec<(&'e El, Rect)> {
        let mut tree: TaffyTree<()> = TaffyTree::new();
        let node = build(&mut tree, el, glyphs, room);
        let available = match room {
            Some((w, h)) => Size { width: AvailableSpace::Definite(w), height: AvailableSpace::Definite(h) },
            None => Size::MAX_CONTENT,
        };
        tree.compute_layout(node, available).expect("layout");
        let whole = tree.layout(node).expect("layout").size;
        let (x, y, shadow) = place(whole.width, whole.height);
        if shadow {
            // A soft shadow lifts it off what is underneath.
            for layer in 1..=5 {
                let grow = layer as f32 * 2.0;
                out.push(Instance { pos: [x - grow, y - grow + 4.0], size: [whole.width + 2.0 * grow, whole.height + 2.0 * grow], uv_pos: [el.radius + grow, 0.0], uv_size: [0.0; 2], color: [0.0, 0.0, 0.0, 0.07], kind: KIND_ROUNDED, clip: NO_CLIP });
            }
        }
        let first_hit = frame.hits.len();
        let mut ctx = PaintCtx { tree: &tree, glyphs, out, frame, pointer: cx.0, clip: None, ring: cx.1, popups: Vec::new(), lit: false };
        paint(&mut ctx, el, node, x, y, None);
        stages.push(Stage { first_hit, lit: ctx.lit });
        ctx.popups
    }
    let seen = |stages: &Vec<Stage>| if dark.get(stages.len()).copied().unwrap_or(false) { None } else { pointer };
    let mut waiting: std::collections::VecDeque<(&El, Rect)> = stage(root, Some(size), |_, _| (0.0, 0.0, false), (seen(&stages), ring), glyphs, out, &mut frame, &mut stages).into();
    while let Some((popup, anchor)) = waiting.pop_front() {
        // Under what it belongs to with their right edges in line, or
        // over it when there is no room below; always inside the window.
        let place = |w: f32, h: f32| {
            let (gap, margin) = (4.0, 4.0);
            let x = (anchor.x + anchor.w - w).min(size.0 - w - margin).max(margin);
            let (below, above) = (anchor.y + anchor.h + gap, anchor.y - gap - h);
            let y = if below + h <= size.1 - margin || above < margin { below.min(size.1 - h - margin).max(margin) } else { above };
            (x.round(), y.round(), true)
        };
        waiting.extend(stage(popup, None, place, (seen(&stages), ring), glyphs, out, &mut frame, &mut stages));
    }
    (frame, stages)
}

#[cfg(test)]
mod tests {
    use super::*;
    use beacon_render::Fonts;

    fn glyphs() -> Glyphs {
        Glyphs::new(16.0, Fonts::platform_default())
    }

    #[test]
    fn column_with_fixed_bar_and_growing_slot() {
        let ui = col().child(row().h(40.0).child(spacer().fill_h().id(1)).child(El::default().w(46.0).fill_h().id(2))).child(slot(9));
        let mut out = Vec::new();
        let f = render(&ui, (800.0, 600.0), None, &mut glyphs(), &mut out);
        assert_eq!(f.slot(9), Some(Rect { x: 0.0, y: 40.0, w: 800.0, h: 560.0 }));
        assert_eq!(f.rect(2), Some(Rect { x: 754.0, y: 0.0, w: 46.0, h: 40.0 }));
        assert_eq!(f.hit(10.0, 10.0), Some(1));
        assert_eq!(f.hit(780.0, 10.0), Some(2));
        assert_eq!(f.hit(400.0, 300.0), None);
    }

    #[test]
    fn long_text_is_truncated_to_its_box() {
        let ui = row().child(row().w(90.0).h(30.0).child(text("a very long title that cannot possibly fit", 13.0, rgb(0xffffff)).truncate())).child(spacer());
        let mut out = Vec::new();
        render(&ui, (400.0, 30.0), None, &mut glyphs(), &mut out);
        assert!(!out.is_empty());
        assert!(out.iter().all(|i| i.pos[0] + i.size[0] <= 91.0), "glyphs stay inside the 90px box");
    }

    #[test]
    fn a_scrolled_element_shows_and_takes_clicks_only_inside_itself() {
        // Ten rows of 40 in a window of 100, between a header and a footer.
        let rows = (0..10).map(|n| row().h(40.0).id(10 + n).hover_bg(rgb(0xff0000)).child(text("row", 13.0, rgb(0xffffff))));
        let list = |offset: f32| col().child(row().h(30.0).id(1)).child(col().grow().scroll(offset).children(rows.clone())).child(row().h(70.0).id(2));
        let mut g = glyphs();
        let mut out = Vec::new();
        let f = render(&list(0.0), (300.0, 200.0), None, &mut g, &mut out);
        assert_eq!(f.rect(2), Some(Rect { x: 0.0, y: 130.0, w: 300.0, h: 70.0 }), "the rows do not push the footer away");
        assert_eq!(f.rect(10), Some(Rect { x: 0.0, y: 30.0, w: 300.0, h: 40.0 }));
        assert_eq!(f.rect(12), Some(Rect { x: 0.0, y: 110.0, w: 300.0, h: 20.0 }), "a row cut by the edge is clickable where it shows");
        assert_eq!((f.rect(13), f.hit(10.0, 150.0)), (None, Some(2)), "rows below the window are not there");
        assert!(!out.is_empty() && out.iter().all(|q| q.clip == [0.0, 30.0, 300.0, 130.0]), "everything drawn is confined to the window");

        // Moved up by 60: the second row is half gone, the fourth is the last in.
        let mut hot = Vec::new();
        let f = render(&list(60.0), (300.0, 200.0), Some((10.0, 20.0)), &mut g, &mut hot);
        assert_eq!((f.rect(10), f.rect(11)), (None, Some(Rect { x: 0.0, y: 30.0, w: 300.0, h: 20.0 })));
        assert_eq!((f.rect(13), f.rect(14)), (Some(Rect { x: 0.0, y: 90.0, w: 300.0, h: 40.0 }), None));
        assert_eq!(f.hit(10.0, 20.0), Some(1), "the header is clicked, not the row scrolled under it");
        assert!(hot.iter().all(|q| q.color != rgb(0xff0000)), "nor does that row light up");
    }

    #[test]
    fn a_popup_floats_over_everything_beside_what_it_belongs_to() {
        let menu = || col().w(120.0).h(90.0).radius(6.0).bg(rgb(0x222222)).id(50).child(row().h(30.0).id(51));
        // A button in a scrolled list, with rows under it and a footer.
        let page = |offset: f32, y: f32| {
            let button = row().h(30.0).child(spacer()).child(row().w(80.0).h(30.0).id(5).popup(menu()));
            col().child(El::default().h(y)).child(col().h(100.0).scroll(offset).child(button).children((0..5).map(|n| row().h(40.0).id(10 + n)))).child(row().grow().id(2))
        };
        let mut g = glyphs();
        let mut out = Vec::new();
        let f = render(&page(0.0, 20.0), (300.0, 400.0), None, &mut g, &mut out);
        // Under the button, right edges in line, at its own size, and not cut by the list.
        assert_eq!(f.rect(50), Some(Rect { x: 176.0, y: 54.0, w: 120.0, h: 90.0 }));
        assert_eq!(f.hit(250.0, 60.0), Some(51), "it is clicked before the rows under it");
        assert_eq!(f.hit(250.0, 130.0), Some(50), "and before the footer it hangs over");
        assert!(out.iter().rev().take(2).all(|q| q.clip == NO_CLIP));
        assert_eq!(f.hit(20.0, 60.0), Some(10), "beside it the page works as before");

        // No room below: it opens over the button.
        let f = render(&page(0.0, 290.0), (300.0, 400.0), None, &mut g, &mut Vec::new());
        assert_eq!(f.rect(50).map(|r| r.y), Some(290.0 - 4.0 - 90.0));
        // The button scrolled out of view takes its pop-up with it.
        let f = render(&page(40.0, 20.0), (300.0, 400.0), None, &mut g, &mut Vec::new());
        assert_eq!((f.rect(5), f.rect(50)), (None, None));
    }

    #[test]
    fn nothing_lights_up_under_a_popup() {
        let (red, green) = (rgb(0xff0000), rgb(0x00ff00));
        // A button with a menu under it, which hangs over the row below.
        let menu = col().w(120.0).h(90.0).bg(rgb(0x222222)).id(50).child(row().h(30.0).id(51).hover_bg(green));
        let ui = col().child(row().h(30.0).child(spacer()).child(row().w(80.0).h(30.0).id(5).popup(menu))).child(row().h(200.0).id(10).hover_bg(red).hover_fg(red).child(text("row", 13.0, rgb(0xffffff))));
        let mut g = glyphs();
        let lit = |g: &mut Glyphs, at: (f32, f32)| {
            let mut out = vec![Instance { pos: [0.0; 2], size: [0.0; 2], uv_pos: [0.0; 2], uv_size: [0.0; 2], color: [0.5; 4], kind: KIND_SOLID, clip: NO_CLIP }];
            let f = render(&ui, (300.0, 400.0), Some(at), g, &mut out);
            assert_eq!(out[0].color, [0.5; 4], "what was there before stays");
            (f.hit(at.0, at.1), out.iter().any(|q| q.color == red), out.iter().any(|q| q.color == green), out.len())
        };
        // On the menu, over the row: the click is the menu's, and the row stays dark.
        let (hit, row_lit, item_lit, drawn) = lit(&mut g, (250.0, 100.0));
        assert_eq!((hit, row_lit, item_lit), (Some(50), false, false));
        assert_eq!(lit(&mut g, (250.0, 40.0)), (Some(51), false, true, drawn + 1), "the menu's own item does light up");
        // Beside the menu the row is the one under the pointer.
        assert_eq!(lit(&mut g, (20.0, 100.0)), (Some(10), true, false, drawn + 1));
    }

    #[test]
    fn a_fitted_text_is_cut_once_and_then_remembered() {
        let title = "a very long title that cannot possibly fit";
        let ui = |w: f32| row().child(row().w(w).h(30.0).child(text(title, 13.0, rgb(0xffffff)).truncate())).child(spacer());
        let kept = || FITS.with_borrow(|fits| (fits.kept, fits.by_look.values().map(|fits| fits.len()).sum::<usize>()));
        let mut g = glyphs();
        let (mut first, mut again) = (Vec::new(), Vec::new());
        render(&ui(90.0), (400.0, 30.0), None, &mut g, &mut first);
        assert_eq!(kept(), (1, 1));
        render(&ui(90.0), (400.0, 30.0), None, &mut g, &mut again);
        assert_eq!(kept(), (1, 1));
        assert_eq!(first.iter().map(|q| (q.pos, q.uv_pos)).collect::<Vec<_>>(), again.iter().map(|q| (q.pos, q.uv_pos)).collect::<Vec<_>>());
        // Another width is another cut, and so is another atlas: its font may be another.
        render(&ui(120.0), (400.0, 30.0), None, &mut g, &mut again);
        render(&ui(120.0), (400.0, 30.0), None, &mut glyphs(), &mut again);
        assert_eq!(kept(), (3, 3));
        // It does not grow without end.
        for w in 0..Fits::MOST {
            render(&ui(130.0 + w as f32), (2000.0, 30.0), None, &mut g, &mut again);
        }
        assert!(kept().1 <= Fits::MOST);
    }

    #[test]
    fn the_focus_ring_is_drawn_on_the_named_element() {
        let ui = |ring: bool| {
            let root = row().child(row().w(50.0).h(20.0).id(1)).child(row().w(50.0).h(20.0).radius(4.0).id(2));
            if ring { root.ring(2, rgb(0x00ff00)) } else { root }
        };
        let mut g = glyphs();
        let (mut plain, mut ringed) = (Vec::new(), Vec::new());
        render(&ui(false), (200.0, 20.0), None, &mut g, &mut plain);
        render(&ui(true), (200.0, 20.0), None, &mut g, &mut ringed);
        assert_eq!(ringed.len(), plain.len() + 1);
        let q = ringed.last().unwrap();
        assert_eq!((q.pos, q.size, q.color, q.kind), ([50.0, 0.0], [50.0, 20.0], rgb(0x00ff00), KIND_ROUNDED_STROKE));
    }

    #[test]
    fn nested_hit_prefers_the_inner_element() {
        let ui = row().child(row().w(200.0).h(30.0).id(1).child(spacer()).child(El::default().w(20.0).h(20.0).id(2)));
        let mut out = Vec::new();
        let f = render(&ui, (400.0, 30.0), None, &mut glyphs(), &mut out);
        assert_eq!(f.hit(190.0, 15.0), Some(2));
        assert_eq!(f.hit(50.0, 15.0), Some(1));
    }

    #[test]
    fn hover_changes_background_and_text_is_measured() {
        let ui = row().child(row().pad(10.0, 4.0).id(1).bg(rgb(0x111111)).hover_bg(rgb(0xff0000)).child(text("Hello", 13.0, rgb(0xffffff))));
        let mut g = glyphs();
        let (mut cold, mut hot) = (Vec::new(), Vec::new());
        let f = render(&ui, (300.0, 40.0), None, &mut g, &mut cold);
        render(&ui, (300.0, 40.0), Some((5.0, 20.0)), &mut g, &mut hot);
        assert_eq!(cold[0].color, rgb(0x111111));
        assert_eq!(hot[0].color, rgb(0xff0000));
        let r = f.rect(1).unwrap();
        assert!(r.w > 20.0 + 20.0, "button is wider than its padding: {r:?}");
        assert!(cold.len() > 1, "text produced glyph quads");
    }
}
