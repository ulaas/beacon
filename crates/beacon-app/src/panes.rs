//! The split-pane tree of one tab: a binary tree whose leaves are panes
//! and whose inner nodes divide their area in two. Generic over what a
//! pane holds so the tree logic can be tested without real terminals.

use beacon_ui::Rect;

pub type PaneId = u64;

/// How a split arranges its two halves.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Dir {
    /// Side by side: the new pane goes to the right.
    Right,
    /// Stacked: the new pane goes below.
    Down,
}

/// A direction to move focus in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Move {
    Left,
    Right,
    Up,
    Down,
}

/// Smallest and largest share of a split that one side may take.
const MIN_RATIO: f32 = 0.1;

enum Node<T> {
    Leaf { id: PaneId, rect: Rect, item: T },
    Split { id: u64, dir: Dir, ratio: f32, area: Rect, divider: Rect, a: Box<Node<T>>, b: Box<Node<T>> },
}

/// A divider between two panes, as laid out in the last [`Tree::layout`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Divider {
    pub id: u64,
    pub dir: Dir,
    pub rect: Rect,
}

/// The arrangement of a tree without its contents, for saving and
/// restoring: each leaf carries a label chosen by the caller.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Shape {
    Leaf(u64),
    Split { dir: Dir, ratio: f32, a: Box<Shape>, b: Box<Shape> },
}

pub struct Tree<T> {
    root: Option<Node<T>>,
    next_split: u64,
}

impl<T> Node<T> {
    fn layout(&mut self, rect: Rect, gap: f32) {
        match self {
            Node::Leaf { rect: r, .. } => *r = rect,
            Node::Split { dir, ratio, area, divider, a, b, .. } => {
                *area = rect;
                match dir {
                    Dir::Right => {
                        let first = ((rect.w - gap) * *ratio).round().max(0.0);
                        *divider = Rect { x: rect.x + first, y: rect.y, w: gap, h: rect.h };
                        a.layout(Rect { w: first, ..rect }, gap);
                        b.layout(Rect { x: rect.x + first + gap, w: (rect.w - first - gap).max(0.0), ..rect }, gap);
                    }
                    Dir::Down => {
                        let first = ((rect.h - gap) * *ratio).round().max(0.0);
                        *divider = Rect { x: rect.x, y: rect.y + first, w: rect.w, h: gap };
                        a.layout(Rect { h: first, ..rect }, gap);
                        b.layout(Rect { y: rect.y + first + gap, h: (rect.h - first - gap).max(0.0), ..rect }, gap);
                    }
                }
            }
        }
    }

    // Common input and layout queries should not allocate a list of all panes.
    fn find(&self, test: &impl Fn(PaneId, Rect) -> bool) -> Option<(PaneId, Rect, &T)> {
        match self {
            Node::Leaf { id, rect, item } => test(*id, *rect).then_some((*id, *rect, item)),
            Node::Split { a, b, .. } => a.find(test).or_else(|| b.find(test)),
        }
    }

    fn get_mut(&mut self, target: PaneId) -> Option<&mut T> {
        match self {
            Node::Leaf { id, item, .. } => (*id == target).then_some(item),
            Node::Split { a, b, .. } => a.get_mut(target).or_else(|| b.get_mut(target)),
        }
    }

    fn find_mut(&mut self, test: &impl Fn(&T) -> bool) -> Option<&mut T> {
        match self {
            Node::Leaf { item, .. } => test(item).then_some(item),
            Node::Split { a, b, .. } => a.find_mut(test).or_else(|| b.find_mut(test)),
        }
    }

    fn fold<R>(&self, map: &impl Fn(&T) -> R, join: &impl Fn(R, R) -> R) -> R {
        match self {
            Node::Leaf { item, .. } => map(item),
            Node::Split { a, b, .. } => join(a.fold(map, join), b.fold(map, join)),
        }
    }

    fn leaves<'a>(&'a self, out: &mut Vec<(PaneId, Rect, &'a T)>) {
        match self {
            Node::Leaf { id, rect, item } => out.push((*id, *rect, item)),
            Node::Split { a, b, .. } => {
                a.leaves(out);
                b.leaves(out);
            }
        }
    }

    fn leaves_mut<'a>(&'a mut self, out: &mut Vec<(PaneId, Rect, &'a mut T)>) {
        match self {
            Node::Leaf { id, rect, item } => out.push((*id, *rect, item)),
            Node::Split { a, b, .. } => {
                a.leaves_mut(out);
                b.leaves_mut(out);
            }
        }
    }

