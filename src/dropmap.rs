//! The map a workspace's box opens into while a session is dragged over it in the rail:
//! its panes as they will be once that session has left its place, in cells, and which
//! half of which pane the pointer picks. The rail's version of the popup's drop map
//! (logic.js: withoutWindow, layoutTree, dropHit). Works in the map's own cells, from
//! (0, 0); the rail puts it on screen.

use crate::proto::Side;
use ratatui::layout::Rect;
use serde_json::Value;

/// The least room a pane gets on the map: enough to aim at each of its sides.
const MIN_W: u16 = 5;
const MIN_H: u16 = 3;

/// How a workspace is split: a pane (its kitty window), or two parts side by side
/// (`across`) or stacked, the first with `share` of the room.
#[derive(Clone, Debug, PartialEq)]
pub enum Node {
    Pane(u64),
    Split { across: bool, share: f64, one: Box<Node>, two: Box<Node> },
}

impl Node {
    /// kitty's splits tree as the deck's kitten sends it ({ h, bias, one, two }).
    pub fn from_kitty(v: &Value) -> Option<Node> {
        if let Some(w) = v.as_u64() {
            return Some(Node::Pane(w));
        }
        let (one, two) = (v.get("one").and_then(Node::from_kitty), v.get("two").and_then(Node::from_kitty));
        let share = v["bias"].as_f64().filter(|b| *b > 0.0 && *b < 1.0).unwrap_or(0.5);
        Node::join(v["h"].as_bool().unwrap_or(true), share, one, two)
    }

    /// A column per pane: a workspace whose splits aren't known (zoomed, say).
    pub fn columns(windows: &[u64]) -> Option<Node> {
        let (first, rest) = windows.split_first()?;
        Node::join(true, 1.0 / windows.len() as f64, Some(Node::Pane(*first)), Node::columns(rest))
    }

    fn join(across: bool, share: f64, one: Option<Node>, two: Option<Node>) -> Option<Node> {
        match (one, two) {
            (Some(one), Some(two)) => Some(Node::Split { across, share, one: Box::new(one), two: Box::new(two) }),
            (one, two) => one.or(two),
        }
    }

    /// With a pane taken out: as in kitty, what was split with it takes its room.
    pub fn without(self, window: u64) -> Option<Node> {
        match self {
            Node::Pane(w) => (w != window).then_some(self),
            Node::Split { across, share, one, two } => Node::join(across, share, one.without(window), two.without(window)),
        }
    }

    pub fn windows(&self) -> Vec<u64> {
        match self {
            Node::Pane(w) => vec![*w],
            Node::Split { one, two, .. } => [one.windows(), two.windows()].concat(),
        }
    }

    /// How many panes sit in a row across it (or, not `across`, in a column down it).
    fn span(&self, across: bool) -> u16 {
        match self {
            Node::Pane(_) => 1,
            Node::Split { across: a, one, two, .. } if *a == across => one.span(across) + two.span(across),
            Node::Split { one, two, .. } => one.span(across).max(two.span(across)),
        }
    }

    /// The rows it takes for every pane to be tall enough to aim at, lines between included.
    pub fn least_height(&self) -> u16 {
        self.span(false) * (MIN_H + 1) - 1
    }
}

/// A line between two panes: from (x, y), `len` cells down (`upright`) or across.
#[derive(Clone, Debug, PartialEq)]
pub struct Divider {
    pub x: u16,
    pub y: u16,
    pub len: u16,
    pub upright: bool,
}

/// A workspace's panes laid out in `width` × `height` cells, a line between neighbours.
#[derive(Clone, Debug, PartialEq)]
pub struct Map {
    pub width: u16,
    pub height: u16,
    pub panes: Vec<(u64, Rect)>,
    pub dividers: Vec<Divider>,
}

impl Map {
    pub fn new(node: &Node, width: u16, height: u16) -> Map {
        let mut map = Map { width, height, panes: vec![], dividers: vec![] };
        map.place(node, Rect::new(0, 0, width, height));
        map
    }