    fn dividers(&self, out: &mut Vec<Divider>) {
        if let Node::Split { id, dir, divider, a, b, .. } = self {
            out.push(Divider { id: *id, dir: *dir, rect: *divider });
            a.dividers(out);
            b.dividers(out);
        }
    }

    /// Replace leaf `target` with a split holding it and a new leaf.
    /// Gives `item` back if the target does not exist.
    fn split(self, target: PaneId, dir: Dir, split_id: u64, new_id: PaneId, item: T) -> (Self, Option<T>) {
        match self {
            Node::Leaf { id, rect, item: old } if id == target => {
                let a = Box::new(Node::Leaf { id, rect, item: old });
                let b = Box::new(Node::Leaf { id: new_id, rect: Rect::default(), item });
                (Node::Split { id: split_id, dir, ratio: 0.5, area: rect, divider: Rect::default(), a, b }, None)
            }
            leaf @ Node::Leaf { .. } => (leaf, Some(item)),
            Node::Split { id, dir: d, ratio, area, divider, a, b } => {
                let (a, item) = a.split(target, dir, split_id, new_id, item);
                let (b, item) = match item {
                    Some(item) => b.split(target, dir, split_id, new_id, item),
                    None => (*b, None),
                };
                (Node::Split { id, dir: d, ratio, area, divider, a: Box::new(a), b: Box::new(b) }, item)
            }
        }
    }

    /// Remove leaf `target`; its sibling takes over the parent's area.
    fn remove(self, target: PaneId) -> (Option<Self>, Option<T>) {
        match self {
            Node::Leaf { id, item, .. } if id == target => (None, Some(item)),
            leaf @ Node::Leaf { .. } => (Some(leaf), None),
            Node::Split { id, dir, ratio, area, divider, a, b } => {
                let (a, removed) = a.remove(target);
                let Some(a) = a else { return (Some(*b), removed) };
                if removed.is_some() {
                    return (Some(Node::Split { id, dir, ratio, area, divider, a: Box::new(a), b }), removed);
                }
                let (b, removed) = b.remove(target);
                match b {
                    Some(b) => (Some(Node::Split { id, dir, ratio, area, divider, a: Box::new(a), b: Box::new(b) }), removed),
                    None => (Some(a), removed),
                }
            }
        }
    }

    fn shape(&self, label: &impl Fn(PaneId, &T) -> Option<u64>) -> Option<Shape> {
        match self {
            Node::Leaf { id, item, .. } => label(*id, item).map(Shape::Leaf),
            Node::Split { dir, ratio, a, b, .. } => match (a.shape(label), b.shape(label)) {
                (Some(a), Some(b)) => Some(Shape::Split { dir: *dir, ratio: *ratio, a: Box::new(a), b: Box::new(b) }),
                (one, other) => one.or(other),
            },
        }
    }

    fn from_shape(shape: &Shape, next_split: &mut u64, make: &mut impl FnMut(u64) -> Option<(PaneId, T)>) -> Option<Self> {
        match shape {
            Shape::Leaf(label) => make(*label).map(|(id, item)| Node::Leaf { id, rect: Rect::default(), item }),
            Shape::Split { dir, ratio, a, b } => match (Self::from_shape(a, next_split, make), Self::from_shape(b, next_split, make)) {
                (Some(a), Some(b)) => {
                    *next_split += 1;
                    Some(Node::Split { id: *next_split, dir: *dir, ratio: ratio.clamp(MIN_RATIO, 1.0 - MIN_RATIO), area: Rect::default(), divider: Rect::default(), a: Box::new(a), b: Box::new(b) })
                }
                (one, other) => one.or(other),
            },
        }
    }

    fn set_rect(&mut self, target: PaneId, to: Rect) {
        match self {
            Node::Leaf { id, rect, .. } if *id == target => *rect = to,
            Node::Leaf { .. } => {}
            Node::Split { a, b, .. } => {
                a.set_rect(target, to);
                b.set_rect(target, to);
            }
        }
    }

    fn set_ratio(&mut self, split: u64, x: f32, y: f32) -> bool {
        match self {
            Node::Leaf { .. } => false,
            Node::Split { id, dir, ratio, area, a, b, .. } => {
                if *id == split {
                    let share = match dir {
                        Dir::Right => (x - area.x) / area.w.max(1.0),
                        Dir::Down => (y - area.y) / area.h.max(1.0),
                    };
                    *ratio = share.clamp(MIN_RATIO, 1.0 - MIN_RATIO);
                    true
                } else {
                    a.set_ratio(split, x, y) || b.set_ratio(split, x, y)
                }
            }
        }
    }
}

impl<T> Tree<T> {
    pub fn new(id: PaneId, item: T) -> Self {
        Tree { root: Some(Node::Leaf { id, rect: Rect::default(), item }), next_split: 1 }
    }

    pub fn is_empty(&self) -> bool {
        self.root.is_none()
    }

    /// Assign every pane its rectangle inside `rect`, with `gap` pixels
    /// between neighbours.
    pub fn layout(&mut self, rect: Rect, gap: f32) {
        if let Some(root) = &mut self.root {
            root.layout(rect, gap);
        }
    }

    /// Panes in reading order with their rectangles from the last layout.
    /// The arrangement, with each pane labelled by `label`. Panes it
    /// gives no label for are left out and their neighbours close up.
    pub fn shape(&self, label: impl Fn(PaneId, &T) -> Option<u64>) -> Option<Shape> {
        self.root.as_ref()?.shape(&label)
    }

    /// Rebuild a tree from a saved arrangement. `make` turns a leaf's
    /// label into a pane, or None to leave that leaf out. None if no
    /// leaf could be made.
    pub fn from_shape(shape: &Shape, mut make: impl FnMut(u64) -> Option<(PaneId, T)>) -> Option<Self> {
        let mut next_split = 0;
        let root = Node::from_shape(shape, &mut next_split, &mut make)?;
        Some(Tree { root: Some(root), next_split: next_split + 1 })
    }

    /// Give the whole of `rect` to pane `id`; every other pane and all
    /// dividers get an empty rectangle until the next [`Tree::layout`].
    pub fn layout_only(&mut self, id: PaneId, rect: Rect) {
        if let Some(root) = &mut self.root {
            root.layout(Rect::default(), 0.0);
            root.set_rect(id, rect);
        }
    }

    pub fn leaves(&self) -> Vec<(PaneId, Rect, &T)> {
        let mut out = Vec::new();
        if let Some(root) = &self.root {
            root.leaves(&mut out);
        }
        out
    }

    pub fn leaves_mut(&mut self) -> Vec<(PaneId, Rect, &mut T)> {
        let mut out = Vec::new();
        if let Some(root) = &mut self.root {
            root.leaves_mut(&mut out);
        }
        out
    }

    pub fn len(&self) -> usize {
        self.root.as_ref().map_or(0, |root| root.fold(&|_| 1, &std::ops::Add::add))
    }

    pub fn maximum<R: Ord>(&self, map: impl Fn(&T) -> R) -> Option<R> {
        self.root.as_ref().map(|root| root.fold(&map, &std::cmp::max))
    }

    pub fn get(&self, id: PaneId) -> Option<&T> {
        self.root.as_ref()?.find(&|i, _| i == id).map(|(.., item)| item)
    }

    pub fn get_mut(&mut self, id: PaneId) -> Option<&mut T> {
        self.root.as_mut()?.get_mut(id)
    }

    /// The first pane `test` holds for.
    pub fn find_mut(&mut self, test: impl Fn(&T) -> bool) -> Option<&mut T> {
        self.root.as_mut()?.find_mut(&test)
    }

    pub fn rect_of(&self, id: PaneId) -> Option<Rect> {
        self.root.as_ref()?.find(&|i, _| i == id).map(|(_, rect, _)| rect)
    }

    pub fn first(&self) -> Option<PaneId> {
        self.root.as_ref()?.find(&|_, _| true).map(|(id, ..)| id)
    }

    pub fn dividers(&self) -> Vec<Divider> {
        let mut out = Vec::new();
        if let Some(root) = &self.root {
            root.dividers(&mut out);
        }
        out.retain(|d| d.rect.w > 0.0 && d.rect.h > 0.0);
        out
    }

    /// Split pane `target`, putting a new pane `new_id` beside or below
    /// it. Gives `item` back if `target` does not exist.
    pub fn split(&mut self, target: PaneId, dir: Dir, new_id: PaneId, item: T) -> Result<(), T> {
        let Some(root) = self.root.take() else { return Err(item) };
        let (root, rejected) = root.split(target, dir, self.next_split, new_id, item);
        self.root = Some(root);
        self.next_split += 1;
        rejected.map_or(Ok(()), Err)
    }