    fn place(&mut self, node: &Node, area: Rect) {
        let (across, share, one, two) = match node {
            Node::Pane(w) => return self.panes.push((*w, area)),
            Node::Split { across, share, one, two } => (*across, *share, one, two),
        };
        let (room, least) = if across { (area.width, MIN_W) } else { (area.height, MIN_H) };
        let room = room.saturating_sub(1);
        // As in the deck, but no pane too small to aim at while there is room for all.
        let (n1, n2) = (one.span(across), two.span(across));
        let (least1, least2) = (n1 * (least + 1) - 1, n2 * (least + 1) - 1);
        let first = if least1 + least2 <= room {
            ((f64::from(room) * share).round() as u16).clamp(least1, room - least2)
        } else {
            room * n1 / (n1 + n2)
        };
        let (a, b, line) = if across {
            (
                Rect { width: first, ..area },
                Rect { x: area.x + first + 1, width: room - first, ..area },
                Divider { x: area.x + first, y: area.y, len: area.height, upright: true },
            )
        } else {
            (
                Rect { height: first, ..area },
                Rect { y: area.y + first + 1, height: room - first, ..area },
                Divider { x: area.x, y: area.y + first, len: area.width, upright: false },
            )
        };
        self.dividers.push(line);
        self.place(one, a);
        self.place(two, b);
    }

    /// What a drop at cell (x, y) picks: a pane and the side of it nearest the pointer. On
    /// a line, or off the map, the nearest pane.
    pub fn hit(&self, x: i32, y: i32) -> Option<(u64, Side)> {
        let off = |v: i32, from: u16, len: u16| (i32::from(from) - v).max(v - i32::from(from + len) + 1).max(0);
        let (window, r) = self.panes.iter().min_by_key(|(_, r)| off(x, r.x, r.width) + off(y, r.y, r.height))?;
        // Where in the pane, 0 to 1, by the middle of the cell.
        let part = |v: i32, from: u16, len: u16| ((f64::from(v - i32::from(from)) + 0.5) / f64::from(len.max(1))).clamp(0.0, 1.0);
        let (u, v) = (part(x, r.x, r.width), part(y, r.y, r.height));
        let sides = [(Side::Left, u), (Side::Right, 1.0 - u), (Side::Top, v), (Side::Bottom, 1.0 - v)];
        let (side, _) = sides.into_iter().min_by(|a, b| a.1.total_cmp(&b.1))?;
        Some((*window, side))
    }
}

/// A pane cut in two for a drop on `side` of it: the half the dropped session takes, and
/// the half the pane keeps.
pub fn halves(r: Rect, side: Side) -> (Rect, Rect) {
    let (w, h) = (r.width / 2, r.height / 2);
    let (left, right) = (Rect { width: w, ..r }, Rect { x: r.x + w, width: r.width - w, ..r });
    let (top, bottom) = (Rect { height: h, ..r }, Rect { y: r.y + h, height: r.height - h, ..r });
    match side {
        Side::Left => (left, right),
        Side::Right => (right, left),
        Side::Top => (top, bottom),
        Side::Bottom => (bottom, top),
    }
}