    /// Remove a pane and return what it held.
    pub fn remove(&mut self, id: PaneId) -> Option<T> {
        let (root, removed) = self.root.take()?.remove(id);
        self.root = root;
        removed
    }

    /// The pane containing a point.
    pub fn pane_at(&self, x: f32, y: f32) -> Option<PaneId> {
        self.root.as_ref()?.find(&|_, r| r.contains(x, y)).map(|(id, ..)| id)
    }

    /// The divider within `slop` pixels of a point.
    pub fn divider_at(&self, x: f32, y: f32, slop: f32) -> Option<Divider> {
        self.dividers().into_iter().find(|d| Rect { x: d.rect.x - slop, y: d.rect.y - slop, w: d.rect.w + 2.0 * slop, h: d.rect.h + 2.0 * slop }.contains(x, y))
    }

    /// Move a divider so it passes through the point.
    pub fn drag_divider(&mut self, split: u64, x: f32, y: f32) {
        if let Some(root) = &mut self.root {
            root.set_ratio(split, x, y);
        }
    }

    /// The nearest pane in a direction from pane `from`, preferring one
    /// that lines up with it.
    pub fn neighbor(&self, from: PaneId, towards: Move) -> Option<PaneId> {
        let cur = self.rect_of(from)?;
        let (cx, cy) = (cur.x + cur.w / 2.0, cur.y + cur.h / 2.0);
        self.leaves()
            .into_iter()
            .filter(|(id, ..)| *id != from)
            .filter_map(|(id, r, _)| {
                // Distance along the direction, and how far off-axis the candidate is.
                let (ahead, off) = match towards {
                    Move::Left => (cur.x - (r.x + r.w), axis_gap(cy, r.y, r.h)),
                    Move::Right => (r.x - (cur.x + cur.w), axis_gap(cy, r.y, r.h)),
                    Move::Up => (cur.y - (r.y + r.h), axis_gap(cx, r.x, r.w)),
                    Move::Down => (r.y - (cur.y + cur.h), axis_gap(cx, r.x, r.w)),
                };
                (ahead >= -0.5).then_some((id, ahead + off * 4.0))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(id, _)| id)
    }
}

/// How far `at` lies outside the span starting at `start` with length `len`.
fn axis_gap(at: f32, start: f32, len: f32) -> f32 {
    if at < start {
        start - at
    } else if at > start + len {
        at - (start + len)
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: Rect = Rect { x: 0.0, y: 0.0, w: 801.0, h: 601.0 };

    /// 1 | 2
    ///   | -
    ///   | 3
    fn three() -> Tree<&'static str> {
        let mut t = Tree::new(1, "one");
        t.split(1, Dir::Right, 2, "two").unwrap();
        t.split(2, Dir::Down, 3, "three").unwrap();
        t.layout(AREA, 1.0);
        t
    }

    #[test]
    fn splitting_divides_the_area_with_a_gap() {
        let t = three();
        assert_eq!(t.rect_of(1), Some(Rect { x: 0.0, y: 0.0, w: 400.0, h: 601.0 }));
        assert_eq!(t.rect_of(2), Some(Rect { x: 401.0, y: 0.0, w: 400.0, h: 300.0 }));
        assert_eq!(t.rect_of(3), Some(Rect { x: 401.0, y: 301.0, w: 400.0, h: 300.0 }));
        assert_eq!(t.leaves().iter().map(|l| l.0).collect::<Vec<_>>(), [1, 2, 3]);
        assert_eq!(t.dividers().len(), 2);
    }

    #[test]
    fn splitting_a_missing_pane_returns_the_item() {
        let mut t = three();
        assert_eq!(t.split(99, Dir::Right, 4, "four"), Err("four"));
        assert_eq!(t.len(), 3);
    }

    #[test]
    fn removing_a_pane_gives_its_space_to_the_sibling() {
        let mut t = three();
        assert_eq!(t.remove(2), Some("two"));
        t.layout(AREA, 1.0);
        assert_eq!(t.rect_of(3), Some(Rect { x: 401.0, y: 0.0, w: 400.0, h: 601.0 }));
        assert_eq!(t.remove(1), Some("one"));
        t.layout(AREA, 1.0);
        assert_eq!(t.rect_of(3), Some(AREA));
        assert_eq!(t.remove(3), Some("three"));
        assert!(t.is_empty());
        assert_eq!(t.remove(3), None);
    }

    #[test]
    fn points_map_to_panes_and_dividers() {
        let t = three();
        assert_eq!(t.pane_at(10.0, 10.0), Some(1));
        assert_eq!(t.pane_at(700.0, 500.0), Some(3));
        assert_eq!(t.pane_at(400.5, 10.0), None, "the gap belongs to no pane");
        assert_eq!(t.divider_at(402.0, 100.0, 4.0).map(|d| d.dir), Some(Dir::Right));
        assert_eq!(t.divider_at(600.0, 298.0, 4.0).map(|d| d.dir), Some(Dir::Down));
        assert_eq!(t.divider_at(200.0, 300.0, 4.0), None);
    }

    #[test]
    fn focus_moves_to_the_pane_in_that_direction() {
        let t = three();
        assert_eq!(t.neighbor(1, Move::Right), Some(2), "prefers the pane level with the top half");
        assert_eq!(t.neighbor(2, Move::Down), Some(3));
        assert_eq!(t.neighbor(3, Move::Up), Some(2));
        assert_eq!(t.neighbor(3, Move::Left), Some(1));
        assert_eq!(t.neighbor(1, Move::Left), None);
        assert_eq!(t.neighbor(2, Move::Up), None);
    }

    #[test]
    fn dragging_a_divider_changes_the_ratio_within_limits() {
        let mut t = three();
        let d = t.divider_at(400.5, 100.0, 2.0).unwrap();
        t.drag_divider(d.id, 200.0, 0.0);
        t.layout(AREA, 1.0);
        assert_eq!(t.rect_of(1).unwrap().w, 200.0);
        t.drag_divider(d.id, 5.0, 0.0);
        t.layout(AREA, 1.0);
        assert_eq!(t.rect_of(1).unwrap().w, 80.0, "a pane keeps at least a tenth");
    }

    #[test]
    fn zooming_gives_one_pane_everything_until_the_next_layout() {
        let area = Rect { x: 0.0, y: 0.0, w: 100.0, h: 50.0 };
        let mut t = Tree::new(1, ());
        t.split(1, Dir::Right, 2, ()).unwrap();
        t.layout(area, 2.0);
        t.layout_only(2, area);
        assert_eq!(t.rect_of(2), Some(area));
        assert_eq!(t.rect_of(1), Some(Rect::default()));
        assert!(t.dividers().is_empty());
        assert_eq!(t.pane_at(10.0, 10.0), Some(2));
        t.layout(area, 2.0);
        assert_eq!(t.pane_at(10.0, 10.0), Some(1));
        assert_eq!(t.dividers().len(), 1);
    }

    #[test]
    fn a_shape_round_trips_and_drops_missing_panes() {
        let area = Rect { x: 0.0, y: 0.0, w: 100.0, h: 50.0 };
        let mut t = Tree::new(1, "a");
        t.split(1, Dir::Right, 2, "b").unwrap();
        t.split(2, Dir::Down, 3, "c").unwrap();
        let shape = t.shape(|id, _| Some(id * 10)).unwrap();
        assert_eq!(serde_json::from_str::<Shape>(&serde_json::to_string(&shape).unwrap()).unwrap(), shape);

        let mut all = Tree::from_shape(&shape, |label| Some((label / 10, label))).unwrap();
        all.layout(area, 2.0);
        assert_eq!(all.leaves().iter().map(|(id, _, item)| (*id, **item)).collect::<Vec<_>>(), vec![(1, 10), (2, 20), (3, 30)]);
        assert_eq!(all.neighbor(1, Move::Right), Some(2));
        assert_eq!(all.dividers().len(), 2);

        // Pane 20 is gone: its sibling takes its place.
        let some = Tree::from_shape(&shape, |label| (label != 20).then_some((label / 10, label))).unwrap();
        assert_eq!(some.leaves().iter().map(|(id, ..)| *id).collect::<Vec<_>>(), vec![1, 3]);
        assert_eq!(some.dividers().len(), 0, "not laid out yet");
        assert!(Tree::<u64>::from_shape(&shape, |_| None).is_none());
        // Leaves without a label are left out of the saved shape.
        assert_eq!(t.shape(|id, _| (id == 3).then_some(7)), Some(Shape::Leaf(7)));
    }
}