/// The box-drawing lines of a map: for each cell its dividers reach (the frame around it
/// at -1 and at `width`/`height` too, where they end on it), the character that joins them.
pub fn lines(map: &Map) -> Vec<(i32, i32, &'static str)> {
    const UP: u8 = 1;
    const DOWN: u8 = 2;
    const RIGHT: u8 = 4;
    const LEFT: u8 = 8;
    let mut cells = std::collections::BTreeMap::<(i32, i32), u8>::new();
    for d in &map.dividers {
        let (x, y, len) = (i32::from(d.x), i32::from(d.y), i32::from(d.len));
        for i in -1..=len {
            let (at, back, on) = if d.upright { ((x, y + i), UP, DOWN) } else { ((x + i, y), LEFT, RIGHT) };
            *cells.entry(at).or_default() |= if i < 0 { on } else if i == len { back } else { back | on };
        }
    }
    let (w, h) = (i32::from(map.width), i32::from(map.height));
    cells
        .into_iter()
        .map(|((x, y), mut arms)| {
            if x == -1 || x == w {
                arms |= UP | DOWN;
            }
            if y == -1 || y == h {
                arms |= LEFT | RIGHT;
            }
            let joined = match (arms & UP > 0, arms & DOWN > 0, arms & LEFT > 0, arms & RIGHT > 0) {
                (true, true, true, true) => "┼",
                (true, true, true, false) => "┤",
                (true, true, false, true) => "├",
                (true, false, true, true) => "┴",
                (false, true, true, true) => "┬",
                (_, _, false, false) => "│",
                _ => "─",
            };
            (x, y, joined)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// 1 | (2 over 3)
    fn tree() -> Node {
        Node::from_kitty(&json!({ "h": true, "bias": 0.5, "one": 1, "two": { "h": false, "bias": 0.5, "one": 2, "two": 3 } })).unwrap()
    }

    #[test]
    fn a_workspace_is_laid_out_as_it_is_split() {
        let m = Map::new(&tree(), 21, 9);
        assert_eq!(m.panes, vec![(1, Rect::new(0, 0, 10, 9)), (2, Rect::new(11, 0, 10, 4)), (3, Rect::new(11, 5, 10, 4))]);
        assert_eq!(tree().least_height(), 7);
        // A sliver in the deck is still wide enough to aim at.
        let sliver = Node::from_kitty(&json!({ "h": true, "bias": 0.02, "one": 1, "two": 2 })).unwrap();
        assert_eq!(Map::new(&sliver, 21, 7).panes[0].1.width, MIN_W);
        // More panes than there is room for: shared out evenly, none lost, nothing breaks.
        for w in 0..20 {
            let m = Map::new(&Node::columns(&[1, 2, 3, 4, 5]).unwrap(), w, 3);
            assert_eq!(m.panes.len(), 5);
            m.hit(3, 1).unwrap();
        }
    }

    #[test]
    fn the_dragged_pane_leaves_its_room_to_its_neighbour() {
        assert_eq!(tree().without(3).unwrap().windows(), vec![1, 2]);
        let m = Map::new(&tree().without(1).unwrap(), 21, 9);
        assert_eq!(m.panes, vec![(2, Rect::new(0, 0, 21, 4)), (3, Rect::new(0, 5, 21, 4))]);
        assert_eq!(Node::Pane(1).without(1), None, "alone in its workspace: nothing left to aim at");
        assert_eq!(tree().without(9), Some(tree()));
    }

    #[test]
    fn columns_share_the_room() {
        let m = Map::new(&Node::columns(&[1, 2, 3]).unwrap(), 23, 5);
        assert_eq!(m.panes.iter().map(|(_, r)| r.width).collect::<Vec<_>>(), vec![7, 7, 7]);
        assert_eq!(Node::columns(&[]), None);
    }

    #[test]
    fn the_pointer_picks_the_nearest_side() {
        let m = Map::new(&tree(), 21, 9);
        assert_eq!(m.hit(0, 4), Some((1, Side::Left)));
        assert_eq!(m.hit(9, 4), Some((1, Side::Right)));
        assert_eq!(m.hit(5, 0), Some((1, Side::Top)));
        assert_eq!(m.hit(5, 8), Some((1, Side::Bottom)));
        assert_eq!(m.hit(16, 0), Some((2, Side::Top)));
        assert_eq!(m.hit(16, 8), Some((3, Side::Bottom)));
        // On a line, or on the box's edge: the pane beside it.
        assert_eq!(m.hit(-1, 4), Some((1, Side::Left)));
        assert_eq!(m.hit(16, -1), Some((2, Side::Top)));
        assert_eq!(m.hit(21, 7), Some((3, Side::Right)));
    }

    #[test]
    fn a_drop_takes_half_the_pane() {
        let r = Rect::new(2, 1, 9, 5);
        for side in [Side::Left, Side::Right, Side::Top, Side::Bottom] {
            let (takes, keeps) = halves(r, side);
            assert_eq!(takes.area() + keeps.area(), r.area(), "{side:?}");
            assert_eq!(takes.union(keeps), r);
        }
        assert_eq!(halves(r, Side::Left).0, Rect::new(2, 1, 4, 5));
        assert_eq!(halves(r, Side::Bottom).0, Rect::new(2, 3, 9, 3));
    }

    #[test]
    fn lines_join_each_other_and_the_box() {
        let l = lines(&Map::new(&tree(), 21, 9));
        let at = |x: i32, y: i32| l.iter().find(|c| (c.0, c.1) == (x, y)).map(|c| c.2);
        assert_eq!((at(10, -1), at(10, 9)), (Some("┬"), Some("┴")), "the box's top and bottom edges");
        assert_eq!((at(10, 0), at(10, 4), at(15, 4), at(21, 4)), (Some("│"), Some("├"), Some("─"), Some("┤")));
        assert_eq!(at(3, 4), None);
    }
}
