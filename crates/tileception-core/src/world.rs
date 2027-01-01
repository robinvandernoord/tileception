//! One world per display: the tree plus the camera, focus, history and saved
//! views. Everything here is deterministic; the caller passes the time in.

use std::collections::HashMap;

use crate::geom::{Point, Rect, Xform};
use crate::layout::Layout;
use crate::tree::{Axis, Node, NodeId, Side, Tree, WindowId};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Dir {
    Left,
    Right,
    Up,
    Down,
}

impl Dir {
    fn axis(self) -> Axis {
        match self {
            Dir::Left | Dir::Right => Axis::Horizontal,
            Dir::Up | Dir::Down => Axis::Vertical,
        }
    }

    fn forward(self) -> bool {
        matches!(self, Dir::Right | Dir::Down)
    }
}

#[derive(Debug, Clone)]
pub struct Settings {
    /// Pixels between windows and around the framed space.
    pub gap: f64,
    /// Seconds a camera move takes.
    pub animation: f64,
    pub share_removed_space: bool,
    /// Height in pixels of the strip of tabs above a tile with several windows.
    pub tab_height: f64,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { gap: 12.0, animation: 0.28, share_removed_space: true, tab_height: 28.0 }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placement {
    /// Dock beside the focused tile.
    Dock,
    /// Float above the layout.
    Float,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowRole {
    Tiled,
    Floating,
}

/// Where a shown window goes on screen.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowPlacement {
    pub window: WindowId,
    pub leaf: NodeId,
    pub rect: Rect,
    pub role: WindowRole,
}

/// What happens when a dragged window is let go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropTarget {
    /// Dock beside a node, on one side.
    Edge(NodeId, Side),
    /// Become a tab of a tile.
    Tab(NodeId),
    /// Float above the layout, where it was let go.
    Float,
    /// Pin to an edge of the screen.
    Pin(Side),
    /// Pin beside a pinned window, on this side of it along its edge.
    PinBeside(WindowId, Side),
}

/// The strip of tabs above a tile that holds several windows.
#[derive(Debug, Clone, PartialEq)]
pub struct TabStrip {
    pub tile: NodeId,
    pub rect: Rect,
    pub views: Vec<WindowId>,
    pub selected: usize,
}

/// Smallest width or height a floating window is resized to, in pixels.
const MIN_FLOAT: f64 = 48.0;

/// How far into a tile, as a fraction of its size, an edge drop reaches.
const EDGE_BAND: f64 = 0.25;
/// Pixels from the edge of the framed space that dock beside all of it.
const SCREEN_EDGE_BAND: f64 = 16.0;

/// Narrowest a pinned window's strip gets, in pixels.
const MIN_PIN: f64 = 160.0;
/// Share of the screen, across a pin's edge, that pins leave to the layout.
const LAYOUT_KEEPS: f64 = 0.35;

/// A window pinned to an edge of the screen. It fills a strip there that
/// the layout leaves free, so it stays on screen while the layout zooms
/// and pans in the rest. In the tree it is a floating window whose
/// rectangle the strip decides.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Pin {
    pub window: WindowId,
    pub side: Side,
    /// The strip's width (or height, at the top or bottom), in pixels.
    pub size: f64,
    /// Where it floated before it was pinned; `None` when it was tiled.
    pub float: Option<Rect>,
    /// Its strip's size on the other axis, kept for when it moves to an
    /// edge there: its height while it is pinned to the left or right.
    #[serde(default)]
    pub across: Option<f64>,
    /// Its part of the edge, against the other windows pinned there.
    #[serde(default = "whole_share")]
    pub share: f64,
    /// How it was shown when it was pinned, for Super+V to float it at
    /// that height (or, at the top or bottom, width).
    #[serde(default)]
    pub before: Option<Rect>,
}

fn whole_share() -> f64 {
    1.0
}

#[derive(Debug, Clone, Copy)]
struct Float {
    rect: Rect,
    /// False until the client has chosen its own size.
    sized: bool,
}

#[derive(Debug, Clone)]
struct SavedView {
    node: NodeId,
    windows: Vec<WindowId>,
}

/// Where a minimized window was, to put it back there.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Home {
    /// A tab of the tile holding these windows.
    Tab(Vec<WindowId>),
    /// On `side` of the node holding these windows, with this share of the split.
    Beside { windows: Vec<WindowId>, side: Side, share: f64 },
    /// Floating at this rectangle.
    Float(Rect),
    /// The only tiled window: it docks like a new one.
    Alone,
}

impl Home {
    /// The same place among other windows: those `remap` gives for its
    /// neighbours. Neighbours it does not know are left out.
    fn remapped(&self, remap: &HashMap<WindowId, WindowId>) -> Home {
        let map = |windows: &[WindowId]| windows.iter().filter_map(|window| remap.get(window).copied()).collect();
        match self {
            Home::Tab(windows) => Home::Tab(map(windows)),
            Home::Beside { windows, side, share } => Home::Beside { windows: map(windows), side: *side, share: *share },
            Home::Float(_) | Home::Alone => self.clone(),
        }
    }

    fn is_valid(&self) -> bool {
        match self {
            Home::Float(rect) => {
                [rect.x, rect.y, rect.w, rect.h].iter().all(|coordinate| coordinate.is_finite())
                    && rect.w > 0.0
                    && rect.h > 0.0
            }
            Home::Beside { share, .. } => share.is_finite(),
            Home::Tab(_) | Home::Alone => true,
        }
    }
}

#[derive(Debug, Clone)]
struct Minimized {
    window: WindowId,
    home: Home,
}

/// A minimized window and where it goes back to, for a later session.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SavedMinimized {
    pub window: WindowId,
    pub home: Home,
}

#[derive(Debug, Clone, Copy)]
struct Camera {
    from: Rect,
    target: Rect,
    start: f64,
    duration: f64,
    /// Held at this part of the move, 0 to 1, while fingers drive it.
    held: Option<f64>,
}

impl Camera {
    fn rect_at(&self, now: f64) -> Rect {
        if let Some(held) = self.held {
            // Fingers move the view directly, without easing.
            return self.from.zoom_lerp(&self.target, held);
        }
        let progress = self.progress(now);
        // Ease out cubic: quick to respond, gentle to land.
        let eased = 1.0 - (1.0 - progress).powi(3);
        self.from.zoom_lerp(&self.target, eased)
    }

    fn progress(&self, now: f64) -> f64 {
        if let Some(held) = self.held {
            return held;
        }
        if self.duration <= 0.0 { 1.0 } else { ((now - self.start) / self.duration).clamp(0.0, 1.0) }
    }
}

/// The desk as it was before Super+D cleared it: its layout, the windows
/// that clearing minimized, and focus.
#[derive(Debug, Clone)]
struct ClearedDesk {
    layout: LayoutSnapshot,
    windows: Vec<WindowId>,
    focus: Option<WindowId>,
    mru: Vec<WindowId>,
    /// Windows opened while the desk was clear that a later Super+D took
    /// away too, with where they floated, if they did. They come back
    /// beside the layout, like windows opened meanwhile.
    later: Vec<(WindowId, Option<Rect>)>,
}

/// Where navigation stood: what is framed, the history and focus. Taken
/// before a gesture navigates, to go back there if the gesture is cancelled.
#[derive(Debug, Clone)]
pub struct Navigation {
    framed: NodeId,
    overview: bool,
    history: Vec<NodeId>,
    history_index: usize,
    focus: Option<WindowId>,
}

#[derive(Debug, Clone)]
pub struct World {
    pub settings: Settings,
    tree: Tree,
    layout: Layout,
    framed: NodeId,
    overview: bool,
    history: Vec<NodeId>,
    history_index: usize,
    saved: [Option<SavedView>; 9],
    focus: Option<WindowId>,
    mru: Vec<WindowId>,
    camera: Camera,
    /// Floating windows, in screen pixels.
    floats: HashMap<WindowId, Float>,
    /// Where docked windows floated last, to float them there again.
    last_float: HashMap<WindowId, Rect>,
    /// Minimized windows, out of the tree, oldest first.
    minimized: Vec<Minimized>,
    /// Set while Super+D has cleared the desk.
    cleared: Option<ClearedDesk>,
    /// Windows pinned to the screen's edges, in order along each edge.
    /// Kept while minimized.
    pins: Vec<Pin>,
    /// The output area the framed space fills, in pixels.
    screen: Rect,
    /// Where floating windows may hang, when wider than `screen`: the whole
    /// screen when it is split into areas, so a float can reach over the
    /// area beside its own.
    float_room: Option<Rect>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct LayoutSnapshot {
    pub root: crate::tree::LayoutNode,
    pub floats: Vec<(WindowId, Rect)>,
    pub framed: Vec<WindowId>,
    pub saved: Vec<Vec<WindowId>>,
    /// Absent in layouts saved before windows could be pinned.
    #[serde(default)]
    pub pins: Vec<Pin>,
}

impl World {
    pub fn snapshot(&self) -> LayoutSnapshot {
        LayoutSnapshot {
            root: self.tree.snapshot(),
            floats: self.floats.iter().map(|(window_id, float)| (*window_id, float.rect)).collect(),
            framed: self.tree.windows_in(self.framed),
            saved: self
                .saved
                .iter()
                .map(|slot| slot.as_ref().map(|saved| saved.windows.clone()).unwrap_or_default())
                .collect(),
            pins: self.pins.clone(),
        }
    }

    pub fn restore_layout(&mut self, snapshot: &LayoutSnapshot, remap: &HashMap<WindowId, WindowId>, now: f64) -> bool {
        self.cleared = None;
        let Some(tree) = Tree::restore(&snapshot.root, remap) else { return false };
        if snapshot.floats.iter().any(|(_, rect)| {
            ![rect.x, rect.y, rect.w, rect.h].iter().all(|coordinate| coordinate.is_finite())
                || rect.w <= 0.0
                || rect.h <= 0.0
        }) {
            return false;
        }
        self.tree = tree;
        self.floats.clear();
        for (old, rect) in &snapshot.floats {
            if let Some(window_id) = remap.get(old).filter(|window_id| self.tree.is_floating(**window_id)) {
                self.floats.insert(*window_id, Float { rect: *rect, sized: true });
            }
        }
        for window_id in self.tree.floats() {
            if !self.floats.contains_key(window_id) {
                self.floats.insert(*window_id, Float { rect: self.default_float_rect(), sized: true });
            }
        }
        let surviving = |ids: &[WindowId]| -> Vec<WindowId> {
            ids.iter()
                .filter_map(|window_id| remap.get(window_id).copied())
                .filter(|window_id| self.tree.leaf_of(*window_id).is_some())
                .collect()
        };
        let common = |windows: &[WindowId]| -> NodeId {
            windows
                .iter()
                .filter_map(|window_id| self.tree.leaf_of(*window_id))
                .reduce(|first, second| self.tree.common_ancestor(first, second))
                .unwrap_or(self.tree.root())
        };
        self.framed = common(&surviving(&snapshot.framed));
        self.saved = std::array::from_fn(|index| {
            snapshot.saved.get(index).filter(|ids| !ids.is_empty()).and_then(|ids| {
                let windows = surviving(ids);
                (!windows.is_empty()).then(|| SavedView { node: common(&windows), windows })
            })
        });
        // Minimized windows are not in the snapshot and keep their pins.
        self.pins.retain(|pin| self.minimized.iter().any(|minimized| minimized.window == pin.window));
        for pin in &snapshot.pins {
            if let Some(window) = remap.get(&pin.window).filter(|window| self.tree.is_floating(**window)) {
                self.pins.push(Pin { window: *window, ..*pin });
            }
        }
        self.focus = None;
        self.mru.clear();
        self.history = vec![self.framed];
        self.history_index = 0;
        self.overview = false;
        self.relayout();
        self.retarget(now);
        true
    }

    pub fn new(settings: Settings, screen: Rect) -> World {
        let mut tree = Tree::new();
        tree.share_removed_space = settings.share_removed_space;
        let root = tree.root();
        let layout = Layout::compute(&tree);
        World {
            settings,
            tree,
            layout,
            framed: root,
            overview: false,
            history: vec![root],
            history_index: 0,
            saved: Default::default(),
            focus: None,
            mru: Vec::new(),
            camera: Camera { from: Rect::UNIT, target: Rect::UNIT, start: 0.0, duration: 0.0, held: None },
            floats: HashMap::new(),
            last_float: HashMap::new(),
            minimized: Vec::new(),
            cleared: None,
            pins: Vec::new(),
            screen,
            float_room: None,
        }
    }

    pub fn tree(&self) -> &Tree {
        &self.tree
    }

    pub fn layout(&self) -> &Layout {
        &self.layout
    }

    pub fn framed(&self) -> NodeId {
        self.framed
    }

    pub fn in_overview(&self) -> bool {
        self.overview
    }

    pub fn focus(&self) -> Option<WindowId> {
        self.focus
    }

    pub fn screen(&self) -> Rect {
        self.screen
    }

    /// Changes the room the world fills. Floating windows that no longer fit
    /// their room move and shrink onto it.
    pub fn set_screen(&mut self, screen: Rect) {
        let before = self.float_room();
        self.screen = screen;
        self.fit_floats(before);
        self.layout_pins();
    }

    /// Where floating windows may hang: `screen` unless a wider room is set.
    pub fn float_room(&self) -> Rect {
        self.float_room.unwrap_or(self.screen)
    }

    /// Changes the room the world fills and lets floating windows hang
    /// anywhere in `float_room` rather than only on `screen`, or (with
    /// `None`) only on `screen`. New floating windows still open on `screen`.
    /// Floats outside their room move onto it.
    pub fn set_rooms(&mut self, screen: Rect, float_room: Option<Rect>) {
        let before = self.float_room();
        self.screen = screen;
        self.float_room = float_room;
        self.fit_floats(before);
        self.layout_pins();
    }

    /// Where a window in `role` may be drawn: its float room or the screen.
    pub fn room_for(&self, role: WindowRole) -> Rect {
        match role {
            WindowRole::Floating => self.float_room(),
            WindowRole::Tiled => self.layout_room(),
        }
    }

    // ----- pins -----

    pub fn is_pinned(&self, win: WindowId) -> bool {
        self.pin_of(win).is_some()
    }

    pub fn pin_of(&self, win: WindowId) -> Option<Pin> {
        self.pins.iter().find(|pin| pin.window == win).copied()
    }

    /// The part of the screen the layout fills: what the pins leave.
    pub fn layout_room(&self) -> Rect {
        let mut room = self.screen;
        for side in [Side::Left, Side::Right, Side::Top, Side::Bottom] {
            let Some(size) = self.strip_size(side) else { continue };
            match side {
                Side::Left => {
                    room.x += size;
                    room.w -= size;
                }
                Side::Right => room.w -= size,
                Side::Top => {
                    room.y += size;
                    room.h -= size;
                }
                Side::Bottom => room.h -= size,
            }
        }
        room
    }

    /// How wide the strip along an edge is, when a shown window is pinned there.
    fn strip_size(&self, side: Side) -> Option<f64> {
        self.pins
            .iter()
            .filter(|pin| pin.side == side && self.tree.is_floating(pin.window))
            .map(|pin| pin.size)
            .reduce(f64::max)
    }

    /// The strip's size kept within bounds: at least `MIN_PIN`, and the
    /// layout keeps its share of the screen beside the strip on the other side.
    /// The window being placed does not count against itself.
    fn clamp_pin_size(&self, side: Side, size: f64, window: WindowId) -> f64 {
        let (across, opposite) = match side {
            Side::Left => (self.screen.w, Side::Right),
            Side::Right => (self.screen.w, Side::Left),
            Side::Top => (self.screen.h, Side::Bottom),
            Side::Bottom => (self.screen.h, Side::Top),
        };
        let other =
            self.pins.iter().find(|pin| pin.side == opposite && pin.window != window).map_or(0.0, |pin| pin.size);
        let most = (across * (1.0 - LAYOUT_KEEPS) - other).max(MIN_PIN);
        size.clamp(MIN_PIN, most)
    }

    /// The pinned windows shown along an edge, in order.
    fn shown_pins(&self, side: Side) -> Vec<Pin> {
        self.pins.iter().filter(|pin| pin.side == side && self.tree.is_floating(pin.window)).copied().collect()
    }

    /// The strip along an edge, gaps included, sized `size`. Strips at the
    /// left and right run the screen's full height; those at the top and
    /// bottom fit between them.
    fn strip_rect(&self, side: Side, size: f64) -> Rect {
        let screen = self.screen;
        let left = self.strip_size(Side::Left).unwrap_or(0.0);
        let right = self.strip_size(Side::Right).unwrap_or(0.0);
        match side {
            Side::Left => Rect::new(screen.x, screen.y, size, screen.h),
            Side::Right => Rect::new(screen.right() - size, screen.y, size, screen.h),
            Side::Top => Rect::new(screen.x + left, screen.y, screen.w - left - right, size),
            Side::Bottom => Rect::new(screen.x + left, screen.bottom() - size, screen.w - left - right, size),
        }
    }

    /// How long the strip along an edge is, in pixels.
    fn strip_length(&self, side: Side) -> f64 {
        let strip = self.strip_rect(side, 0.0);
        match side.axis() {
            Axis::Horizontal => strip.h,
            Axis::Vertical => strip.w,
        }
    }

    /// Where a pinned window goes: its share of the strip along its edge,
    /// a gap from the screen's edges.
    fn pin_rect(&self, pin: &Pin) -> Option<Rect> {
        let shown = self.shown_pins(pin.side);
        let index = shown.iter().position(|other| other.window == pin.window)?;
        let strip = self.strip_rect(pin.side, self.strip_size(pin.side)?);
        let total: f64 = shown.iter().map(|other| other.share).sum();
        let start = shown[..index].iter().map(|other| other.share).sum::<f64>() / total;
        let length = shown[index].share / total;
        let part = match pin.side.axis() {
            Axis::Horizontal => Rect::new(strip.x, strip.y + strip.h * start, strip.w, strip.h * length),
            Axis::Vertical => Rect::new(strip.x + strip.w * start, strip.y, strip.w * length, strip.h),
        };
        // A gap from the screen's edges, as tiles have, and half a gap
        // between pins; the layout's own inset makes the gap on the inside.
        let gap = self.settings.gap;
        let first = index == 0;
        let last = index + 1 == shown.len();
        let along = |is_end: bool| if is_end { gap } else { gap / 2.0 };
        let (mut inset_left, mut inset_top, mut inset_right, mut inset_bottom) = match pin.side.axis() {
            Axis::Horizontal => (gap, along(first), gap, along(last)),
            Axis::Vertical => (along(first), gap, along(last), gap),
        };
        match pin.side {
            Side::Left => inset_right = 0.0,
            Side::Right => inset_left = 0.0,
            Side::Top => inset_bottom = 0.0,
            Side::Bottom => inset_top = 0.0,
        }
        Some(Rect::new(
            part.x + inset_left,
            part.y + inset_top,
            (part.w - inset_left - inset_right).max(MIN_FLOAT),
            (part.h - inset_top - inset_bottom).max(MIN_FLOAT),
        ))
    }

    /// Forgets pins of windows that left the screen for good (closed, or
    /// moved into the layout) and puts the others in their strips.
    fn layout_pins(&mut self) {
        let tree = &self.tree;
        let minimized = &self.minimized;
        self.pins.retain(|pin| {
            tree.is_floating(pin.window) || minimized.iter().any(|minimized| minimized.window == pin.window)
        });
        for pin in self.pins.clone() {
            if let Some(rect) = self.pin_rect(&pin)
                && let Some(float) = self.floats.get_mut(&pin.window)
            {
                float.rect = rect;
                float.sized = true;
            }
        }
    }

    /// Pins a window to the nearest edge of the screen, out of the layout,
    /// or unpins it: into the layout where it is, or floating where it
    /// floated before. Either way it keeps the size it has across that
    /// edge. Returns whether it is pinned now.
    pub fn toggle_pin(&mut self, win: WindowId, now: f64) -> bool {
        if self.is_pinned(win) {
            self.unpin(win, false);
            self.after_pin_change(win, now);
            return false;
        }
        if !self.contains_window(win) {
            return false;
        }
        let float = self.float_rect(win);
        let shown = float.or_else(|| {
            let view = self.target_view();
            self.placements(view).into_iter().find(|placement| placement.window == win).map(|placement| placement.rect)
        });
        let rect = shown.unwrap_or(self.screen);
        let side = self.pin_side_for(rect);
        // As wide (or, at the top or bottom, as tall) as it is: the strip
        // adds the gap to the screen's edge.
        let gap = self.settings.gap;
        let (along, across) = match side.axis() {
            Axis::Horizontal => (rect.w, rect.h),
            Axis::Vertical => (rect.h, rect.w),
        };
        let size = self.strip_size(side).unwrap_or(along + gap);
        if float.is_none() {
            self.tree.detach(win);
            self.relayout();
            self.floats.insert(win, Float { rect, sized: true });
            self.tree.float(win);
        }
        let size = self.clamp_pin_size(side, size, win);
        self.pins.push(Pin {
            window: win,
            side,
            size,
            float,
            across: Some(across + gap),
            share: 1.0,
            before: Some(rect),
        });
        self.after_pin_change(win, now);
        true
    }

    /// Takes a window off its edge without moving it: floating
    /// (`keep_floating`, or when it floated before it was pinned) where it
    /// floated before, keeping the size it has across the edge, or else a
    /// tile where it is, beside what is on screen.
    fn unpin(&mut self, win: WindowId, keep_floating: bool) {
        let Some(index) = self.pins.iter().position(|pin| pin.window == win) else { return };
        let pin = self.pins.remove(index);
        // Minimized, it comes back where it was minimized from.
        let Some(pinned) = self.float_rect(win) else { return };
        if pin.float.is_some() || keep_floating {
            let rect = unpinned_rect(&pin, pinned);
            self.set_float_rect(win, fit_on(rect, self.float_room()));
            return;
        }
        // The framed space and the strip beside it become one split, framed
        // together, so the screen stays as it was: its old place in the
        // layout may be elsewhere, or a different shape.
        let room = self.layout_room();
        let across = match pin.side.axis() {
            Axis::Horizontal => room.w,
            Axis::Vertical => room.h,
        };
        self.tree.detach(win);
        self.floats.remove(&win);
        self.relayout();
        let tile = self.tree.dock_local(win, self.framed, pin.side);
        self.tree.set_share(tile, pin.size / across.max(1.0));
        self.relayout();
        if let Some(group) = self.tree.parent(tile) {
            self.push_frame(group);
        }
    }

    /// A pin moved to another edge, after the windows pinned there. Across
    /// a change of axis, it takes back the size it last had on the new one.
    fn moved_pin(&self, mut pin: Pin, side: Side) -> Pin {
        if pin.side.axis() != side.axis() {
            let across = match side.axis() {
                Axis::Horizontal => self.screen.w,
                Axis::Vertical => self.screen.h,
            };
            let size = pin.across.unwrap_or(across / 3.0);
            pin.across = Some(pin.size);
            pin.size = size;
        }
        pin.side = side;
        pin.share = 1.0;
        pin.size = self.clamp_pin_size(side, self.strip_size(side).unwrap_or(pin.size), pin.window);
        pin
    }

    /// Moves a pinned window to another edge of the screen, after the
    /// windows pinned there. Returns whether it moved.
    pub fn move_pin(&mut self, win: WindowId, side: Side, now: f64) -> bool {
        let Some(index) = self.pins.iter().position(|pin| pin.window == win) else { return false };
        if self.pins[index].side == side {
            return false;
        }
        let pin = self.pins.remove(index);
        let pin = self.moved_pin(pin, side);
        self.pins.push(pin);
        self.after_pin_change(win, now);
        true
    }

    /// The shown pinned window under a point.
    fn pinned_at(&self, point: Point) -> Option<WindowId> {
        self.pins
            .iter()
            .filter(|pin| self.tree.is_floating(pin.window))
            .find(|pin| self.float_rect(pin.window).is_some_and(|rect| rect.contains(point)))
            .map(|pin| pin.window)
    }

    /// Pins a window to the edge `target` is pinned to, beside it on `side`,
    /// in half of its part of that edge.
    fn pin_beside(&mut self, win: WindowId, target: WindowId, side: Side, now: f64) {
        let Some(edge) = self.pin_of(target).map(|pin| pin.side) else { return };
        if win == target {
            return;
        }
        if !self.is_pinned(win) {
            // A minimized window comes back to be pinned.
            if !self.contains_window(win) {
                self.add_float(win, None);
            }
            if !self.toggle_pin(win, now) {
                return;
            }
        }
        let Some(index) = self.pins.iter().position(|pin| pin.window == win) else { return };
        let pin = self.pins.remove(index);
        let mut pin = if pin.side == edge { pin } else { self.moved_pin(pin, edge) };
        let Some(neighbour) = self.pins.iter().position(|other| other.window == target) else { return };
        let half = self.pins[neighbour].share / 2.0;
        self.pins[neighbour].share = half;
        pin.share = half;
        let insert = if side.is_leading() { neighbour } else { neighbour + 1 };
        self.pins.insert(insert, pin);
        self.after_pin_change(win, now);
    }

    /// The window pinned next to `win` along its edge, on `side` of it:
    /// its index in `pins`.
    fn pin_neighbour(&self, win: WindowId, side: Side) -> Option<usize> {
        let pin = self.pin_of(win)?;
        if side.axis() == pin.side.axis() {
            return None;
        }
        let shown: Vec<usize> = (0..self.pins.len())
            .filter(|index| self.pins[*index].side == pin.side && self.tree.is_floating(self.pins[*index].window))
            .collect();
        let place = shown.iter().position(|index| self.pins[*index].window == win)?;
        let next = if side.is_leading() { place.checked_sub(1)? } else { place + 1 };
        shown.get(next).copied()
    }

    /// Moves a pinned window past its neighbour along its edge, as a tile
    /// moves past its neighbour. Returns whether it moved.
    fn swap_pin(&mut self, win: WindowId, side: Side, now: f64) -> bool {
        let Some(neighbour) = self.pin_neighbour(win, side) else { return false };
        let Some(index) = self.pins.iter().position(|pin| pin.window == win) else { return false };
        self.pins.swap(index, neighbour);
        self.after_pin_change(win, now);
        true
    }

    /// The edge a window is pinned to: the one nearest its centre, measured
    /// as `nearest_side` does. A tie goes to the sides, the right first.
    fn pin_side_for(&self, rect: Rect) -> Side {
        let screen = self.screen;
        let centre = rect.center();
        [
            ((screen.right() - centre.x) / screen.w.max(1.0), Side::Right),
            ((centre.x - screen.x) / screen.w.max(1.0), Side::Left),
            ((screen.bottom() - centre.y) / screen.h.max(1.0), Side::Bottom),
            ((centre.y - screen.y) / screen.h.max(1.0), Side::Top),
        ]
        .into_iter()
        .min_by(|first, second| first.0.total_cmp(&second.0))
        .map_or(Side::Right, |(_, side)| side)
    }

    /// The screen edge nearest a point, for a pinned window dragged there.
    fn nearest_side(&self, point: Point) -> Side {
        let screen = self.screen;
        // Measured in halves of the screen, so a wide screen does not favour the top and bottom.
        [
            ((point.x - screen.x) / screen.w.max(1.0), Side::Left),
            ((screen.right() - point.x) / screen.w.max(1.0), Side::Right),
            ((point.y - screen.y) / screen.h.max(1.0), Side::Top),
            ((screen.bottom() - point.y) / screen.h.max(1.0), Side::Bottom),
        ]
        .into_iter()
        .min_by(|first, second| first.0.total_cmp(&second.0))
        .map_or(Side::Right, |(_, side)| side)
    }

    /// The strip a pinned window takes at an edge: where it is, or where it
    /// would go if moved there.
    fn pin_strip(&self, win: WindowId, side: Side) -> Option<Rect> {
        let pin = self.pin_of(win)?;
        let size = if pin.side == side { pin.size } else { self.moved_pin(pin, side).size };
        Some(self.strip_rect(side, size))
    }

    /// The strip a pinned window would take at an edge, to preview a drop there.
    fn pin_preview(&self, win: WindowId, side: Side) -> Option<Rect> {
        self.pin_strip(win, side).map(|strip| strip.inset(self.settings.gap / 2.0))
    }

    /// Resizes a pinned window as the edges on `side_x` and `side_y` move.
    /// Across its edge, its strip's inner edge follows the pointer from
    /// either side; along it, the edge moves the boundary with the window
    /// pinned beside it there. Positive deltas move right or down.
    fn resize_pin(&mut self, win: WindowId, side_x: Side, delta_x: f64, side_y: Side, delta_y: f64) -> bool {
        let Some(pin) = self.pin_of(win) else { return false };
        let (across, along_side, along) = match pin.side.axis() {
            Axis::Horizontal => (delta_x, side_y, delta_y),
            Axis::Vertical => (delta_y, side_x, delta_x),
        };
        let grow = match pin.side {
            Side::Left | Side::Top => across,
            Side::Right | Side::Bottom => -across,
        };
        let mut changed = false;
        if grow != 0.0 {
            let size = self.clamp_pin_size(pin.side, self.strip_size(pin.side).unwrap_or(pin.size) + grow, win);
            if size != pin.size {
                for other in &mut self.pins {
                    if other.side == pin.side {
                        other.size = size;
                    }
                }
                changed = true;
            }
        }
        if along != 0.0
            && let Some(neighbour) = self.pin_neighbour(win, along_side)
            && let Some(index) = self.pins.iter().position(|other| other.window == win)
        {
            // In order along the edge: the first grows as the boundary moves on.
            let (first, second) = if along_side.is_leading() { (neighbour, index) } else { (index, neighbour) };
            let total: f64 = self.shown_pins(pin.side).iter().map(|other| other.share).sum();
            let per_pixel = total / self.strip_length(pin.side).max(1.0);
            let together = self.pins[first].share + self.pins[second].share;
            let least = (MIN_PIN * per_pixel).min(together / 2.0);
            let share = (self.pins[first].share + along * per_pixel).clamp(least, together - least);
            if share != self.pins[first].share {
                self.pins[first].share = share;
                self.pins[second].share = together - share;
                changed = true;
            }
        }
        if changed {
            self.layout_pins();
        }
        changed
    }

    /// The edge of a pinned window under a point, to resize it by dragging
    /// there: its inner edge (the gap beside the layout), or the gap between
    /// it and the next window pinned along the same edge.
    pub fn pin_edge_at(&self, point: Point) -> Option<(WindowId, Side)> {
        let reach = self.settings.gap / 2.0 + 4.0;
        let room = self.layout_room();
        let near = |coordinate: f64, line: f64| (coordinate - line).abs() <= reach;
        for side in [Side::Left, Side::Right, Side::Top, Side::Bottom] {
            let shown: Vec<(WindowId, Rect)> = self
                .shown_pins(side)
                .iter()
                .filter_map(|pin| self.float_rect(pin.window).map(|rect| (pin.window, rect)))
                .collect();
            for (index, (window, rect)) in shown.iter().enumerate() {
                let (inner, hit) = match side {
                    Side::Left => (Side::Right, near(point.x, room.x)),
                    Side::Right => (Side::Left, near(point.x, room.right())),
                    Side::Top => (Side::Bottom, near(point.y, room.y)),
                    Side::Bottom => (Side::Top, near(point.y, room.bottom())),
                };
                let (along, start, end) = match side.axis() {
                    Axis::Horizontal => (point.y, rect.y, rect.bottom()),
                    Axis::Vertical => (point.x, rect.x, rect.right()),
                };
                if hit && along >= start && along < end {
                    return Some((*window, inner));
                }
                // The gap after it, between it and the next one.
                let Some((_, next)) = shown.get(index + 1) else { continue };
                let hit = match side.axis() {
                    Axis::Horizontal => {
                        near(point.y, (rect.bottom() + next.y) / 2.0) && point.x >= rect.x && point.x < rect.right()
                    }
                    Axis::Vertical => {
                        near(point.x, (rect.right() + next.x) / 2.0) && point.y >= rect.y && point.y < rect.bottom()
                    }
                };
                if hit {
                    let trailing = if side.axis() == Axis::Horizontal { Side::Bottom } else { Side::Right };
                    return Some((*window, trailing));
                }
            }
        }
        None
    }

    fn after_pin_change(&mut self, win: WindowId, now: f64) {
        self.relayout();
        // Back in the layout: in view, as a window docked anew.
        if let Some(tile) = self.tree.tile_of(win)
            && !self.tree.is_ancestor_or_self(self.framed, tile)
        {
            let common = self.tree.common_ancestor(self.framed, tile);
            self.push_frame(common);
        }
        self.set_focus(Some(win));
        self.retarget(now);
    }

    /// Fits floats onto their room after it changed from `before`: those
    /// that were wholly in it, and those now wholly outside it. A float
    /// moved partly off the screen on purpose stays there, also when the
    /// bar comes or goes as the camera moves.
    fn fit_floats(&mut self, before: Rect) {
        let room = self.float_room();
        if room.w <= 0.0 || room.h <= 0.0 {
            return;
        }
        for float in self.floats.values_mut() {
            if before.contains_rect(&float.rect) || !room.intersects(&float.rect) {
                float.rect = fit_on(float.rect, room);
            }
        }
    }

    pub fn contains_window(&self, win: WindowId) -> bool {
        self.tree.leaf_of(win).is_some()
    }

    // ----- camera -----

    /// The part of the world (in layout units) on screen at time `now`.
    pub fn view(&self, now: f64) -> Rect {
        self.camera.rect_at(now)
    }

    /// Where the camera is heading.
    pub fn target_view(&self) -> Rect {
        self.camera.target
    }

    pub fn is_animating(&self, now: f64) -> bool {
        self.camera.progress(now) < 1.0
    }

    /// Jumps to the end of the current camera move.
    pub fn finish_animation(&mut self) {
        self.camera.from = self.camera.target;
        self.camera.duration = 0.0;
        self.camera.held = None;
    }

    /// Holds the camera at `progress` (0 to 1) of its current move, for a
    /// gesture that moves the view with the fingers.
    pub fn hold_camera(&mut self, progress: f64) {
        self.camera.held = Some(progress.clamp(0.0, 1.0));
    }

    /// Lets a held camera finish its move from where the fingers left it, in
    /// the part of the animation time that is left.
    pub fn release_camera(&mut self, now: f64) {
        let Some(held) = self.camera.held else { return };
        let from = self.view(now);
        let duration = self.settings.animation * (1.0 - held);
        self.camera = Camera { from, target: self.camera.target, start: now, duration, held: None };
    }

    /// Where navigation stands, to return to with `restore_navigation`.
    pub fn navigation(&self) -> Navigation {
        Navigation {
            framed: self.framed,
            overview: self.overview,
            history: self.history.clone(),
            history_index: self.history_index,
            focus: self.focus,
        }
    }

    /// Goes back to where navigation stood, moving the camera there from
    /// wherever it is now. Windows closed since then are skipped.
    pub fn restore_navigation(&mut self, navigation: Navigation, now: f64) {
        let from = self.view(now);
        self.framed = self.visible_ancestor(self.tree.resolve(navigation.framed));
        self.overview = navigation.overview;
        if !navigation.history.is_empty() {
            self.history_index = navigation.history_index.min(navigation.history.len() - 1);
            self.history = navigation.history;
        }
        if let Some(window) = navigation.focus.filter(|window| self.contains_window(*window)) {
            self.set_focus(Some(window));
            self.relayout();
        }
        let target = self.wanted_view();
        let held = self.camera.held.unwrap_or(1.0);
        // Back the way the fingers came: as long as they went.
        let duration = self.settings.animation * held.max(0.25);
        self.camera = Camera { from, target, start: now, duration, held: None };
    }

    /// The area the framed space fills: the screen less the outer half gap.
    /// Each tile then insets another half gap, so every gap is `gap` wide.
    fn frame_area(&self) -> Rect {
        self.layout_room().inset(self.settings.gap / 2.0)
    }

    pub fn xform(&self, view: Rect) -> Xform {
        Xform::view_to_screen(&view, &self.frame_area())
    }

    fn wanted_view(&self) -> Rect {
        let node = if self.overview { self.tree.root() } else { self.framed };
        self.layout.rect(node).unwrap_or(Rect::UNIT)
    }

    fn retarget(&mut self, now: f64) {
        let target = self.wanted_view();
        let from = self.view(now);
        if from.approx_eq(&target, 1e-9) {
            self.camera = Camera { from: target, target, start: now, duration: 0.0, held: None };
        } else {
            self.camera = Camera { from, target, start: now, duration: self.settings.animation, held: None };
        }
    }

    // ----- placement -----

    /// Screen rectangles of every shown window for a given view, including
    /// windows outside the screen. Tiles are inset by half a gap.
    pub fn placements(&self, view: Rect) -> Vec<WindowPlacement> {
        let transform = self.xform(view);
        let half_gap = self.settings.gap / 2.0;
        let mut out = Vec::new();
        for leaf in self.tree.leaves(self.tree.root()) {
            let Some(unit) = self.layout.rect(leaf) else { continue };
            let tile = transform.apply(&unit).inset(half_gap);
            match self.tree.node(leaf) {
                Node::Tile { views, selected } => {
                    let strip = if views.len() > 1 { self.strip_height(&tile) } else { 0.0 };
                    out.push(WindowPlacement {
                        window: views[*selected],
                        leaf,
                        rect: Rect::new(tile.x, tile.y + strip, tile.w, tile.h - strip),
                        role: WindowRole::Tiled,
                    })
                }
                Node::Desktop { .. } => {}
                Node::Split { .. } => unreachable!("leaves only"),
            }
        }
        // Floating windows hang above the layout, in screen pixels, whatever
        // the camera does.
        let desktop = self.tree.desktop();
        for window_id in self.tree.floats() {
            if let Some(float) = self.floats.get(window_id) {
                out.push(WindowPlacement {
                    window: *window_id,
                    leaf: desktop,
                    rect: float.rect,
                    role: WindowRole::Floating,
                });
            }
        }
        out
    }

    // ----- floating -----

    pub fn float_rect(&self, win: WindowId) -> Option<Rect> {
        self.floats.get(&win).map(|float| float.rect)
    }

    /// Floating geometry, including a minimized window's saved position. Used
    /// when transferring a window between independent output layouts.
    pub fn floating_geometry(&self, win: WindowId) -> Option<Rect> {
        self.float_rect(win).or_else(|| {
            self.minimized
                .iter()
                .find(|minimized| minimized.window == win)
                .and_then(|minimized| if let Home::Float(rect) = minimized.home { Some(rect) } else { None })
        })
    }

    /// Whether a floating window still waits for the client to pick a size.
    pub fn float_needs_size(&self, win: WindowId) -> bool {
        self.floats.get(&win).is_some_and(|float| !float.sized)
    }

    /// Takes the size the client chose, centred on the screen.
    pub fn size_float(&mut self, win: WindowId, width: f64, height: f64) {
        let screen = self.screen;
        if let Some(float) = self.floats.get_mut(&win) {
            let (width, height) = (width.min(screen.w), height.min(screen.h));
            float.rect =
                Rect::new(screen.x + (screen.w - width) / 2.0, screen.y + (screen.h - height) / 2.0, width, height);
            float.sized = true;
        }
    }

    /// Centres a floating window over a rectangle, such as the window a
    /// dialog belongs to, keeping its size and staying in its room.
    pub fn centre_float_over(&mut self, win: WindowId, over: Rect) {
        let screen = self.float_room();
        if let Some(float) = self.floats.get_mut(&win) {
            let (width, height) = (float.rect.w, float.rect.h);
            let rect = Rect::new(over.x + (over.w - width) / 2.0, over.y + (over.h - height) / 2.0, width, height);
            float.rect = fit_on(rect, screen);
        }
    }

    /// Grows a floating window's rectangle to a size its program insists on
    /// (a dialog that grew), keeping its centre and staying in its room.
    pub fn grow_float(&mut self, win: WindowId, width: f64, height: f64) {
        if self.is_pinned(win) {
            return;
        }
        let screen = self.float_room();
        if let Some(float) = self.floats.get_mut(&win) {
            let (width, height) = (width.max(float.rect.w).min(screen.w), height.max(float.rect.h).min(screen.h));
            let (center_x, center_y) = (float.rect.x + float.rect.w / 2.0, float.rect.y + float.rect.h / 2.0);
            let left = (center_x - width / 2.0).clamp(screen.x, screen.right() - width);
            let top = (center_y - height / 2.0).clamp(screen.y, screen.bottom() - height);
            float.rect = Rect::new(left, top, width, height);
        }
    }

    /// Moves a floating window wholly into its room, shrinking it if it is
    /// larger. Returns whether it changed.
    pub fn fit_float(&mut self, win: WindowId) -> bool {
        if self.is_pinned(win) {
            return false;
        }
        let screen = self.float_room();
        let Some(float) = self.floats.get_mut(&win) else { return false };
        let fitted = fit_on(float.rect, screen);
        let changed = fitted != float.rect;
        float.rect = fitted;
        changed
    }

    /// Sets a floating window's rectangle. A pinned window's strip decides
    /// its rectangle, so it keeps that.
    pub fn set_float_rect(&mut self, win: WindowId, rect: Rect) {
        if self.is_pinned(win) {
            return;
        }
        if let Some(float) = self.floats.get_mut(&win) {
            float.rect = Rect::new(rect.x, rect.y, rect.w.max(MIN_FLOAT), rect.h.max(MIN_FLOAT));
            float.sized = true;
        }
    }

    fn strip_height(&self, tile: &Rect) -> f64 {
        self.settings.tab_height.min(tile.h * 0.25)
    }

    /// Tab strips of tiles holding several windows, for a given view.
    pub fn tab_strips(&self, view: Rect) -> Vec<TabStrip> {
        let transform = self.xform(view);
        let half_gap = self.settings.gap / 2.0;
        let mut out = Vec::new();
        for leaf in self.tree.leaves(self.tree.root()) {
            let Node::Tile { views, selected } = self.tree.node(leaf) else { continue };
            if views.len() < 2 {
                continue;
            }
            let Some(unit) = self.layout.rect(leaf) else { continue };
            let tile = transform.apply(&unit).inset(half_gap);
            let rect = Rect::new(tile.x, tile.y, tile.w, self.strip_height(&tile));
            out.push(TabStrip { tile: leaf, rect, views: views.clone(), selected: *selected });
        }
        out
    }

    /// Where `dragged` would land if let go at screen `point`.
    pub fn drop_target(&self, point: Point, dragged: WindowId, view: Rect) -> Option<DropTarget> {
        // Onto a pinned window: pinned beside it, before or after it along its edge.
        if let Some(target) = self.pinned_at(point).filter(|window| *window != dragged)
            && let (Some(pin), Some(rect)) = (self.pin_of(target), self.float_rect(target))
        {
            let side = match pin.side.axis() {
                Axis::Horizontal if point.y < rect.center().y => Side::Top,
                Axis::Horizontal => Side::Bottom,
                Axis::Vertical if point.x < rect.center().x => Side::Left,
                Axis::Vertical => Side::Right,
            };
            return Some(DropTarget::PinBeside(target, side));
        }
        // A pinned window stays pinned, to the edge nearest where it is let go.
        if self.is_pinned(dragged) {
            return Some(DropTarget::Pin(self.nearest_side(point)));
        }
        let area = self.frame_area();
        let transform = self.xform(view);
        // Right at the edge of the framed space: dock beside all of it.
        if !self.overview && area.contains(point) {
            let side = [
                (point.x - area.x, Side::Left),
                (area.right() - point.x, Side::Right),
                (point.y - area.y, Side::Top),
                (area.bottom() - point.y, Side::Bottom),
            ]
            .into_iter()
            .filter(|(distance, _)| *distance < SCREEN_EDGE_BAND)
            .min_by(|first, second| first.0.total_cmp(&second.0))
            .map(|(_, side)| side);
            if let Some(side) = side {
                return Some(DropTarget::Edge(self.framed, side));
            }
        }
        let leaf = self.leaf_at(point, view)?;
        if leaf == self.tree.desktop() {
            return Some(DropTarget::Float);
        }
        let rect = transform.apply(&self.layout.rect(leaf)?);
        let fraction_x = (point.x - rect.x) / rect.w;
        let fraction_y = (point.y - rect.y) / rect.h;
        let (distance, side) = [
            (fraction_x, Side::Left),
            (1.0 - fraction_x, Side::Right),
            (fraction_y, Side::Top),
            (1.0 - fraction_y, Side::Bottom),
        ]
        .into_iter()
        .min_by(|first, second| first.0.total_cmp(&second.0))
        .expect("four sides");
        let own_lone_tile = self.tree.tile_of(dragged) == Some(leaf) && self.tree.windows_in(leaf).len() == 1;
        if own_lone_tile {
            return None;
        }
        if distance < EDGE_BAND {
            Some(DropTarget::Edge(leaf, side))
        } else if self.tree.tile_of(dragged) == Some(leaf) {
            None
        } else {
            Some(DropTarget::Tab(leaf))
        }
    }

    /// The screen area a drop would fill, to preview it while dragging.
    pub fn drop_preview(&self, target: DropTarget, dragged: WindowId, view: Rect) -> Option<Rect> {
        let half_gap = self.settings.gap / 2.0;
        match target {
            DropTarget::Edge(node, side) => {
                let rect = self.node_rect(self.tree.resolve(node), view)?;
                let part = match side {
                    Side::Left => Rect::new(rect.x, rect.y, rect.w / 2.0, rect.h),
                    Side::Right => Rect::new(rect.x + rect.w / 2.0, rect.y, rect.w / 2.0, rect.h),
                    Side::Top => Rect::new(rect.x, rect.y, rect.w, rect.h / 2.0),
                    Side::Bottom => Rect::new(rect.x, rect.y + rect.h / 2.0, rect.w, rect.h / 2.0),
                };
                Some(part.inset(half_gap))
            }
            DropTarget::Tab(tile) => self.node_rect(tile, view).map(|rect| rect.inset(half_gap)),
            DropTarget::Float => self.node_rect(self.tree.desktop(), view).map(|rect| rect.inset(half_gap)),
            DropTarget::Pin(side) => self.pin_preview(dragged, side),
            DropTarget::PinBeside(target, side) => {
                let rect = self.float_rect(target)?;
                let part = match side {
                    Side::Left => Rect::new(rect.x, rect.y, rect.w / 2.0, rect.h),
                    Side::Right => Rect::new(rect.x + rect.w / 2.0, rect.y, rect.w / 2.0, rect.h),
                    Side::Top => Rect::new(rect.x, rect.y, rect.w, rect.h / 2.0),
                    Side::Bottom => Rect::new(rect.x, rect.y + rect.h / 2.0, rect.w, rect.h / 2.0),
                };
                Some(part.inset(half_gap))
            }
        }
    }

    /// Lets go of a dragged window: a window in the layout moves, a minimized
    /// one is restored at the target instead of where it was.
    pub fn apply_drop(&mut self, win: WindowId, target: DropTarget, now: f64) {
        self.minimized.retain(|minimized| minimized.window != win);
        match target {
            DropTarget::Edge(node, side) => self.move_window(win, node, side, now),
            DropTarget::Tab(tile) => {
                let tile = self.tree.resolve(tile);
                if self.tree.tile_of(win) == Some(tile) || !matches!(self.tree.node(tile), Node::Tile { .. }) {
                    return;
                }
                // Detaching cannot remove the target tile, which holds other windows.
                let keep = self.tree.windows_in(tile)[0];
                self.tree.detach(win);
                self.floats.remove(&win);
                let tile = self.tree.tile_of(keep).expect("target tile survives");
                self.tree.tab(win, tile);
                self.after_move(win, now);
            }
            DropTarget::Pin(side) => {
                if !self.is_pinned(win) && !self.toggle_pin(win, now) {
                    return;
                }
                self.move_pin(win, side, now);
            }
            DropTarget::PinBeside(target, side) => self.pin_beside(win, target, side, now),
            DropTarget::Float => {
                if !self.tree.is_floating(win) {
                    self.tree.detach(win);
                    self.relayout();
                    self.add_float(win, None);
                    self.after_move(win, now);
                }
            }
        }
    }

    /// Moves the focused window past its neighbour in a direction, or to that
    /// edge of the whole layout when there is no neighbour.
    pub fn move_focused(&mut self, dir: Dir, now: f64) {
        let Some(win) = self.focus else { return };
        if self.is_pinned(win) {
            // Past its neighbour along its edge, or else to that edge.
            if !self.swap_pin(win, dir_side(dir), now) {
                self.move_pin(win, dir_side(dir), now);
            }
            return;
        }
        let Some(leaf) = self.tree.tile_of(win) else { return };
        let Some(cur) = self.layout.rect(leaf) else { return };
        let side = match dir {
            Dir::Left => Side::Left,
            Dir::Right => Side::Right,
            Dir::Up => Side::Top,
            Dir::Down => Side::Bottom,
        };
        const EPS: f64 = 1e-9;
        let best = self
            .tree
            .leaves(self.tree.root())
            .into_iter()
            .filter(|candidate| *candidate != leaf)
            .filter_map(|candidate| self.layout.rect(candidate).map(|rect| (candidate, rect)))
            .filter_map(|(candidate, rect)| {
                let (gap, overlap) = match dir {
                    Dir::Right => (rect.x - cur.right(), rect.y < cur.bottom() && cur.y < rect.bottom()),
                    Dir::Left => (cur.x - rect.right(), rect.y < cur.bottom() && cur.y < rect.bottom()),
                    Dir::Down => (rect.y - cur.bottom(), rect.x < cur.right() && cur.x < rect.right()),
                    Dir::Up => (cur.y - rect.bottom(), rect.x < cur.right() && cur.x < rect.right()),
                };
                (gap > -EPS && overlap).then(|| {
                    let off = match dir.axis() {
                        Axis::Horizontal => (rect.center().y - cur.center().y).abs(),
                        Axis::Vertical => (rect.center().x - cur.center().x).abs(),
                    };
                    (candidate, gap, off)
                })
            })
            .min_by(|first, second| first.1.total_cmp(&second.1).then(first.2.total_cmp(&second.2)))
            .map(|(candidate, _, _)| candidate);
        let target = best.unwrap_or(self.tree.root());
        self.move_window(win, target, side, now);
    }

    /// Move a selection past an unselected neighbour, preserving its spatial order.
    pub fn move_windows(&mut self, windows: &[WindowId], dir: Dir, now: f64) {
        let side = match dir {
            Dir::Left => Side::Left,
            Dir::Right => Side::Right,
            Dir::Up => Side::Top,
            Dir::Down => Side::Bottom,
        };
        let mut tiled = Vec::new();
        for window_id in windows {
            if self.is_pinned(*window_id) {
                self.move_pin(*window_id, side, now);
            } else if let Some(mut rect) = self.float_rect(*window_id) {
                match dir {
                    Dir::Left => rect.x -= 40.0,
                    Dir::Right => rect.x += 40.0,
                    Dir::Up => rect.y -= 40.0,
                    Dir::Down => rect.y += 40.0,
                }
                self.set_float_rect(*window_id, rect);
            } else if let Some(rect) = self.tree.tile_of(*window_id).and_then(|node| self.layout.rect(node)) {
                tiled.push((*window_id, rect));
            }
        }
        if tiled.is_empty() {
            return;
        }
        let left = tiled.iter().map(|(_, rect)| rect.x).fold(f64::INFINITY, f64::min);
        let top = tiled.iter().map(|(_, rect)| rect.y).fold(f64::INFINITY, f64::min);
        let right = tiled.iter().map(|(_, rect)| rect.right()).fold(f64::NEG_INFINITY, f64::max);
        let bottom = tiled.iter().map(|(_, rect)| rect.bottom()).fold(f64::NEG_INFINITY, f64::max);
        let target = self.tree.leaves(self.tree.root()).into_iter()
            .filter(|node| matches!(self.tree.node(*node), Node::Tile { views, .. } if !views.iter().any(|window| windows.contains(window))))
            .filter_map(|node| self.layout.rect(node).map(|rect| (node, rect)))
            .filter_map(|(node, rect)| {
                let (gap, overlaps) = match dir {
                    Dir::Left => (left - rect.right(), rect.y < bottom && top < rect.bottom()),
                    Dir::Right => (rect.x - right, rect.y < bottom && top < rect.bottom()),
                    Dir::Up => (top - rect.bottom(), rect.x < right && left < rect.right()),
                    Dir::Down => (rect.y - bottom, rect.x < right && left < rect.right()),
                };
                (gap >= -1e-9 && overlaps).then_some((node, gap))
            }).min_by(|first, second| first.1.total_cmp(&second.1)).map(|(node, _)| node);
        let Some(target) = target else { return };
        let target = self.tree.windows_in(target).into_iter().find(|window_id| !windows.contains(window_id));
        let moved: Vec<_> = tiled.into_iter().map(|(window_id, _)| window_id).collect();
        if let Some(target) = target
            && self.tree.move_group(&moved, target, side)
        {
            self.after_move(moved[0], now);
        }
    }

    /// Screen rectangle of a node for a given view, without gap insets.
    pub fn node_rect(&self, node: NodeId, view: Rect) -> Option<Rect> {
        self.layout.rect(node).map(|rect| self.xform(view).apply(&rect))
    }

    /// The leaf under a screen point for a given view.
    pub fn leaf_at(&self, point: Point, view: Rect) -> Option<NodeId> {
        let world = self.xform(view).invert_point(point);
        self.tree
            .leaves(self.tree.root())
            .into_iter()
            .find(|leaf| self.layout.rect(*leaf).is_some_and(|rect| rect.contains(world)))
    }

    /// The leaf at a point in layout units, as a minimap of the whole tree
    /// sees it.
    pub fn leaf_at_unit(&self, point: Point) -> Option<NodeId> {
        self.tree
            .leaves(self.tree.root())
            .into_iter()
            .find(|leaf| self.layout.rect(*leaf).is_some_and(|rect| rect.contains(point)))
    }

    /// Where panning the camera to a point in layout units goes: the space
    /// holding it at the depth framed now, or its leaf where the tree is
    /// shallower there.
    pub fn pan_target(&self, point: Point) -> Option<NodeId> {
        let leaf = self.leaf_at_unit(point)?;
        let mut path = self.tree.ancestors(leaf);
        path.reverse();
        let depth = self.tree.depth(self.framed);
        Some(path.get(depth).copied().unwrap_or(leaf))
    }

    // ----- edits -----

    fn relayout(&mut self) {
        self.layout = Layout::compute(&self.tree);
        self.framed = self.visible_ancestor(self.tree.resolve(self.framed));
        self.layout_pins();
    }

    fn visible_ancestor(&self, mut node_id: NodeId) -> NodeId {
        while self.layout.rect(node_id).is_none() {
            match self.tree.parent(node_id) {
                Some(parent) => node_id = parent,
                None => return self.tree.root(),
            }
        }
        node_id
    }

    /// Adds a new window and focuses it.
    pub fn add_window(&mut self, win: WindowId, placement: Placement, now: f64) {
        if self.contains_window(win) {
            return;
        }
        match placement {
            Placement::Float => {
                self.tree.float(win);
                let rect = self.default_float_rect();
                self.floats.insert(win, Float { rect, sized: false });
            }
            Placement::Dock => self.dock_new(win),
        }
        self.relayout();
        // Floating windows show whatever is framed, so only tiles widen the frame.
        if let Some(tile) = self.tree.tile_of(win)
            && !self.tree.is_ancestor_or_self(self.framed, tile)
        {
            let common = self.tree.common_ancestor(self.framed, tile);
            self.push_frame(common);
        }
        self.set_focus(Some(win));
        self.retarget(now);
    }

    /// Docks a detached window where a new one would go.
    fn dock_new(&mut self, win: WindowId) {
        let target = self.dock_target();
        let side = self.split_side(target);
        if !self.overview && target == self.framed && target != self.tree.desktop() {
            self.tree.dock_local(win, target, side);
        } else {
            self.tree.dock(win, target, side);
        }
    }

    /// The leaf a new window docks beside: the focused one when it is in view,
    /// otherwise the framed space as a whole.
    fn dock_target(&self) -> NodeId {
        if let Some(leaf) = self.focus.and_then(|focused| self.tree.leaf_of(focused))
            && leaf != self.tree.desktop()
            && self.tree.is_ancestor_or_self(self.framed, leaf)
        {
            return leaf;
        }
        self.framed
    }

    /// Splits along the longer side of the target as it would be on screen.
    fn split_side(&self, target: NodeId) -> Side {
        let unit = self.layout.rect(target).unwrap_or(Rect::UNIT);
        let framed = self.layout.rect(self.framed).unwrap_or(Rect::UNIT);
        let area = self.frame_area();
        let width = unit.w / framed.w * area.w;
        let height = unit.h / framed.h * area.h;
        if width >= height { Side::Right } else { Side::Bottom }
    }

    pub fn remove_window(&mut self, win: WindowId, now: f64) {
        self.minimized.retain(|minimized| minimized.window != win);
        // Framed on its own, as maximized: closing it goes back to the view
        // before, not on to the window that takes its place.
        let framed_alone = !self.overview
            && self.tree.leaf_of(win) == Some(self.framed)
            && self.tree.windows_in(self.framed).len() == 1;
        if !self.tree.detach(win) {
            return;
        }
        self.floats.remove(&win);
        self.last_float.remove(&win);
        self.left_layout(win, now);
        if framed_alone {
            self.back(now);
        }
    }

    /// After a window left the tree: forget it in focus history, lay out the
    /// rest and focus the next window in view.
    fn left_layout(&mut self, win: WindowId, now: f64) {
        self.mru.retain(|window| *window != win);
        self.relayout();
        if self.focus == Some(win) {
            self.focus = None;
            let shown = self.tree.shown_windows_in(self.framed);
            // Floating windows hang over whatever is framed, so they are in
            // view too; the topmost one is the fallback when no tile is.
            let floats = self.tree.floats();
            let in_view = |window: &&WindowId| shown.contains(window) || floats.contains(window);
            let next = self.mru.iter().rev().find(in_view).or(shown.first()).or(floats.last()).copied();
            self.set_focus(next);
        }
        self.retarget(now);
    }

    // ----- minimizing -----

    /// Minimized windows, oldest first.
    pub fn minimized(&self) -> impl DoubleEndedIterator<Item = WindowId> + '_ {
        self.minimized.iter().map(|minimized| minimized.window)
    }

    /// The minimized windows with the places they go back to. Their pins are
    /// in [`World::snapshot`].
    pub fn minimized_homes(&self) -> Vec<SavedMinimized> {
        self.minimized
            .iter()
            .map(|minimized| SavedMinimized { window: minimized.window, home: minimized.home.clone() })
            .collect()
    }

    /// Gives a minimized window the place, and the pin if it had one, of a
    /// saved window it stands for. `remap` gives the windows that stand for
    /// the saved ones; neighbours that open later need another call.
    pub fn restore_home(&mut self, saved: &SavedMinimized, pins: &[Pin], remap: &HashMap<WindowId, WindowId>) {
        let Some(window) = remap.get(&saved.window).copied().filter(|_| saved.home.is_valid()) else { return };
        let Some(minimized) = self.minimized.iter_mut().find(|minimized| minimized.window == window) else { return };
        minimized.home = saved.home.remapped(remap);
        self.pins.retain(|pin| pin.window != window);
        if let Some(pin) = pins.iter().find(|pin| pin.window == saved.window) {
            self.pins.push(Pin { window, ..*pin });
        }
    }

    /// Counts a minimized window as minimized right after those of `earlier`
    /// and before all others.
    pub fn minimized_after(&mut self, win: WindowId, earlier: &[WindowId]) {
        let Some(index) = self.minimized.iter().position(|minimized| minimized.window == win) else { return };
        let minimized = self.minimized.remove(index);
        let place = self.minimized.iter().take_while(|minimized| earlier.contains(&minimized.window)).count();
        self.minimized.insert(place, minimized);
    }

    pub fn is_minimized(&self, win: WindowId) -> bool {
        self.minimized.iter().any(|minimized| minimized.window == win)
    }

    /// Takes a window out of the layout without closing it; its neighbours
    /// take its space, as when it closes. Returns whether it was minimized.
    /// Minimized like this, bringing back a cleared desk leaves it alone.
    pub fn minimize(&mut self, win: WindowId, now: f64) -> bool {
        if let Some(cleared) = &mut self.cleared {
            cleared.windows.retain(|window| *window != win);
            cleared.later.retain(|(window, _)| *window != win);
        }
        self.hide(win, now)
    }

    /// Minimizes a window, for the user or for clearing the desk.
    fn hide(&mut self, win: WindowId, now: f64) -> bool {
        let Some(home) = self.home_of(win) else { return false };
        self.tree.detach(win);
        if let Some(float) = self.floats.remove(&win) {
            self.last_float.insert(win, float.rect);
        }
        self.minimized.push(Minimized { window: win, home });
        self.left_layout(win, now);
        true
    }

    /// Where a window in the layout is, put so that it can go back there
    /// after its neighbours have changed.
    fn home_of(&self, win: WindowId) -> Option<Home> {
        if let Some(float) = self.floats.get(&win) {
            return Some(Home::Float(float.rect));
        }
        let tile = self.tree.tile_of(win)?;
        let views = self.tree.windows_in(tile);
        if views.len() > 1 {
            return Some(Home::Tab(views.into_iter().filter(|window| *window != win).collect()));
        }
        let Some(parent) = self.tree.parent(tile) else { return Some(Home::Alone) };
        let Node::Split { axis, children, .. } = self.tree.node(parent) else { return Some(Home::Alone) };
        let tiled = |node: NodeId| -> Vec<WindowId> {
            self.tree.windows_in(node).into_iter().filter(|window| !self.tree.is_floating(*window)).collect()
        };
        let index = children.iter().position(|child| *child == tile)?;
        let usable = |child: &&NodeId| self.tree.is_visible(**child) && !tiled(**child).is_empty();
        let (trailing, leading) = match axis {
            Axis::Horizontal => (Side::Right, Side::Left),
            Axis::Vertical => (Side::Bottom, Side::Top),
        };
        // Beside the neighbour before it, or else the one after it.
        let (neighbour, side) = match children[..index].iter().rev().find(usable) {
            Some(before) => (*before, trailing),
            None => match children[index + 1..].iter().find(usable) {
                Some(after) => (*after, leading),
                None => return Some(Home::Alone),
            },
        };
        let share = self.tree.share_of(tile).unwrap_or(0.5);
        Some(Home::Beside { windows: tiled(neighbour), side, share })
    }

    /// Puts a minimized window back where it was and focuses it. Returns
    /// false when it is not minimized.
    pub fn restore(&mut self, win: WindowId, now: f64) -> bool {
        let Some(index) = self.minimized.iter().position(|minimized| minimized.window == win) else { return false };
        let home = self.minimized.remove(index).home;
        self.place_home(win, home);
        if self.tree.is_floating(win) {
            // Floating windows hang over whatever is framed.
            self.relayout();
            self.set_focus(Some(win));
            self.retarget(now);
        } else {
            self.after_move(win, now);
        }
        true
    }

    /// Puts the most recently minimized window back.
    pub fn restore_last(&mut self, now: f64) -> bool {
        match self.minimized.last() {
            Some(minimized) => self.restore(minimized.window, now),
            None => false,
        }
    }

    fn place_home(&mut self, win: WindowId, home: Home) {
        match home {
            Home::Float(rect) => self.add_float(win, Some(rect)),
            Home::Tab(others) => match others.iter().find_map(|window| self.tree.tile_of(*window)) {
                Some(tile) => self.tree.tab(win, tile),
                None => self.dock_new(win),
            },
            Home::Beside { windows, side, share } => {
                let alive: Vec<_> = windows.into_iter().filter(|window| self.tree.tile_of(*window).is_some()).collect();
                // The neighbour as it was, or failing that its window nearest
                // to where this one sat.
                let nearest = if side.is_leading() { alive.first() } else { alive.last() };
                let nearest = nearest.and_then(|window| self.tree.tile_of(*window));
                match self.tree.node_holding(&alive, side.axis()).or(nearest) {
                    Some(target) => {
                        let tile = self.tree.dock(win, target, side);
                        self.tree.set_share(tile, share);
                    }
                    None => self.dock_new(win),
                }
            }
            Home::Alone => self.dock_new(win),
        }
    }

    /// Moves a window to dock beside `target` on `side`.
    pub fn move_window(&mut self, win: WindowId, target: NodeId, side: Side, now: f64) {
        let target = self.tree.resolve(target);
        if self.tree.leaf_of(win) == Some(target) && self.tree.windows_in(target).len() == 1 {
            return;
        }
        self.tree.detach(win);
        self.floats.remove(&win);
        // Detaching may collapse the target's split; resolve finds what replaced it.
        let target = self.tree.resolve(target);
        self.tree.dock(win, target, side);
        self.after_move(win, now);
    }

    /// Keeps a moved window in view and focused.
    fn after_move(&mut self, win: WindowId, now: f64) {
        self.relayout();
        if let Some(leaf) = self.tree.leaf_of(win)
            && !self.overview
            && !self.tree.is_ancestor_or_self(self.framed, leaf)
        {
            let common = self.tree.common_ancestor(self.framed, leaf);
            self.push_frame(common);
        }
        self.set_focus(Some(win));
        self.retarget(now);
    }

    pub fn toggle_float(&mut self, win: WindowId, now: f64) {
        // A pinned window floats on, unpinned.
        if self.is_pinned(win) {
            self.unpin(win, true);
            self.after_pin_change(win, now);
            return;
        }
        if self.tree.is_floating(win) {
            self.tree.detach(win);
            if let Some(float) = self.floats.remove(&win) {
                self.last_float.insert(win, float.rect);
            }
            // Into the framed space, as a new window would go, so it stays in view.
            self.dock_new(win);
        } else if self.contains_window(win) {
            self.tree.detach(win);
            self.relayout();
            self.add_float(win, None);
        }
        self.relayout();
        if let Some(tile) = self.tree.tile_of(win)
            && !self.tree.is_ancestor_or_self(self.framed, tile)
        {
            let common = self.tree.common_ancestor(self.framed, tile);
            self.push_frame(common);
        }
        self.set_focus(Some(win));
        self.retarget(now);
    }

    /// Floats a window: at `rect`, where it floated before, or centred.
    fn add_float(&mut self, win: WindowId, rect: Option<Rect>) {
        let rect = rect.or_else(|| self.last_float.get(&win).copied()).unwrap_or_else(|| self.default_float_rect());
        // The screen may have shrunk or been split since it floated there.
        let rect = fit_on(rect, self.float_room());
        self.floats.insert(win, Float { rect, sized: true });
        self.tree.float(win);
    }

    /// Centred, a bit over half the screen, cascading for each extra window.
    fn default_float_rect(&self) -> Rect {
        let screen = self.screen;
        let off = (self.tree.floats().len() as f64 * 32.0) % 160.0;
        Rect::new(screen.x + screen.w * 0.2 + off, screen.y + screen.h * 0.2 + off, screen.w * 0.6, screen.h * 0.6)
    }

    // ----- clearing the desk -----

    /// Whether Super+D has cleared the desk and some of the windows it
    /// minimized are still waiting to come back.
    pub fn desk_cleared(&self) -> bool {
        self.cleared.as_ref().is_some_and(|cleared| {
            cleared
                .windows
                .iter()
                .chain(cleared.later.iter().map(|(window, _)| window))
                .any(|window| self.is_minimized(*window))
        })
    }

    /// Whether any window is in the layout, tiled or floating.
    pub fn desk_has_windows(&self) -> bool {
        !self.tree.windows_in(self.tree.root()).is_empty()
    }

    /// Clears the desk while anything is on it, else brings back what
    /// clearing it minimized. Returns whether anything changed.
    pub fn toggle_desk(&mut self, now: f64) -> bool {
        if self.desk_has_windows() { self.clear_desk(now) } else { self.bring_back_desk(now) }
    }

    /// Minimizes every window in the layout, tiled and floating, and
    /// remembers them with the layout they came from. Windows already
    /// minimized are not part of it. On a desk cleared already, the windows
    /// that are back or opened since join those waiting, so they all come
    /// back together.
    pub fn clear_desk(&mut self, now: f64) -> bool {
        let windows = self.tree.windows_in(self.tree.root());
        if windows.is_empty() {
            return false;
        }
        if self.desk_cleared()
            && let Some(mut cleared) = self.cleared.take()
        {
            // Back from the strip and still as it was: it keeps its place
            // in the layout. Opened since, or floated or tiled since: it
            // comes back as it is now.
            for window in &windows {
                let floated_then = cleared.layout.floats.iter().any(|(floated, _)| floated == window);
                let known = cleared.windows.contains(window);
                if known && floated_then == self.tree.is_floating(*window) {
                    continue;
                }
                cleared.windows.retain(|candidate| candidate != window);
                cleared.later.push((*window, self.floats.get(window).map(|float| float.rect)));
            }
            // The window worked in since keeps focus when they come back.
            cleared.focus = self.focus.or(cleared.focus);
            let mut mru: Vec<WindowId> =
                cleared.mru.iter().copied().filter(|window| !self.mru.contains(window)).collect();
            mru.extend(self.mru.iter().copied());
            cleared.mru = mru;
            self.cleared = Some(cleared);
        } else {
            self.cleared = Some(ClearedDesk {
                layout: self.snapshot(),
                windows: windows.clone(),
                focus: self.focus,
                mru: self.mru.clone(),
                later: Vec::new(),
            });
        }
        // Floating windows first, then tiles from the last: each tile's home
        // is then beside a neighbour that is still there.
        let (floats, tiles): (Vec<_>, Vec<_>) = windows.into_iter().partition(|window| self.tree.is_floating(*window));
        for window in floats.into_iter().rev().chain(tiles.into_iter().rev()) {
            self.hide(window, now);
        }
        self.overview = false;
        self.retarget(now);
        true
    }

    /// Puts the windows that clearing the desk minimized back into the
    /// layout they came from. Those closed meanwhile are left out; those
    /// restored one by one keep their place in that layout, and windows
    /// opened meanwhile stay, beside it.
    pub fn bring_back_desk(&mut self, now: f64) -> bool {
        let Some(cleared) = self.cleared.take() else { return false };
        let waiting: Vec<WindowId> =
            cleared.windows.iter().copied().filter(|window| self.is_minimized(*window)).collect();
        // Cleared by a later Super+D: back beside the layout, as they were.
        let later: Vec<(WindowId, Option<Rect>)> =
            cleared.later.iter().copied().filter(|(window, _)| self.is_minimized(*window)).collect();
        if waiting.is_empty() && later.is_empty() {
            return false;
        }
        let present = self.tree.windows_in(self.tree.root());
        // Remembered where they were, unless one restored on its own has
        // since been floated or tiled: that one stays as it is now, like a
        // window opened meanwhile.
        let floated_then = |window: &WindowId| cleared.layout.floats.iter().any(|(floated, _)| floated == window);
        let remembered = |window: &WindowId| {
            cleared.windows.contains(window)
                && (!present.contains(window) || floated_then(window) == self.tree.is_floating(*window))
        };
        let remap: HashMap<WindowId, WindowId> = waiting
            .iter()
            .chain(present.iter().filter(|window| remembered(window)))
            .map(|window| (*window, *window))
            .collect();
        // Opened while the desk was clear, with where they float, if they do.
        let opened: Vec<(WindowId, Option<Rect>)> = present
            .iter()
            .filter(|window| !remembered(window))
            .map(|window| (*window, self.floats.get(window).map(|float| float.rect)))
            .chain(later.iter().copied())
            .collect();
        // Restored one by one: they float where they are now.
        let moved: Vec<(WindowId, Rect)> = present
            .iter()
            .filter(|window| remembered(window))
            .filter_map(|window| Some((*window, self.floats.get(window)?.rect)))
            .collect();
        // What happened meanwhile wins: views saved, the window worked in.
        let saved = self.saved.clone();
        let (focus_now, mru_now) = (self.focus, self.mru.clone());
        self.minimized.retain(|minimized| {
            !waiting.contains(&minimized.window) && !later.iter().any(|(window, _)| *window == minimized.window)
        });
        if !self.restore_layout(&cleared.layout, &remap, now) {
            // Our own snapshot always restores; should it not, the windows
            // still get back into the layout.
            for window in waiting {
                self.dock_new(window);
            }
        }
        for (window, rect) in moved {
            if let Some(float) = self.floats.get_mut(&window) {
                float.rect = rect;
            }
        }
        for (window, rect) in &opened {
            match rect {
                Some(rect) => self.add_float(*window, Some(*rect)),
                None => self.dock_new(*window),
            }
        }
        self.relayout();
        // Keep the windows opened meanwhile in view, as when they opened.
        for (window, _) in &opened {
            if let Some(tile) = self.tree.tile_of(*window)
                && !self.tree.is_ancestor_or_self(self.framed, tile)
            {
                let common = self.tree.common_ancestor(self.framed, tile);
                self.push_frame(common);
            }
        }
        // Saved views keep every window they had, minimized ones too, which
        // going to the view brings back.
        self.saved = saved.map(|view| {
            let view = view?;
            let leaves: Vec<NodeId> = view.windows.iter().filter_map(|window| self.tree.leaf_of(*window)).collect();
            let node = leaves
                .iter()
                .copied()
                .reduce(|first, second| self.tree.common_ancestor(first, second))
                .unwrap_or(self.tree.root());
            let windows: Vec<WindowId> = view
                .windows
                .into_iter()
                .filter(|window| self.contains_window(*window) || self.is_minimized(*window))
                .collect();
            (!windows.is_empty()).then_some(SavedView { node, windows })
        });
        let mut mru: Vec<WindowId> = cleared.mru.into_iter().filter(|window| !mru_now.contains(window)).collect();
        mru.extend(mru_now);
        mru.extend(opened.iter().map(|(window, _)| *window));
        let mut seen = std::collections::HashSet::new();
        self.mru = mru.into_iter().filter(|window| self.contains_window(*window) && seen.insert(*window)).collect();
        let focus = focus_now
            .filter(|window| self.contains_window(*window))
            .or(cleared.focus.filter(|window| self.contains_window(*window)))
            .or(self.mru.last().copied());
        self.set_focus(focus);
        self.retarget(now);
        true
    }

    /// Moves a split boundary by a distance in screen pixels.
    pub fn resize_gap(&mut self, split: NodeId, index: usize, pixels: f64, now: f64) -> bool {
        let Some(rect) = self.node_rect(split, self.target_view()) else { return false };
        let Node::Split { axis, .. } = self.tree.node(split) else { return false };
        let size = match axis {
            Axis::Horizontal => rect.w,
            Axis::Vertical => rect.h,
        };
        if size <= 0.0 || !self.tree.resize_gap(split, index, pixels / size) {
            return false;
        }
        self.relayout();
        // Keep the camera on the framed node, which may have changed size.
        let target = self.wanted_view();
        self.camera = Camera { from: target, target, start: now, duration: 0.0, held: None };
        true
    }

    // ----- focus -----

    fn set_focus(&mut self, win: Option<WindowId>) {
        self.focus = win;
        if let Some(window) = win {
            self.mru.retain(|recent| *recent != window);
            self.mru.push(window);
            self.tree.select_tab(window);
            self.tree.raise_float(window);
        }
    }

    /// Focuses the next (or previous) window in layout order, floating
    /// windows last, bringing it into view.
    pub fn cycle(&mut self, forward: bool, now: f64) {
        let all = self.tree.windows_in(self.tree.root());
        if all.is_empty() {
            return;
        }
        let index = self.focus.and_then(|focused| all.iter().position(|window| *window == focused));
        let count = all.len();
        let next = match (index, forward) {
            (Some(index), true) => all[(index + 1) % count],
            (Some(index), false) => all[(index + count - 1) % count],
            (None, _) => all[0],
        };
        self.focus_window(next, now);
    }

    /// Stacks the focused tile's row, or lays its column side by side.
    pub fn toggle_split(&mut self, now: f64) {
        let Some(tile) = self.focus.and_then(|focused| self.tree.tile_of(focused)) else { return };
        let Some(parent) = self.tree.parent(tile) else { return };
        self.tree.toggle_axis(parent);
        self.relayout();
        self.retarget(now);
    }

    /// Change only the selected windows' split, creating their subgroup if needed.
    pub fn toggle_split_windows(&mut self, windows: &[WindowId], now: f64) {
        let Some(group) = self.tree.group_windows(windows) else { return };
        self.tree.toggle_axis(group);
        self.relayout();
        self.retarget(now);
    }

    /// Moves the edges of a window by pixel amounts: `delta_x` moves the edge on
    /// `side_x`, `delta_y` the edge on `side_y`. Tiled windows move the split
    /// boundaries on those sides; floating windows change their rectangle.
    pub fn resize_window(
        &mut self,
        win: WindowId,
        side_x: Side,
        delta_x: f64,
        side_y: Side,
        delta_y: f64,
        now: f64,
    ) -> bool {
        if self.is_pinned(win) {
            return self.resize_pin(win, side_x, delta_x, side_y, delta_y);
        }
        if let Some(float) = self.floats.get(&win).copied() {
            let mut rect = float.rect;
            match side_x {
                Side::Left => {
                    let distance = delta_x.min(rect.w - MIN_FLOAT);
                    rect.x += distance;
                    rect.w -= distance;
                }
                _ => rect.w = (rect.w + delta_x).max(MIN_FLOAT),
            }
            match side_y {
                Side::Top => {
                    let distance = delta_y.min(rect.h - MIN_FLOAT);
                    rect.y += distance;
                    rect.h -= distance;
                }
                _ => rect.h = (rect.h + delta_y).max(MIN_FLOAT),
            }
            self.set_float_rect(win, rect);
            return true;
        }
        let Some(leaf) = self.tree.tile_of(win) else { return false };
        let mut changed = false;
        for (side, distance) in [(side_x, delta_x), (side_y, delta_y)] {
            if distance == 0.0 {
                continue;
            }
            if let Some((split, index)) = self.tree.boundary(leaf, side) {
                changed |= self.resize_gap(split, index, distance, now);
            }
        }
        changed
    }

    /// Moves the dividers around the focused window by pixels: positive `dx`
    /// moves a divider right, positive `dy` down. The divider moved is the one
    /// on the window's right (bottom) when it has a neighbour there, otherwise
    /// the one on its left (top). Either way, the line moves the way the arrow
    /// points; whether the window grows or shrinks follows from that.
    pub fn resize_focused(&mut self, delta_width: f64, delta_height: f64, now: f64) -> bool {
        let Some(win) = self.focus else { return false };
        if let Some(pin) = self.pin_of(win) {
            // Along its edge, as a tile: the boundary after it, or else the one before.
            let (trailing, leading) = match pin.side.axis() {
                Axis::Horizontal => (Side::Bottom, Side::Top),
                Axis::Vertical => (Side::Right, Side::Left),
            };
            let along = if self.pin_neighbour(win, trailing).is_none() && self.pin_neighbour(win, leading).is_some() {
                leading
            } else {
                trailing
            };
            return self.resize_pin(win, along, delta_width, along, delta_height);
        }
        let leaf = self.tree.tile_of(win);
        let pick = |trailing: Side, leading: Side, distance: f64| match leaf {
            Some(tile)
                if self.tree.boundary(tile, trailing).is_none() && self.tree.boundary(tile, leading).is_some() =>
            {
                (leading, distance)
            }
            _ => (trailing, distance),
        };
        let (side_x, delta_x) = pick(Side::Right, Side::Left, delta_width);
        let (side_y, delta_y) = pick(Side::Bottom, Side::Top, delta_height);
        self.resize_window(win, side_x, delta_x, side_y, delta_y, now)
    }

    /// Focuses a window, bringing it into view if it is outside the framed space.
    pub fn focus_window(&mut self, win: WindowId, now: f64) {
        let Some(leaf) = self.tree.leaf_of(win) else { return };
        let was_hidden_tab = !self.tree.shown_windows_in(leaf).contains(&win);
        self.set_focus(Some(win));
        if was_hidden_tab {
            self.relayout();
        }
        if !self.overview && !self.tree.is_floating(win) && !self.tree.is_ancestor_or_self(self.framed, leaf) {
            self.push_frame(leaf);
            self.retarget(now);
        }
    }

    // ----- navigation -----

    fn push_frame(&mut self, node: NodeId) {
        let node = self.visible_ancestor(node);
        self.overview = false;
        if self.framed == node {
            return;
        }
        self.framed = node;
        self.history.truncate(self.history_index + 1);
        self.history.push(node);
        self.history_index = self.history.len() - 1;
    }

    /// Frames a node, recording it in history.
    pub fn frame(&mut self, node: NodeId, now: f64) {
        self.push_frame(self.tree.resolve(node));
        self.focus_inside_framed();
        self.retarget(now);
    }

    /// Frame exactly the tiled selection, instead of its unselected neighbours.
    pub fn frame_windows(&mut self, windows: &[WindowId], now: f64) {
        let Some(group) = self.tree.group_windows(windows) else { return };
        self.relayout();
        self.frame(group, now);
    }

    fn focus_inside_framed(&mut self) {
        let shown = self.tree.shown_windows_in(self.framed);
        if self.focus.is_some_and(|focused| shown.contains(&focused)) {
            return;
        }
        let pick = self.mru.iter().rev().find(|window| shown.contains(window)).copied().or(shown.first().copied());
        if pick.is_some() {
            self.set_focus(pick);
        }
    }

    /// Steps into the child of the framed space that holds the focused window
    /// (or the point, when given in screen coordinates).
    pub fn step_in(&mut self, toward: Option<Point>, now: f64) {
        if self.overview {
            self.overview = false;
            self.retarget(now);
            return;
        }
        let children: Vec<NodeId> = self
            .tree
            .children(self.framed)
            .iter()
            .copied()
            .filter(|child| self.layout.rect(*child).is_some())
            .collect();
        if children.is_empty() {
            return;
        }
        let by_point = toward.and_then(|point| {
            let world = self.xform(self.target_view()).invert_point(point);
            children.iter().copied().find(|child| self.layout.rect(*child).is_some_and(|rect| rect.contains(world)))
        });
        let by_focus = self
            .focus
            .and_then(|focused| self.tree.leaf_of(focused))
            .and_then(|leaf| children.iter().copied().find(|child| self.tree.is_ancestor_or_self(*child, leaf)));
        let child = by_point.or(by_focus).unwrap_or(children[0]);
        self.frame(child, now);
    }

    pub fn step_out(&mut self, now: f64) {
        if self.overview {
            return;
        }
        if let Some(parent) = self.tree.parent(self.framed) {
            self.frame(parent, now);
        }
    }

    /// Frames the neighbouring space in a direction, at the same depth where
    /// possible.
    pub fn neighbour(&mut self, dir: Dir, now: f64) {
        if self.overview {
            return;
        }
        let Some(target) = self.neighbour_of(self.framed, dir) else { return };
        self.frame(target, now);
    }

    fn neighbour_of(&self, from: NodeId, dir: Dir) -> Option<NodeId> {
        let mut cur = from;
        let sibling = loop {
            let parent = self.tree.parent(cur)?;
            if let Node::Split { axis, children, .. } = self.tree.node(parent)
                && *axis == dir.axis()
            {
                let shown: Vec<NodeId> =
                    children.iter().copied().filter(|child| self.layout.rect(*child).is_some()).collect();
                let idx = shown.iter().position(|child| *child == cur)?;
                let next = if dir.forward() {
                    shown.get(idx + 1)
                } else {
                    idx.checked_sub(1).and_then(|index| shown.get(index))
                };
                if let Some(neighbour) = next {
                    break *neighbour;
                }
            }
            cur = parent;
        };
        // Descend toward the depth we started at, staying close to where we were.
        let want = self.tree.depth(from);
        let anchor = self.layout.rect(from)?.center();
        let mut target = sibling;
        while self.tree.depth(target) < want {
            let best = self
                .tree
                .children(target)
                .iter()
                .copied()
                .filter_map(|child| self.layout.rect(child).map(|rect| (child, rect)))
                .min_by(|(_, first), (_, second)| {
                    let first_distance = (first.center().x - anchor.x).powi(2) + (first.center().y - anchor.y).powi(2);
                    let second_distance =
                        (second.center().x - anchor.x).powi(2) + (second.center().y - anchor.y).powi(2);
                    first_distance.total_cmp(&second_distance)
                });
            match best {
                Some((child, _)) => target = child,
                None => break,
            }
        }
        Some(target)
    }

    /// Frames the focused window on its own; doing it again goes back.
    pub fn maximize(&mut self, now: f64) {
        let Some(leaf) = self.focus.and_then(|focused| self.tree.leaf_of(focused)) else { return };
        if self.framed == leaf && !self.overview {
            self.back(now);
        } else {
            self.frame(leaf, now);
        }
    }

    pub fn toggle_overview(&mut self, now: f64) {
        self.overview = !self.overview;
        self.retarget(now);
    }

    pub fn exit_overview(&mut self, now: f64) {
        if self.overview {
            self.overview = false;
            self.retarget(now);
        }
    }

    /// In Overview, a click frames the tile under the pointer and focuses it.
    pub fn click_in_overview(&mut self, point: Point, now: f64) {
        let Some(leaf) = self.leaf_at(point, self.view(now)) else { return };
        self.overview = false;
        if let Some(window) = self.tree.shown_windows_in(leaf).first().copied() {
            self.set_focus(Some(window));
        }
        self.frame(leaf, now);
    }

    pub fn back(&mut self, now: f64) {
        self.travel(-1, now);
    }

    pub fn forward(&mut self, now: f64) {
        self.travel(1, now);
    }

    fn travel(&mut self, delta: isize, now: f64) {
        let mut idx = self.history_index as isize;
        loop {
            idx += delta;
            if idx < 0 || idx as usize >= self.history.len() {
                return;
            }
            let node = self.visible_ancestor(self.tree.resolve(self.history[idx as usize]));
            if node != self.framed || self.overview {
                self.history_index = idx as usize;
                self.overview = false;
                self.framed = node;
                self.focus_inside_framed();
                self.retarget(now);
                return;
            }
        }
    }

    /// Saves the current view in slot 1..=9.
    pub fn save_view(&mut self, slot: usize) {
        let Some(entry) = slot.checked_sub(1).and_then(|index| self.saved.get_mut(index)) else { return };
        let node = if self.overview { self.tree.root() } else { self.framed };
        *entry = Some(SavedView { node, windows: self.tree.windows_in(node) });
    }

    /// Goes to the view saved in slot 1..=9. Returns false when the slot is empty.
    pub fn recall_view(&mut self, slot: usize, now: f64) -> bool {
        let Some(Some(view)) = slot.checked_sub(1).and_then(|index| self.saved.get(index)) else { return false };
        let view = view.clone();
        // Minimized windows still belong to the view: they come back into it.
        // Going to a view never minimizes anything.
        let back: Vec<_> = self.minimized().filter(|window| view.windows.contains(window)).collect();
        for win in back {
            let index =
                self.minimized.iter().position(|minimized| minimized.window == win).expect("listed as minimized");
            let home = self.minimized.remove(index).home;
            self.place_home(win, home);
        }
        self.relayout();
        let mut node = self.tree.resolve(view.node);
        let leaves: Vec<NodeId> = view.windows.iter().filter_map(|window| self.tree.leaf_of(*window)).collect();
        if let Some(first) = leaves.first() {
            let lca = leaves.iter().fold(*first, |ancestor, leaf| self.tree.common_ancestor(ancestor, *leaf));
            if !self.tree.is_ancestor_or_self(node, lca) {
                node = lca;
            }
        }
        self.frame(node, now);
        true
    }

    pub fn has_saved_view(&self, slot: usize) -> bool {
        slot.checked_sub(1).and_then(|index| self.saved.get(index)).is_some_and(|saved| saved.is_some())
    }

    /// The node a saved view would frame now, without going there.
    pub fn saved_view_node(&self, slot: usize) -> Option<NodeId> {
        let view = slot.checked_sub(1).and_then(|index| self.saved.get(index))?.as_ref()?;
        let node = self.visible_ancestor(self.tree.resolve(view.node));
        let lca = view
            .windows
            .iter()
            .filter_map(|window| self.tree.leaf_of(*window))
            .reduce(|first, second| self.tree.common_ancestor(first, second));
        Some(match lca {
            Some(lca) if !self.tree.is_ancestor_or_self(node, lca) => lca,
            _ => node,
        })
    }

    /// Whether `back` (-1) or `forward` (1) would go anywhere.
    pub fn can_travel(&self, delta: isize) -> bool {
        let mut idx = self.history_index as isize;
        loop {
            idx += delta;
            if idx < 0 || idx as usize >= self.history.len() {
                return false;
            }
            let node = self.visible_ancestor(self.tree.resolve(self.history[idx as usize]));
            if node != self.framed || self.overview {
                return true;
            }
        }
    }

    /// Whether the camera has framed this node before, as far as history goes.
    pub fn visited(&self, node: NodeId) -> bool {
        self.history.iter().any(|node_id| self.tree.resolve(*node_id) == node)
    }

    /// Cycles the selected tab of the focused tile.
    pub fn cycle_tab(&mut self, delta: isize) {
        let Some(tile) = self.focus.and_then(|focused| self.tree.tile_of(focused)) else { return };
        let Node::Tile { views, selected } = self.tree.node(tile) else { return };
        let count = views.len() as isize;
        let next = views[((*selected as isize + delta).rem_euclid(count)) as usize];
        self.set_focus(Some(next));
    }

    /// Takes in another world's windows, its tree side by side to the right
    /// of this one with the given shares, each keeping its layout. Floats
    /// keep their screen positions, minimized windows stay minimized, and
    /// empty saved view slots take the other world's views. The camera then
    /// shows everything. Used when a screen's areas are combined.
    pub fn absorb(&mut self, other: World, shares: (f64, f64), now: f64) {
        let focus = self.focus;
        let mut mru = self.mru.clone();
        mru.retain(|window| !other.mru.contains(window));
        mru.splice(0..0, other.mru.iter().copied());
        let (theirs, their_floats) = without_desktop(other.tree.snapshot());
        let mut root = self.tree.snapshot();
        if !their_floats.is_empty() {
            add_desktop_floats(&mut root, &their_floats);
        }
        if let Some(theirs) = theirs {
            let shares = (shares.0.max(f64::EPSILON), shares.1.max(f64::EPSILON));
            root = crate::tree::LayoutNode::Split {
                axis: Axis::Horizontal,
                children: vec![root, theirs],
                weights: vec![shares.0, shares.1],
            };
        }
        let mine = self.snapshot();
        let theirs_snapshot = other.snapshot();
        let snapshot = LayoutSnapshot {
            root,
            floats: mine.floats.iter().chain(&theirs_snapshot.floats).copied().collect(),
            framed: Vec::new(),
            pins: mine.pins.iter().chain(&theirs_snapshot.pins).copied().collect(),
            saved: (0..self.saved.len())
                .map(|index| {
                    let own = mine.saved.get(index).filter(|windows| !windows.is_empty());
                    own.or_else(|| theirs_snapshot.saved.get(index)).cloned().unwrap_or_default()
                })
                .collect(),
        };
        let remap: HashMap<WindowId, WindowId> = self
            .tree
            .windows_in(self.tree.root())
            .into_iter()
            .chain(other.tree.windows_in(other.tree.root()))
            .map(|window| (window, window))
            .collect();
        if self.restore_layout(&snapshot, &remap, now) {
            self.tree.share_removed_space = self.settings.share_removed_space;
        } else {
            // Not expected; the windows still come over, docked anew.
            for window in other.tree.windows_in(other.tree.root()) {
                let placement = if other.tree.is_floating(window) { Placement::Float } else { Placement::Dock };
                self.add_window(window, placement, now);
            }
        }
        // Minimized windows are out of the tree, so the snapshot left their pins out.
        self.pins.extend(other.pins.iter().filter(|pin| other.is_minimized(pin.window)));
        self.last_float.extend(other.last_float);
        self.minimized.extend(other.minimized);
        self.mru = mru.into_iter().filter(|window| self.tree.leaf_of(*window).is_some()).collect();
        self.set_focus(
            focus.or_else(|| self.mru.last().copied()).filter(|window| self.tree.leaf_of(*window).is_some()),
        );
        self.framed = self.tree.root();
        self.history = vec![self.framed];
        self.history_index = 0;
        self.overview = false;
        self.retarget(now);
    }
}

fn dir_side(dir: Dir) -> Side {
    match dir {
        Dir::Left => Side::Left,
        Dir::Right => Side::Right,
        Dir::Up => Side::Top,
        Dir::Down => Side::Bottom,
    }
}

/// Where a pinned window floats once unpinned: where it floated (or was
/// shown) before it was pinned, with the size it has now across its edge.
fn unpinned_rect(pin: &Pin, pinned: Rect) -> Rect {
    let base = pin.float.or(pin.before).unwrap_or(pinned);
    match pin.side.axis() {
        Axis::Horizontal => Rect::new(base.x, base.y, pinned.w, base.h),
        Axis::Vertical => Rect::new(base.x, base.y, base.w, pinned.h),
    }
}

/// `rect` moved wholly onto `screen`, no larger than it. An empty screen
/// (not known yet) leaves it as it is.
fn fit_on(rect: Rect, screen: Rect) -> Rect {
    if screen.w <= 0.0 || screen.h <= 0.0 || screen.contains_rect(&rect) {
        return rect;
    }
    let (width, height) = (rect.w.min(screen.w), rect.h.min(screen.h));
    let left = rect.x.clamp(screen.x, screen.right() - width);
    let top = rect.y.clamp(screen.y, screen.bottom() - height);
    Rect::new(left, top, width, height)
}

/// A snapshot without its Desktop node, and the floats that node held.
fn without_desktop(node: crate::tree::LayoutNode) -> (Option<crate::tree::LayoutNode>, Vec<WindowId>) {
    use crate::tree::LayoutNode;
    match node {
        LayoutNode::Desktop { floats, .. } => (None, floats),
        LayoutNode::Tile { .. } => (Some(node), Vec::new()),
        LayoutNode::Split { axis, children, weights } => {
            let mut floats = Vec::new();
            let mut kept = Vec::new();
            let mut kept_weights = Vec::new();
            for (child, weight) in children.into_iter().zip(weights) {
                let (child, child_floats) = without_desktop(child);
                floats.extend(child_floats);
                if let Some(child) = child {
                    kept.push(child);
                    kept_weights.push(weight);
                }
            }
            let node = match kept.len() {
                0 => None,
                1 => kept.pop(),
                _ => Some(LayoutNode::Split { axis, children: kept, weights: kept_weights }),
            };
            (node, floats)
        }
    }
}

fn add_desktop_floats(node: &mut crate::tree::LayoutNode, extra: &[WindowId]) -> bool {
    use crate::tree::LayoutNode;
    match node {
        LayoutNode::Desktop { floats, .. } => {
            floats.extend_from_slice(extra);
            true
        }
        LayoutNode::Tile { .. } => false,
        LayoutNode::Split { children, .. } => children.iter_mut().any(|child| add_desktop_floats(child, extra)),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test setup and assertions should fail immediately on unexpected errors")]
mod tests {
    use super::*;

    fn world() -> World {
        World::new(Settings { gap: 0.0, animation: 0.0, ..Settings::default() }, Rect::new(0.0, 0.0, 1600.0, 900.0))
    }

    fn rect_of(world: &World, win: WindowId) -> Rect {
        world.placements(world.view(1e9)).into_iter().find(|placement| placement.window == win).unwrap().rect
    }

    #[test]
    fn first_window_fills_the_screen() {
        let mut world = world();
        world.add_window(WindowId(1), Placement::Dock, 0.0);
        assert_eq!(world.focus(), Some(WindowId(1)));
        assert!(rect_of(&world, WindowId(1)).approx_eq(&Rect::new(0.0, 0.0, 1600.0, 900.0), 1e-6));
    }

    #[test]
    fn windows_split_along_the_longer_side() {
        let mut world = world();
        world.add_window(WindowId(1), Placement::Dock, 0.0);
        world.add_window(WindowId(2), Placement::Dock, 0.0);
        assert!(rect_of(&world, WindowId(2)).approx_eq(&Rect::new(800.0, 0.0, 800.0, 900.0), 1e-6));
        world.add_window(WindowId(3), Placement::Dock, 0.0);
        assert!(rect_of(&world, WindowId(3)).approx_eq(&Rect::new(800.0, 450.0, 800.0, 450.0), 1e-6));
    }

    #[test]
    fn stepping_in_and_out() {
        let mut world = world();
        world.add_window(WindowId(1), Placement::Dock, 0.0);
        world.add_window(WindowId(2), Placement::Dock, 0.0);
        world.add_window(WindowId(3), Placement::Dock, 0.0);
        let root = world.tree().root();
        // Focus is on 3, inside the right column.
        world.step_in(None, 0.0);
        let col = world.framed();
        assert_eq!(world.tree().parent(col), Some(root));
        assert!(rect_of(&world, WindowId(3)).approx_eq(&Rect::new(0.0, 450.0, 1600.0, 450.0), 1e-6));
        world.step_in(None, 0.0);
        assert!(rect_of(&world, WindowId(3)).approx_eq(&Rect::new(0.0, 0.0, 1600.0, 900.0), 1e-6));
        world.step_out(0.0);
        assert_eq!(world.framed(), col);
        world.step_out(0.0);
        assert_eq!(world.framed(), root);
    }

    #[test]
    fn panning_keeps_the_framed_depth() {
        let mut world = world();
        world.add_window(WindowId(1), Placement::Dock, 0.0);
        world.add_window(WindowId(2), Placement::Dock, 0.0);
        world.add_window(WindowId(3), Placement::Dock, 0.0);
        let root = world.tree().root();
        let first_tile = world.tree().tile_of(WindowId(1)).unwrap();
        let second_tile = world.tree().tile_of(WindowId(2)).unwrap();
        let third_tile = world.tree().tile_of(WindowId(3)).unwrap();
        let column = world.tree().parent(third_tile).unwrap();
        let (left, top_right) = (Point::new(0.25, 0.5), Point::new(0.75, 0.25));
        assert_eq!(world.leaf_at_unit(top_right), Some(second_tile));
        assert_eq!(world.leaf_at_unit(Point::new(1.5, 0.5)), None);
        assert_eq!(world.pan_target(Point::new(2.0, 2.0)), None);

        assert_eq!(world.pan_target(left), Some(root));
        world.frame(third_tile, 0.0);
        assert_eq!(world.pan_target(top_right), Some(second_tile));
        // The left half is a window one level up: it is framed on its own.
        assert_eq!(world.pan_target(left), Some(first_tile));
        world.frame(column, 0.0);
        assert_eq!(world.pan_target(Point::new(0.75, 0.9)), Some(column));
        assert_eq!(world.pan_target(left), Some(first_tile));
    }

    #[test]
    fn neighbours_keep_depth() {
        let mut world = world();
        world.add_window(WindowId(1), Placement::Dock, 0.0);
        world.add_window(WindowId(2), Placement::Dock, 0.0);
        world.add_window(WindowId(3), Placement::Dock, 0.0);
        let first_tile = world.tree().tile_of(WindowId(1)).unwrap();
        let third_tile = world.tree().tile_of(WindowId(3)).unwrap();
        let second_tile = world.tree().tile_of(WindowId(2)).unwrap();
        world.frame(first_tile, 0.0);
        world.neighbour(Dir::Right, 0.0);
        // From the left half we land on the right column, then go down to 3.
        assert_eq!(world.tree().parent(second_tile), Some(world.framed()));
        world.frame(second_tile, 0.0);
        world.neighbour(Dir::Down, 0.0);
        assert_eq!(world.framed(), third_tile);
        world.neighbour(Dir::Left, 0.0);
        assert_eq!(world.framed(), first_tile);
        assert_eq!(world.focus(), Some(WindowId(1)));
    }

    #[test]
    fn held_camera_follows_and_cancels() {
        let mut world = World::new(
            Settings { gap: 0.0, animation: 0.2, ..Settings::default() },
            Rect::new(0.0, 0.0, 1600.0, 900.0),
        );
        world.add_window(WindowId(1), Placement::Dock, 0.0);
        world.add_window(WindowId(2), Placement::Dock, 0.0);
        let first_tile = world.tree().tile_of(WindowId(1)).unwrap();
        let second_tile = world.tree().tile_of(WindowId(2)).unwrap();
        world.frame(first_tile, 0.0);
        world.finish_animation();
        let start = world.view(1.0);
        let before = world.navigation();

        world.neighbour(Dir::Right, 1.0);
        let target = world.target_view();
        world.hold_camera(0.5);
        // Held views do not move with time.
        assert!(world.view(1.0).approx_eq(&world.view(5.0), 1e-9));
        assert!(world.view(5.0).approx_eq(&start.zoom_lerp(&target, 0.5), 1e-9));
        assert!(world.is_animating(5.0));

        // Cancelled: framing and focus go back, the camera glides home.
        world.restore_navigation(before.clone(), 5.0);
        assert_eq!(world.framed(), first_tile);
        assert_eq!(world.focus(), Some(WindowId(1)));
        assert!(world.view(5.0).approx_eq(&start.zoom_lerp(&target, 0.5), 1e-9));
        assert!(world.view(10.0).approx_eq(&start, 1e-9));
        // History did not keep the abandoned step.
        world.forward(10.0);
        assert_eq!(world.framed(), first_tile);

        // Let go far enough: the move finishes from where it was held.
        world.neighbour(Dir::Right, 20.0);
        world.hold_camera(0.75);
        world.release_camera(20.0);
        assert_eq!(world.framed(), second_tile);
        assert!(world.view(20.0).approx_eq(&start.zoom_lerp(&target, 0.75), 1e-9));
        assert!(world.is_animating(20.01));
        assert!(world.view(20.0 + 0.05).approx_eq(&target, 1e-9));
    }

    #[test]
    fn history_and_saved_views() {
        let mut world = world();
        world.add_window(WindowId(1), Placement::Dock, 0.0);
        world.add_window(WindowId(2), Placement::Dock, 0.0);
        let root = world.tree().root();
        let first_tile = world.tree().tile_of(WindowId(1)).unwrap();
        let second_tile = world.tree().tile_of(WindowId(2)).unwrap();
        world.frame(first_tile, 0.0);
        world.save_view(1);
        world.frame(second_tile, 0.0);
        assert_eq!(world.saved_view_node(1), Some(first_tile));
        assert_eq!(world.saved_view_node(2), None);
        assert!(world.visited(first_tile) && world.visited(second_tile));
        assert!(world.can_travel(-1) && !world.can_travel(1));
        world.back(0.0);
        assert_eq!(world.framed(), first_tile);
        world.back(0.0);
        assert_eq!(world.framed(), root);
        assert!(!world.can_travel(-1) && world.can_travel(1));
        world.forward(0.0);
        assert_eq!(world.framed(), first_tile);
        world.frame(second_tile, 0.0);
        assert!(world.recall_view(1, 0.0));
        assert_eq!(world.framed(), first_tile);
        assert!(!world.recall_view(2, 0.0));
    }

    #[test]
    fn saved_view_survives_its_node_being_removed() {
        let mut world = world();
        world.add_window(WindowId(1), Placement::Dock, 0.0);
        world.add_window(WindowId(2), Placement::Dock, 0.0);
        world.add_window(WindowId(3), Placement::Dock, 0.0);
        let col = world.tree().parent(world.tree().tile_of(WindowId(3)).unwrap()).unwrap();
        world.frame(col, 0.0);
        world.save_view(4);
        world.remove_window(WindowId(2), 0.0);
        world.frame(world.tree().root(), 0.0);
        world.recall_view(4, 0.0);
        assert_eq!(world.framed(), world.tree().tile_of(WindowId(3)).unwrap());
    }

    #[test]
    fn removing_the_framed_window_reframes_upward() {
        let mut world = world();
        world.add_window(WindowId(1), Placement::Dock, 0.0);
        world.add_window(WindowId(2), Placement::Dock, 0.0);
        world.frame(world.tree().tile_of(WindowId(2)).unwrap(), 0.0);
        world.remove_window(WindowId(2), 0.0);
        assert_eq!(world.focus(), Some(WindowId(1)));
        assert!(rect_of(&world, WindowId(1)).approx_eq(&Rect::new(0.0, 0.0, 1600.0, 900.0), 1e-6));
    }

    #[test]
    fn new_window_beside_a_framed_leaf_widens_the_frame() {
        let mut world = world();
        world.add_window(WindowId(1), Placement::Dock, 0.0);
        world.add_window(WindowId(2), Placement::Dock, 0.0);
        let first_tile = world.tree().tile_of(WindowId(1)).unwrap();
        world.frame(first_tile, 0.0);
        world.add_window(WindowId(3), Placement::Dock, 0.0);
        let third_tile = world.tree().tile_of(WindowId(3)).unwrap();
        assert!(world.tree().is_ancestor_or_self(world.framed(), third_tile));
        let on_screen = world.screen();
        assert!(on_screen.contains_rect(&rect_of(&world, WindowId(3))));
    }

    #[test]
    fn floating_window_keeps_the_frame() {
        let mut world = world();
        world.add_window(WindowId(1), Placement::Dock, 0.0);
        world.add_window(WindowId(2), Placement::Dock, 0.0);
        let first_tile = world.tree().tile_of(WindowId(1)).unwrap();
        world.frame(first_tile, 0.0);
        world.add_window(WindowId(3), Placement::Float, 0.0);
        assert_eq!(world.framed(), first_tile);
        assert_eq!(world.focus(), Some(WindowId(3)));
        world.focus_window(WindowId(1), 0.0);
        world.focus_window(WindowId(3), 0.0);
        assert_eq!(world.framed(), first_tile);
    }

    #[test]
    fn a_float_centres_over_a_rectangle_and_stays_on_screen() {
        let mut world = world();
        world.add_window(WindowId(1), Placement::Float, 0.0);
        world.size_float(WindowId(1), 200.0, 100.0);
        let screen = world.screen();
        let over = Rect::new(screen.x + screen.w / 2.0, screen.y, screen.w / 2.0, screen.h);
        world.centre_float_over(WindowId(1), over);
        let rect = world.float_rect(WindowId(1)).unwrap();
        assert_eq!((rect.w, rect.h), (200.0, 100.0));
        assert_eq!(rect.x + rect.w / 2.0, over.x + over.w / 2.0);
        assert_eq!(rect.y + rect.h / 2.0, over.y + over.h / 2.0);
        // A parent at the edge: the dialog stays wholly on the screen.
        let corner = Rect::new(screen.right() - 40.0, screen.bottom() - 40.0, 80.0, 80.0);
        world.centre_float_over(WindowId(1), corner);
        let rect = world.float_rect(WindowId(1)).unwrap();
        assert!(screen.contains_rect(&rect), "{rect:?} in {screen:?}");
        assert_eq!((rect.w, rect.h), (200.0, 100.0));
    }

    #[test]
    fn overview_shows_everything_and_click_goes_in() {
        let mut world = world();
        world.add_window(WindowId(1), Placement::Dock, 0.0);
        world.add_window(WindowId(2), Placement::Dock, 0.0);
        let second_tile = world.tree().tile_of(WindowId(2)).unwrap();
        world.frame(second_tile, 0.0);
        world.toggle_overview(0.0);
        assert!(world.view(1.0).approx_eq(&Rect::UNIT, 1e-9));
        world.click_in_overview(Point::new(100.0, 100.0), 1.0);
        assert!(!world.in_overview());
        assert_eq!(world.framed(), world.tree().tile_of(WindowId(1)).unwrap());
        assert_eq!(world.focus(), Some(WindowId(1)));
    }

    #[test]
    fn grown_floats_keep_their_centre_on_screen() {
        let mut world = world();
        world.add_window(WindowId(1), Placement::Float, 0.0);
        world.size_float(WindowId(1), 400.0, 300.0);
        let before = world.float_rect(WindowId(1)).unwrap();
        world.grow_float(WindowId(1), 600.0, 200.0);
        let after = world.float_rect(WindowId(1)).unwrap();
        // Wider as asked, never shorter, same centre.
        assert_eq!((after.w, after.h), (600.0, 300.0));
        assert!((after.x + after.w / 2.0 - (before.x + before.w / 2.0)).abs() < 1e-9);
        // Larger than the screen: kept on it.
        let screen = world.screen();
        world.grow_float(WindowId(1), 1e6, 1e6);
        let huge = world.float_rect(WindowId(1)).unwrap();
        assert_eq!((huge.x, huge.y, huge.w, huge.h), (screen.x, screen.y, screen.w, screen.h));
    }

    #[test]
    fn floats_fit_a_smaller_screen() {
        let mut world = world();
        let screen = world.screen();
        world.add_window(WindowId(1), Placement::Float, 0.0);
        world.set_float_rect(WindowId(1), Rect::new(screen.x + 40.0, screen.y + 20.0, screen.w - 80.0, 300.0));
        // Split in two: the window was wider than the left half.
        let half = Rect::new(screen.x, screen.y, screen.w / 2.0, screen.h);
        world.set_screen(half);
        let fitted = world.float_rect(WindowId(1)).unwrap();
        assert!(half.contains_rect(&fitted), "{fitted:?} on {half:?}");
        assert_eq!((fitted.w, fitted.h), (half.w, 300.0));
        // A window that still fits keeps its place.
        world.set_float_rect(WindowId(1), Rect::new(half.x + 10.0, half.y + 10.0, 100.0, 100.0));
        world.set_screen(Rect::new(half.x, half.y, half.w - 1.0, half.h));
        assert_eq!(world.float_rect(WindowId(1)), Some(Rect::new(half.x + 10.0, half.y + 10.0, 100.0, 100.0)));
    }

    #[test]
    fn floats_hang_anywhere_in_their_room() {
        let mut world = world();
        let screen = world.screen();
        world.add_window(WindowId(1), Placement::Float, 0.0);
        let wide = Rect::new(screen.x + 40.0, screen.y + 20.0, screen.w - 80.0, 300.0);
        world.set_float_rect(WindowId(1), wide);
        // Split in two, the float room still the whole screen: it stays put.
        let half = Rect::new(screen.x, screen.y, screen.w / 2.0, screen.h);
        world.set_rooms(half, Some(screen));
        assert_eq!(world.float_rect(WindowId(1)), Some(wide));
        assert!(!world.fit_float(WindowId(1)), "within its room");
        assert_eq!(world.room_for(WindowRole::Floating), screen);
        assert_eq!(world.room_for(WindowRole::Tiled), half);
        // A float restored from minimized fits the room, not the area.
        world.minimize(WindowId(1), 0.0);
        world.restore(WindowId(1), 1.0);
        assert_eq!(world.float_rect(WindowId(1)), Some(wide));
        // New floats still open in their own area.
        world.add_window(WindowId(2), Placement::Float, 2.0);
        let fresh = world.float_rect(WindowId(2)).unwrap();
        assert!(half.contains_rect(&fresh), "{fresh:?} in {half:?}");
        // Without the room, floats come back to the area.
        world.set_rooms(half, None);
        let fitted = world.float_rect(WindowId(1)).unwrap();
        assert!(half.contains_rect(&fitted), "{fitted:?} on {half:?}");
        // Combined again: the float keeps its place on the whole screen.
        world.set_float_rect(WindowId(1), wide);
        world.set_rooms(half, Some(screen));
        world.set_rooms(screen, None);
        assert_eq!(world.float_rect(WindowId(1)), Some(wide));
    }

    #[test]
    fn a_float_partly_off_screen_stays_there_when_the_room_changes() {
        let mut world = world();
        let screen = world.screen();
        world.add_window(WindowId(1), Placement::Float, 0.0);
        let hanging = Rect::new(screen.x - 50.0, screen.y + 100.0, 200.0, 100.0);
        world.set_float_rect(WindowId(1), hanging);
        // The bar takes the top edge, then gives it up again.
        world.set_screen(Rect::new(screen.x, screen.y + 34.0, screen.w, screen.h - 34.0));
        world.set_screen(screen);
        assert_eq!(world.float_rect(WindowId(1)), Some(hanging));
        // A room it no longer reaches at all brings it back.
        world.set_screen(Rect::new(screen.x + 400.0, screen.y, screen.w - 400.0, screen.h));
        let fitted = world.float_rect(WindowId(1)).unwrap();
        assert!(world.screen().contains_rect(&fitted), "{fitted:?}");
    }

    #[test]
    fn fitting_a_float_pulls_it_back_on_screen() {
        let mut world = world();
        let screen = world.screen();
        world.add_window(WindowId(1), Placement::Float, 0.0);
        world.set_float_rect(WindowId(1), Rect::new(screen.x - 50.0, screen.y + 10.0, 200.0, 100.0));
        assert!(world.fit_float(WindowId(1)));
        assert_eq!(world.float_rect(WindowId(1)), Some(Rect::new(screen.x, screen.y + 10.0, 200.0, 100.0)));
        assert!(!world.fit_float(WindowId(1)), "already on screen");
    }

    #[test]
    fn restored_floats_fit_the_screen_they_return_to() {
        let mut world = world();
        let screen = world.screen();
        world.add_window(WindowId(1), Placement::Float, 0.0);
        world.set_float_rect(WindowId(1), Rect::new(screen.right() - 300.0, screen.y, 250.0, 100.0));
        world.minimize(WindowId(1), 0.0);
        let half = Rect::new(screen.x, screen.y, screen.w / 2.0, screen.h);
        world.set_screen(half);
        world.restore(WindowId(1), 1.0);
        let rect = world.float_rect(WindowId(1)).unwrap();
        assert!(half.contains_rect(&rect), "{rect:?} on {half:?}");
    }

    #[test]
    fn floats_hang_above_the_layout() {
        let mut world = world();
        world.add_window(WindowId(1), Placement::Dock, 0.0);
        world.add_window(WindowId(2), Placement::Float, 0.0);
        assert!(!world.tree().desktop_visible());
        assert!(rect_of(&world, WindowId(1)).approx_eq(&Rect::new(0.0, 0.0, 1600.0, 900.0), 1e-6));
        assert!(world.float_needs_size(WindowId(2)));
        world.size_float(WindowId(2), 400.0, 300.0);
        assert!(rect_of(&world, WindowId(2)).approx_eq(&Rect::new(600.0, 300.0, 400.0, 300.0), 1e-6));
        // Zooming does not move floating windows.
        world.frame(world.tree().tile_of(WindowId(1)).unwrap(), 0.0);
        assert!(rect_of(&world, WindowId(2)).approx_eq(&Rect::new(600.0, 300.0, 400.0, 300.0), 1e-6));
        // Docking and floating again returns it to where it was.
        world.toggle_float(WindowId(2), 0.0);
        assert!(!world.tree().is_floating(WindowId(2)));
        // Docked, it shares the screen with the other window instead of
        // landing beside the framed space, out of view.
        assert!(rect_of(&world, WindowId(2)).approx_eq(&Rect::new(800.0, 0.0, 800.0, 900.0), 1e-6));
        assert!(rect_of(&world, WindowId(1)).approx_eq(&Rect::new(0.0, 0.0, 800.0, 900.0), 1e-6));
        world.toggle_float(WindowId(2), 0.0);
        assert!(rect_of(&world, WindowId(2)).approx_eq(&Rect::new(600.0, 300.0, 400.0, 300.0), 1e-6));
        let placements = world.placements(world.view(1.0));
        assert_eq!(placements.last().unwrap().window, WindowId(2), "floats come last, on top");
    }

    #[test]
    fn closing_a_window_focuses_a_floating_one_left_in_view() {
        // The last tile closes: the floating window still on screen takes focus.
        let mut world = world();
        world.add_window(WindowId(1), Placement::Dock, 0.0);
        world.add_window(WindowId(2), Placement::Float, 0.0);
        world.focus_window(WindowId(1), 0.0);
        world.remove_window(WindowId(1), 0.0);
        assert_eq!(world.focus(), Some(WindowId(2)));

        // Closing a floating window returns to the one used before it, not
        // to the tile underneath.
        let mut world = self::world();
        world.add_window(WindowId(1), Placement::Dock, 0.0);
        world.add_window(WindowId(2), Placement::Float, 0.0);
        world.add_window(WindowId(3), Placement::Float, 0.0);
        world.remove_window(WindowId(3), 0.0);
        assert_eq!(world.focus(), Some(WindowId(2)));
    }

    #[test]
    fn resizing_tiles_and_floats() {
        let mut world = world();
        world.add_window(WindowId(1), Placement::Dock, 0.0);
        world.add_window(WindowId(2), Placement::Dock, 0.0);
        // Focus is on 2 (right half), which has no right neighbour: moving the
        // divider right moves its left edge, so it shrinks.
        assert!(world.resize_focused(100.0, 0.0, 0.0));
        assert!(rect_of(&world, WindowId(2)).approx_eq(&Rect::new(900.0, 0.0, 700.0, 900.0), 1e-6));
        assert!(rect_of(&world, WindowId(1)).approx_eq(&Rect::new(0.0, 0.0, 900.0, 900.0), 1e-6));
        // Moving it left again grows it back.
        assert!(world.resize_focused(-100.0, 0.0, 0.0));
        assert!(rect_of(&world, WindowId(2)).approx_eq(&Rect::new(800.0, 0.0, 800.0, 900.0), 1e-6));
        // Nothing above or below: height cannot change.
        assert!(!world.resize_focused(0.0, 50.0, 0.0));
        world.add_window(WindowId(3), Placement::Float, 0.0);
        world.size_float(WindowId(3), 400.0, 300.0);
        world.resize_window(WindowId(3), Side::Left, -100.0, Side::Bottom, 50.0, 0.0);
        assert!(rect_of(&world, WindowId(3)).approx_eq(&Rect::new(500.0, 300.0, 500.0, 350.0), 1e-6));
    }

    #[test]
    fn cycling_and_split_toggle() {
        let mut world = world();
        world.add_window(WindowId(1), Placement::Dock, 0.0);
        world.add_window(WindowId(2), Placement::Dock, 0.0);
        world.add_window(WindowId(3), Placement::Dock, 0.0);
        world.cycle(true, 0.0);
        assert_eq!(world.focus(), Some(WindowId(1)));
        world.cycle(false, 0.0);
        assert_eq!(world.focus(), Some(WindowId(3)));
        // 2 and 3 are stacked in the right column; toggling lays them side by side.
        world.toggle_split(0.0);
        assert!(rect_of(&world, WindowId(3)).approx_eq(&Rect::new(1200.0, 0.0, 400.0, 900.0), 1e-6));
    }

    #[test]
    fn camera_animates_then_settles() {
        let mut world = World::new(Settings { gap: 0.0, ..Settings::default() }, Rect::new(0.0, 0.0, 1600.0, 900.0));
        world.add_window(WindowId(1), Placement::Dock, 0.0);
        world.add_window(WindowId(2), Placement::Dock, 0.0);
        world.frame(world.tree().tile_of(WindowId(2)).unwrap(), 10.0);
        assert!(world.is_animating(10.1));
        let mid = world.view(10.1);
        assert!(mid.w < 1.0 && mid.w > 0.5);
        assert!(!world.is_animating(11.0));
        assert!(world.view(11.0).approx_eq(&Rect::new(0.5, 0.0, 0.5, 1.0), 1e-9));
    }

    #[test]
    fn drop_targets_by_position() {
        let mut world = world();
        world.add_window(WindowId(1), Placement::Dock, 0.0);
        world.add_window(WindowId(2), Placement::Dock, 0.0);
        let first_tile = world.tree().tile_of(WindowId(1)).unwrap();
        let second_tile = world.tree().tile_of(WindowId(2)).unwrap();
        let view = world.view(1.0);
        // Middle of the left tile: become its tab.
        assert_eq!(world.drop_target(Point::new(400.0, 450.0), WindowId(2), view), Some(DropTarget::Tab(first_tile)));
        // Near its bottom edge: dock below it.
        assert_eq!(
            world.drop_target(Point::new(400.0, 850.0), WindowId(2), view),
            Some(DropTarget::Edge(first_tile, Side::Bottom))
        );
        // Over its own lone tile: nothing.
        assert_eq!(world.drop_target(Point::new(1200.0, 450.0), WindowId(2), view), None);
        // At the very edge of the screen: beside everything.
        let root = world.tree().root();
        assert_eq!(
            world.drop_target(Point::new(1595.0, 450.0), WindowId(1), view),
            Some(DropTarget::Edge(root, Side::Right))
        );
        let _ = second_tile;
    }

    #[test]
    fn dropping_rearranges() {
        let mut world = world();
        world.add_window(WindowId(1), Placement::Dock, 0.0);
        world.add_window(WindowId(2), Placement::Dock, 0.0);
        world.add_window(WindowId(3), Placement::Dock, 0.0);
        let first_tile = world.tree().tile_of(WindowId(1)).unwrap();
        world.apply_drop(WindowId(3), DropTarget::Tab(first_tile), 0.0);
        world.tree().check_invariants();
        assert_eq!(world.tree().windows_in(first_tile), vec![WindowId(1), WindowId(3)]);
        assert_eq!(world.focus(), Some(WindowId(3)));
        assert!(rect_of(&world, WindowId(3)).approx_eq(&Rect::new(0.0, 28.0, 800.0, 872.0), 1e-6));
        let strips = world.tab_strips(world.view(1.0));
        assert_eq!(strips.len(), 1);
        assert_eq!(strips[0].selected, 1);
        world.apply_drop(WindowId(3), DropTarget::Edge(first_tile, Side::Top), 0.0);
        world.tree().check_invariants();
        assert!(rect_of(&world, WindowId(3)).approx_eq(&Rect::new(0.0, 0.0, 800.0, 450.0), 1e-6));
        world.apply_drop(WindowId(3), DropTarget::Float, 0.0);
        assert!(world.tree().is_floating(WindowId(3)));
    }

    #[test]
    fn keyboard_moves() {
        let mut world = world();
        world.add_window(WindowId(1), Placement::Dock, 0.0);
        world.add_window(WindowId(2), Placement::Dock, 0.0);
        // [1 | 2], focus 2. Moving 2 left swaps them.
        world.move_focused(Dir::Left, 0.0);
        assert!(rect_of(&world, WindowId(2)).approx_eq(&Rect::new(0.0, 0.0, 800.0, 900.0), 1e-6));
        // Moving it up at the top edge docks it above everything.
        world.move_focused(Dir::Up, 0.0);
        world.tree().check_invariants();
        assert!(rect_of(&world, WindowId(2)).approx_eq(&Rect::new(0.0, 0.0, 1600.0, 450.0), 1e-6));
        assert!(rect_of(&world, WindowId(1)).approx_eq(&Rect::new(0.0, 450.0, 1600.0, 450.0), 1e-6));
    }

    #[test]
    fn tabs_cycle() {
        let mut world = world();
        world.add_window(WindowId(1), Placement::Dock, 0.0);
        let tile = world.tree().tile_of(WindowId(1)).unwrap();
        world.tree.tab(WindowId(2), tile);
        world.relayout();
        world.focus_window(WindowId(1), 0.0);
        assert_eq!(world.tree().shown_windows_in(tile), vec![WindowId(1)]);
        world.cycle_tab(1);
        assert_eq!(world.focus(), Some(WindowId(2)));
        world.cycle_tab(1);
        assert_eq!(world.focus(), Some(WindowId(1)));
        assert_eq!(world.tree().shown_windows_in(tile), vec![WindowId(1)]);
    }

    fn rects(world: &World) -> Vec<(WindowId, Rect)> {
        let mut out: Vec<_> =
            world.placements(world.view(1e9)).into_iter().map(|placement| (placement.window, placement.rect)).collect();
        out.sort_by_key(|(window, _)| *window);
        out
    }

    fn same_rects(first: &[(WindowId, Rect)], second: &[(WindowId, Rect)]) -> bool {
        first.len() == second.len()
            && first.iter().zip(second).all(|((first_window, first_rect), (second_window, second_rect))| {
                first_window == second_window && first_rect.approx_eq(second_rect, 1e-6)
            })
    }

    /// [1 | [2 / [3 | 4]]], with the column resized off centre.
    fn four() -> World {
        let mut world = world();
        for number in 1..=4 {
            world.add_window(WindowId(number), Placement::Dock, 0.0);
        }
        let (split, index) = world.tree().boundary(world.tree().tile_of(WindowId(1)).unwrap(), Side::Right).unwrap();
        assert!(world.resize_gap(split, index, 160.0, 0.0));
        world
    }

    #[test]
    fn minimizing_gives_the_space_away_and_restoring_takes_it_back() {
        let mut world = four();
        let before = rects(&world);
        world.focus_window(WindowId(3), 0.0);
        assert!(world.minimize(WindowId(3), 0.0));
        world.tree().check_invariants();
        assert!(world.is_minimized(WindowId(3)));
        assert!(!world.contains_window(WindowId(3)));
        assert!(rects(&world).iter().all(|(window, _)| *window != WindowId(3)));
        // Its neighbour takes the space, and focus moves on.
        assert!(rect_of(&world, WindowId(4)).approx_eq(&Rect::new(960.0, 450.0, 640.0, 450.0), 1e-6));
        assert_ne!(world.focus(), Some(WindowId(3)));
        assert!(world.restore(WindowId(3), 0.0));
        world.tree().check_invariants();
        assert!(!world.is_minimized(WindowId(3)));
        assert_eq!(world.focus(), Some(WindowId(3)));
        assert!(same_rects(&rects(&world), &before), "{:?}\nvs {before:?}", rects(&world));
    }

    /// Reopens `old` in a new world under other ids, its minimized windows
    /// first, as a resumed session does.
    fn reopened(old: &World, count: u64) -> World {
        let snapshot = old.snapshot();
        let homes = old.minimized_homes();
        let mut world = world();
        let mut remap = HashMap::new();
        let mut order: Vec<u64> = (1..=count).collect();
        order.sort_by_key(|number| !old.is_minimized(WindowId(*number)));
        for number in order {
            let live = WindowId(number + 10);
            remap.insert(WindowId(number), live);
            world.add_window(live, Placement::Dock, 0.0);
            if old.is_minimized(WindowId(number)) {
                world.minimize(live, 0.0);
            } else {
                let shown: HashMap<_, _> = remap
                    .iter()
                    .filter(|(_, live)| !world.is_minimized(**live))
                    .map(|(old, live)| (*old, *live))
                    .collect();
                assert!(world.restore_layout(&snapshot, &shown, 0.0));
            }
            for home in &homes {
                world.restore_home(home, &snapshot.pins, &remap);
            }
        }
        world
    }

    #[test]
    fn a_minimized_tile_keeps_its_place_in_another_session() {
        let mut old = four();
        let before = rects(&old);
        assert!(old.minimize(WindowId(3), 0.0));
        let mut world = reopened(&old, 4);
        assert!(world.is_minimized(WindowId(13)));
        assert!(world.restore(WindowId(13), 0.0));
        world.tree().check_invariants();
        for (window, rect) in before {
            let now = rect_of(&world, WindowId(window.0 + 10));
            assert!(now.approx_eq(&rect, 1e-6), "{window:?}: {now:?} vs {rect:?}");
        }
    }

    #[test]
    fn a_minimized_tab_goes_back_to_its_tile_in_another_session() {
        let mut old = four();
        let tile = old.tree().tile_of(WindowId(1)).unwrap();
        old.apply_drop(WindowId(3), DropTarget::Tab(tile), 0.0);
        assert_eq!(old.tree().tile_of(WindowId(3)), old.tree().tile_of(WindowId(1)));
        assert!(old.minimize(WindowId(3), 0.0));
        let mut world = reopened(&old, 4);
        assert!(world.restore(WindowId(13), 0.0));
        assert_eq!(world.tree().tile_of(WindowId(13)), world.tree().tile_of(WindowId(11)));
    }

    #[test]
    fn a_minimized_float_or_pin_keeps_its_place_in_another_session() {
        let mut old = four();
        let rect = Rect::new(100.0, 120.0, 500.0, 300.0);
        for window in [WindowId(2), WindowId(3)] {
            old.toggle_float(window, 0.0);
            old.set_float_rect(window, rect);
        }
        assert!(old.toggle_pin(WindowId(3), 0.0));
        let pinned = rect_of(&old, WindowId(3));
        assert!(old.minimize(WindowId(2), 0.0));
        assert!(old.minimize(WindowId(3), 0.0));
        let mut world = reopened(&old, 4);
        assert!(world.restore(WindowId(12), 0.0));
        assert_eq!(world.float_rect(WindowId(12)), Some(rect));
        assert!(world.restore(WindowId(13), 0.0));
        assert!(world.is_pinned(WindowId(13)));
        assert!(rect_of(&world, WindowId(13)).approx_eq(&pinned, 1e-6));
    }

    #[test]
    fn minimized_windows_keep_their_order_whenever_they_arrive() {
        let order = [WindowId(1), WindowId(2), WindowId(3)];
        for arrivals in [[1, 2, 3], [3, 2, 1], [2, 3, 1], [3, 1, 2]] {
            let mut world = four();
            // Minimized by the user meanwhile, so more recently.
            assert!(world.minimize(WindowId(4), 0.0));
            for window in arrivals {
                let index = usize::try_from(window - 1).unwrap();
                assert!(world.minimize(WindowId(window), 0.0));
                world.minimized_after(WindowId(window), &order[..index]);
            }
            let expected = [order.as_slice(), &[WindowId(4)]].concat();
            assert_eq!(world.minimized().collect::<Vec<_>>(), expected, "{arrivals:?}");
        }
    }

    #[test]
    fn restoring_rebuilds_a_split_that_collapsed() {
        let mut world = four();
        let before = rects(&world);
        // Without 2, its column collapses and [3 | 4] joins the top row.
        world.minimize(WindowId(2), 0.0);
        world.tree().check_invariants();
        assert_eq!(world.tree().children(world.tree().root()).len(), 4, "desktop, 1, 3, 4");
        world.restore(WindowId(2), 0.0);
        world.tree().check_invariants();
        assert!(same_rects(&rects(&world), &before), "{:?}\nvs {before:?}", rects(&world));
    }

    #[test]
    fn restoring_after_the_neighbour_closed_still_finds_a_place() {
        let mut world = four();
        world.minimize(WindowId(4), 0.0);
        world.remove_window(WindowId(3), 0.0);
        world.restore(WindowId(4), 0.0);
        world.tree().check_invariants();
        assert!(world.contains_window(WindowId(4)));
        assert_eq!(world.focus(), Some(WindowId(4)));
    }

    #[test]
    fn tabs_and_floats_go_back_where_they_were() {
        let mut world = world();
        world.add_window(WindowId(1), Placement::Dock, 0.0);
        let tile = world.tree().tile_of(WindowId(1)).unwrap();
        world.apply_drop(WindowId(2), DropTarget::Tab(tile), 0.0);
        world.add_window(WindowId(3), Placement::Float, 0.0);
        let float = Rect::new(100.0, 120.0, 400.0, 300.0);
        world.set_float_rect(WindowId(3), float);
        world.minimize(WindowId(2), 0.0);
        world.minimize(WindowId(3), 0.0);
        assert_eq!(world.tree().windows_in(tile), vec![WindowId(1)]);
        assert!(world.tree().floats().is_empty());
        assert_eq!(world.minimized().collect::<Vec<_>>(), vec![WindowId(2), WindowId(3)]);
        let framed = world.framed();
        assert!(world.restore_last(0.0));
        assert_eq!(world.float_rect(WindowId(3)), Some(float));
        assert_eq!(world.framed(), framed, "a floating window does not move the camera");
        assert!(world.restore_last(0.0));
        assert_eq!(world.tree().windows_in(tile), vec![WindowId(1), WindowId(2)]);
        assert!(!world.restore_last(0.0));
        world.tree().check_invariants();
    }

    #[test]
    fn clearing_the_desk_minimizes_everything_and_brings_it_back_as_it_was() {
        let mut world = four();
        world.add_window(WindowId(5), Placement::Float, 0.0);
        let float = Rect::new(100.0, 120.0, 400.0, 300.0);
        world.set_float_rect(WindowId(5), float);
        world.focus_window(WindowId(2), 0.0);
        let before = rects(&world);
        assert!(world.toggle_desk(0.0));
        world.tree().check_invariants();
        assert!(world.desk_cleared());
        assert!(rects(&world).is_empty());
        assert_eq!(world.minimized().count(), 5);
        assert_eq!(world.focus(), None);
        assert!(world.toggle_desk(0.0));
        world.tree().check_invariants();
        assert!(!world.desk_cleared());
        assert_eq!(world.minimized().count(), 0);
        assert!(same_rects(&rects(&world), &before), "{:?}\nvs {before:?}", rects(&world));
        assert_eq!(world.focus(), Some(WindowId(2)));
    }

    #[test]
    fn bringing_the_desk_back_leaves_earlier_minimized_windows_alone() {
        let mut world = four();
        world.minimize(WindowId(3), 0.0);
        world.toggle_desk(0.0);
        assert_eq!(world.minimized().count(), 4);
        world.toggle_desk(0.0);
        assert!(world.is_minimized(WindowId(3)));
        assert_eq!(world.minimized().collect::<Vec<_>>(), vec![WindowId(3)]);
        assert!(world.contains_window(WindowId(1)) && world.contains_window(WindowId(4)));
    }

    #[test]
    fn a_clear_desk_with_nothing_on_it_does_nothing() {
        let mut world = world();
        assert!(!world.toggle_desk(0.0));
        assert!(!world.desk_cleared());
    }

    #[test]
    fn bringing_the_desk_back_after_changes_meanwhile() {
        let mut world = four();
        let before = rects(&world);
        world.toggle_desk(0.0);
        // One closes, one comes back on its own and a new one opens.
        world.remove_window(WindowId(4), 0.0);
        assert!(world.restore(WindowId(2), 0.0));
        world.add_window(WindowId(9), Placement::Dock, 0.0);
        assert!(world.desk_cleared(), "1 and 3 are still waiting");
        assert!(world.toggle_desk(0.0), "2 and 9 are cleared too");
        assert_eq!(world.minimized().count(), 4);
        assert!(world.toggle_desk(0.0));
        world.tree().check_invariants();
        assert!(!world.desk_cleared());
        for window in [1, 2, 3, 9] {
            assert!(world.contains_window(WindowId(window)), "{window} is back");
        }
        assert!(!world.contains_window(WindowId(4)));
        assert_eq!(world.minimized().count(), 0);
        assert_eq!(world.focus(), Some(WindowId(9)), "the newest window keeps focus");
        let framed = world.tree().windows_in(world.framed());
        assert!(framed.contains(&WindowId(9)) && framed.contains(&WindowId(1)), "all in view: {framed:?}");
        // 1 keeps its column; 2 and 3 share theirs as before, without 4.
        let one = before.iter().find(|(window, _)| *window == WindowId(1)).unwrap().1;
        assert!(rect_of(&world, WindowId(1)).w < one.w + 1e-6);
    }

    #[test]
    fn bringing_the_desk_back_keeps_what_changed_meanwhile() {
        let mut world = four();
        world.focus_window(WindowId(1), 0.0);
        world.save_view(1);
        world.minimize(WindowId(4), 0.0);
        world.toggle_desk(0.0);
        // Back on its own and floated, then worked in.
        world.restore(WindowId(2), 0.0);
        world.toggle_float(WindowId(2), 0.0);
        world.focus_window(WindowId(2), 0.0);
        world.save_view(2);
        assert!(world.toggle_desk(0.0), "2 is cleared too");
        assert!(world.is_minimized(WindowId(2)));
        assert!(world.toggle_desk(0.0));
        world.tree().check_invariants();
        assert!(world.tree().is_floating(WindowId(2)), "stays floating");
        assert_eq!(world.focus(), Some(WindowId(2)), "the window worked in keeps focus");
        assert!(world.has_saved_view(2), "a view saved meanwhile stays");
        assert!(world.is_minimized(WindowId(4)));
        // The earlier view still holds the window minimized before, and
        // going there brings it back.
        assert!(world.recall_view(1, 0.0));
        assert!(world.contains_window(WindowId(4)));
    }

    #[test]
    fn a_window_opened_on_a_cleared_desk_is_cleared_and_comes_back_with_the_rest() {
        let mut world = world();
        world.add_window(WindowId(1), Placement::Dock, 0.0);
        assert!(world.toggle_desk(0.0));
        assert!(world.toggle_desk(0.0));
        assert!(world.contains_window(WindowId(1)), "back");
        assert!(world.toggle_desk(0.0));
        world.add_window(WindowId(2), Placement::Dock, 0.0);
        assert!(world.toggle_desk(0.0), "clears the new window");
        assert!(world.is_minimized(WindowId(1)) && world.is_minimized(WindowId(2)));
        assert!(!world.desk_has_windows());
        assert!(world.toggle_desk(0.0), "both come back");
        world.tree().check_invariants();
        assert!(world.contains_window(WindowId(1)) && world.contains_window(WindowId(2)));
        assert_eq!(world.minimized().count(), 0);
        assert!(!world.desk_cleared());
    }

    #[test]
    fn a_window_restored_on_a_cleared_desk_is_cleared_again_in_its_place() {
        let mut world = four();
        let before = rects(&world);
        world.toggle_desk(0.0);
        assert!(world.restore(WindowId(2), 0.0));
        assert!(world.toggle_desk(0.0), "2 is on the desk, so it is cleared");
        assert_eq!(world.minimized().count(), 4);
        assert!(world.toggle_desk(0.0));
        assert!(same_rects(&rects(&world), &before), "{:?}\nvs {before:?}", rects(&world));
    }

    #[test]
    fn windows_minimized_by_hand_do_not_come_back_with_the_desk() {
        let mut world = four();
        world.toggle_desk(0.0);
        // Restored, then minimized by hand.
        assert!(world.restore(WindowId(2), 0.0));
        assert!(world.minimize(WindowId(2), 0.0));
        // Opened, cleared with the desk, restored and minimized by hand.
        world.add_window(WindowId(9), Placement::Dock, 0.0);
        assert!(world.toggle_desk(0.0));
        assert!(world.restore(WindowId(9), 0.0));
        assert!(world.minimize(WindowId(9), 0.0));
        assert!(world.toggle_desk(0.0));
        world.tree().check_invariants();
        assert!(world.is_minimized(WindowId(2)) && world.is_minimized(WindowId(9)));
        for window in [1, 3, 4] {
            assert!(world.contains_window(WindowId(window)), "{window} is back");
        }
    }

    #[test]
    fn a_window_floating_when_cleared_later_floats_where_it_was() {
        let mut world = four();
        world.toggle_desk(0.0);
        world.add_window(WindowId(9), Placement::Float, 0.0);
        let rect = world.floats.get(&WindowId(9)).unwrap().rect;
        assert!(world.toggle_desk(0.0));
        assert!(world.toggle_desk(0.0));
        assert!(world.tree().is_floating(WindowId(9)));
        assert!(world.floats.get(&WindowId(9)).unwrap().rect.approx_eq(&rect, 1e-9));
    }

    #[test]
    fn a_desk_whose_windows_all_came_back_is_cleared_again() {
        let mut world = four();
        world.toggle_desk(0.0);
        for window in 1..=4 {
            world.restore(WindowId(window), 0.0);
        }
        assert!(!world.desk_cleared());
        assert!(world.toggle_desk(0.0), "clears again");
        assert_eq!(world.minimized().count(), 4);
    }

    #[test]
    fn going_to_a_saved_view_brings_its_minimized_windows_back() {
        let mut world = four();
        let column = world.tree().parent(world.tree().tile_of(WindowId(2)).unwrap()).unwrap();
        world.frame(column, 0.0);
        world.save_view(1);
        world.minimize(WindowId(2), 0.0);
        world.minimize(WindowId(1), 0.0);
        world.frame(world.tree().tile_of(WindowId(4)).unwrap(), 0.0);
        assert!(world.recall_view(1, 0.0));
        world.tree().check_invariants();
        assert!(!world.is_minimized(WindowId(2)), "part of the view: restored");
        assert!(world.is_minimized(WindowId(1)), "not part of the view: stays out");
        assert_eq!(world.tree().windows_in(world.framed()), vec![WindowId(2), WindowId(3), WindowId(4)]);
    }

    #[test]
    fn dropping_a_minimized_window_restores_it_there() {
        let mut world = four();
        world.minimize(WindowId(1), 0.0);
        let fourth_tile = world.tree().tile_of(WindowId(4)).unwrap();
        world.apply_drop(WindowId(1), DropTarget::Edge(fourth_tile, Side::Right), 0.0);
        world.tree().check_invariants();
        assert!(!world.is_minimized(WindowId(1)));
        assert_eq!(world.tree().parent(world.tree().tile_of(WindowId(1)).unwrap()), world.tree().parent(fourth_tile));
        assert_eq!(world.focus(), Some(WindowId(1)));
    }

    #[test]
    fn closing_a_minimized_window_forgets_it() {
        let mut world = four();
        world.minimize(WindowId(2), 0.0);
        world.remove_window(WindowId(2), 0.0);
        assert!(!world.is_minimized(WindowId(2)));
        assert!(!world.restore(WindowId(2), 0.0));
        assert!(!world.minimize(WindowId(2), 0.0));
    }

    /// Docking and closing never leave a split directly inside one along the
    /// same axis; restoring must not either.
    fn assert_no_nested_same_axis(tree: &Tree) {
        for node_id in tree.subtree(tree.root()) {
            if let Node::Split { axis, children, .. } = tree.node(node_id) {
                for child in children {
                    assert!(
                        !matches!(tree.node(*child), Node::Split { axis: child_axis, .. } if child_axis == axis),
                        "split {child:?} nested in split {node_id:?} along the same axis"
                    );
                }
            }
        }
    }

    #[test]
    fn restoring_beside_a_row_does_not_nest_a_row_in_it() {
        let mut world = world();
        // [1 | [2 / 3] | 4]
        let desktop = world.tree().desktop();
        let first_tile = world.tree.dock(WindowId(1), desktop, Side::Right);
        let second_tile = world.tree.dock(WindowId(2), first_tile, Side::Right);
        world.tree.dock(WindowId(3), second_tile, Side::Bottom);
        let column = world.tree().parent(second_tile).unwrap();
        world.tree.dock(WindowId(4), column, Side::Right);
        world.relayout();
        // 4 remembers the column [2 / 3] as its neighbour.
        world.minimize(WindowId(4), 0.0);
        // Then 2 and 3 end up side by side in the top row: [1 | 2 | 3].
        world.tree.detach(WindowId(3));
        let second_tile = world.tree().tile_of(WindowId(2)).unwrap();
        world.tree.dock(WindowId(3), second_tile, Side::Right);
        world.relayout();
        world.restore(WindowId(4), 0.0);
        world.tree().check_invariants();
        assert_no_nested_same_axis(world.tree());
        assert_eq!(world.tree().children(world.tree().root()).len(), 5, "desktop, 1, 2, 3, 4 in one row");
    }

    #[test]
    fn random_minimizing_keeps_every_window() {
        let mut seed: u64 = 7;
        let mut next = |limit: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((seed >> 33) % limit as u64) as usize
        };
        for _ in 0..50 {
            let mut world = world();
            let mut count = 0;
            for _ in 0..40 {
                match next(6) {
                    0 | 1 => {
                        count += 1;
                        let placement = if next(4) == 0 { Placement::Float } else { Placement::Dock };
                        world.add_window(WindowId(count), placement, 0.0);
                    }
                    2 | 3 if count > 0 => {
                        world.minimize(WindowId(1 + next(count as usize) as u64), 0.0);
                    }
                    _ => {
                        let out: Vec<_> = world.minimized().collect();
                        if !out.is_empty() {
                            assert!(world.restore(out[next(out.len())], 0.0));
                        }
                    }
                }
                world.tree().check_invariants();
                let mut all = world.tree().windows_in(world.tree().root());
                all.extend(world.minimized());
                all.sort();
                assert_eq!(all, (1..=count).map(WindowId).collect::<Vec<_>>());
            }
        }
    }

    #[test]
    fn absorbing_puts_the_other_tree_beside_and_shows_everything() {
        let mut left =
            World::new(Settings { gap: 0.0, animation: 0.0, ..Settings::default() }, Rect::new(0.0, 0.0, 800.0, 900.0));
        left.add_window(WindowId(1), Placement::Dock, 0.0);
        left.add_window(WindowId(2), Placement::Dock, 0.0);
        let mut right = World::new(
            Settings { gap: 0.0, animation: 0.0, ..Settings::default() },
            Rect::new(800.0, 0.0, 800.0, 900.0),
        );
        right.add_window(WindowId(3), Placement::Dock, 0.0);
        right.add_window(WindowId(4), Placement::Float, 0.0);
        right.set_float_rect(WindowId(4), Rect::new(900.0, 100.0, 300.0, 200.0));
        right.add_window(WindowId(5), Placement::Dock, 0.0);
        right.minimize(WindowId(5), 0.0);
        right.save_view(2);
        let (one, two) = (rect_of(&left, WindowId(1)), rect_of(&left, WindowId(2)));
        left.set_screen(Rect::new(0.0, 0.0, 1600.0, 900.0));
        left.absorb(right, (0.5, 0.5), 0.0);
        left.tree().check_invariants();
        assert_eq!(left.framed(), left.tree().root());
        assert_eq!(left.focus(), Some(WindowId(2)));
        // Each side keeps its layout, in its own half.
        assert!(rect_of(&left, WindowId(1)).approx_eq(&one, 1e-6));
        assert!(rect_of(&left, WindowId(2)).approx_eq(&two, 1e-6));
        assert!(rect_of(&left, WindowId(3)).approx_eq(&Rect::new(800.0, 0.0, 800.0, 900.0), 1e-6));
        assert_eq!(left.float_rect(WindowId(4)), Some(Rect::new(900.0, 100.0, 300.0, 200.0)));
        assert!(left.is_minimized(WindowId(5)));
        assert!(left.has_saved_view(2));
        assert!(left.restore(WindowId(5), 0.0));
    }

    #[test]
    fn absorbing_an_empty_world_changes_nothing_but_the_view() {
        let mut left = world();
        left.add_window(WindowId(1), Placement::Dock, 0.0);
        left.add_window(WindowId(2), Placement::Dock, 0.0);
        left.focus_window(WindowId(1), 0.0);
        left.maximize(0.0);
        let before = left.tree().snapshot();
        left.absorb(world(), (0.5, 0.5), 0.0);
        assert_eq!(format!("{:?}", left.tree().snapshot()), format!("{before:?}"));
        assert_eq!(left.framed(), left.tree().root());
        assert_eq!(left.focus(), Some(WindowId(1)));
    }

    #[test]
    fn absorbing_into_an_empty_world_takes_the_other_layout() {
        let mut left = world();
        let mut right = world();
        right.add_window(WindowId(1), Placement::Dock, 0.0);
        right.add_window(WindowId(2), Placement::Dock, 0.0);
        left.absorb(right, (0.5, 0.5), 0.0);
        left.tree().check_invariants();
        assert_eq!(left.focus(), Some(WindowId(2)));
        assert_eq!(left.tree().windows_in(left.tree().root()).len(), 2);
    }

    #[test]
    fn taking_absorbed_windows_out_again_leaves_the_own_layout() {
        // A screen's areas wait combined while no screen is there, then
        // split up again: the first area keeps what it had.
        let mut left = world();
        left.add_window(WindowId(1), Placement::Dock, 0.0);
        left.add_window(WindowId(2), Placement::Dock, 0.0);
        left.add_window(WindowId(3), Placement::Dock, 0.0);
        let before = format!("{:?}", left.tree().snapshot());
        let mut right = world();
        right.add_window(WindowId(4), Placement::Dock, 0.0);
        right.add_window(WindowId(5), Placement::Dock, 0.0);
        let theirs = right.snapshot();
        left.absorb(right, (0.5, 0.5), 0.0);
        for window in [WindowId(4), WindowId(5)] {
            left.remove_window(window, 0.0);
        }
        left.tree().check_invariants();
        assert_eq!(format!("{:?}", left.tree().snapshot()), before);

        let mut again = world();
        let remap = [WindowId(4), WindowId(5)].into_iter().map(|window| (window, window)).collect();
        assert!(again.restore_layout(&theirs, &remap, 0.0));
        assert_eq!(format!("{:?}", again.tree().snapshot()), format!("{:?}", theirs.root));
    }

    /// Windows 1 | 2 side by side on a 1600x900 screen, with 2 pinned.
    fn pinned_right() -> World {
        let mut world = world();
        world.add_window(WindowId(1), Placement::Dock, 0.0);
        world.add_window(WindowId(2), Placement::Dock, 0.0);
        assert!(world.toggle_pin(WindowId(2), 0.0));
        world
    }

    #[test]
    fn a_pinned_window_takes_a_strip_and_the_layout_the_rest() {
        let world = pinned_right();
        assert!(world.tree().is_floating(WindowId(2)));
        assert_eq!(world.pin_of(WindowId(2)).map(|pin| pin.side), Some(Side::Right));
        // As wide as it was.
        assert!(rect_of(&world, WindowId(2)).approx_eq(&Rect::new(800.0, 0.0, 800.0, 900.0), 1e-6));
        assert!(rect_of(&world, WindowId(1)).approx_eq(&Rect::new(0.0, 0.0, 800.0, 900.0), 1e-6));
    }

    #[test]
    fn a_pinned_window_stays_on_screen_while_the_layout_zooms() {
        let mut world = pinned_right();
        world.add_window(WindowId(3), Placement::Dock, 0.0);
        let pinned = rect_of(&world, WindowId(2));
        world.step_in(None, 0.0);
        assert!(rect_of(&world, WindowId(2)).approx_eq(&pinned, 1e-6));
        world.toggle_overview(0.0);
        assert!(rect_of(&world, WindowId(2)).approx_eq(&pinned, 1e-6));
    }

    #[test]
    fn a_pinned_window_moves_to_another_edge_and_resizes() {
        let mut world = pinned_right();
        world.move_focused(Dir::Left, 0.0);
        assert_eq!(world.pin_of(WindowId(2)).map(|pin| pin.side), Some(Side::Left));
        let before = rect_of(&world, WindowId(2)).w;
        world.resize_focused(100.0, 0.0, 0.0);
        assert!((rect_of(&world, WindowId(2)).w - before - 100.0).abs() < 1e-6);
        assert!(rect_of(&world, WindowId(1)).x > rect_of(&world, WindowId(2)).right() - 1e-6);
        // Not past what the layout keeps, nor below the narrowest strip.
        world.resize_focused(10_000.0, 0.0, 0.0);
        assert!((rect_of(&world, WindowId(2)).w - 1600.0 * (1.0 - LAYOUT_KEEPS)).abs() < 1e-6);
        world.resize_focused(-10_000.0, 0.0, 0.0);
        assert!((rect_of(&world, WindowId(2)).w - MIN_PIN).abs() < 1e-6);
        assert_eq!(world.nearest_side(Point::new(800.0, 880.0)), Side::Bottom);
        assert!(world.move_pin(WindowId(2), Side::Bottom, 0.0));
        assert!((rect_of(&world, WindowId(2)).w - 1600.0).abs() < 1e-6);
        // As tall as it was, within what the layout keeps.
        assert!((rect_of(&world, WindowId(2)).h - 900.0 * (1.0 - LAYOUT_KEEPS)).abs() < 1e-6);
    }

    #[test]
    fn a_pin_keeps_its_width_through_a_move_to_the_top_and_back() {
        let mut world = pinned_right();
        world.resize_focused(200.0, 0.0, 0.0);
        let width = rect_of(&world, WindowId(2)).w;
        assert!((width - 600.0).abs() < 1e-6);
        assert!(world.move_pin(WindowId(2), Side::Top, 0.0));
        assert!(world.move_pin(WindowId(2), Side::Right, 0.0));
        assert!((rect_of(&world, WindowId(2)).w - width).abs() < 1e-6);
    }

    #[test]
    fn unpinning_keeps_a_resize_made_while_pinned() {
        // Tiled: back in its place, as wide as its strip was.
        let mut world = pinned_right();
        world.resize_focused(200.0, 0.0, 0.0);
        world.toggle_pin(WindowId(2), 0.0);
        assert!(rect_of(&world, WindowId(2)).approx_eq(&Rect::new(1000.0, 0.0, 600.0, 900.0), 1e-6));
        assert!(rect_of(&world, WindowId(1)).approx_eq(&Rect::new(0.0, 0.0, 1000.0, 900.0), 1e-6));
        // Floating: where it floated, as tall as it was and as wide as its strip.
        world.toggle_float(WindowId(2), 0.0);
        let floated = world.float_rect(WindowId(2)).unwrap();
        world.toggle_pin(WindowId(2), 0.0);
        world.resize_focused(100.0, 0.0, 0.0);
        world.toggle_pin(WindowId(2), 0.0);
        let unpinned = world.float_rect(WindowId(2)).unwrap();
        assert!(!world.is_pinned(WindowId(2)));
        assert!((unpinned.w - floated.w + 100.0).abs() < 1e-6, "{unpinned:?} from {floated:?}");
        assert!((unpinned.h - floated.h).abs() < 1e-6 && (unpinned.y - floated.y).abs() < 1e-6);
    }

    #[test]
    fn a_dragged_pin_stays_pinned_to_the_nearest_edge() {
        let mut world = pinned_right();
        let view = world.view(0.0);
        let target = |world: &World, left: f64, top: f64| world.drop_target(Point::new(left, top), WindowId(2), view);
        assert_eq!(target(&world, 300.0, 450.0), Some(DropTarget::Pin(Side::Left)));
        assert_eq!(target(&world, 1300.0, 450.0), Some(DropTarget::Pin(Side::Right)));
        assert_eq!(target(&world, 800.0, 20.0), Some(DropTarget::Pin(Side::Top)));
        // Over the layout too: moving it does not unpin it.
        assert_eq!(target(&world, 500.0, 450.0), Some(DropTarget::Pin(Side::Left)));
        let preview = world.drop_preview(DropTarget::Pin(Side::Left), WindowId(2), view).unwrap();
        assert!(preview.approx_eq(&Rect::new(0.0, 0.0, 800.0, 900.0), 1e-6));
        world.apply_drop(WindowId(2), DropTarget::Pin(Side::Left), 0.0);
        assert_eq!(world.pin_of(WindowId(2)).map(|pin| pin.side), Some(Side::Left));
        assert!((rect_of(&world, WindowId(2)).w - 800.0).abs() < 1e-6);
    }

    #[test]
    fn a_window_below_another_pins_to_the_bottom_and_back() {
        let mut world = world();
        world.add_window(WindowId(1), Placement::Dock, 0.0);
        world.add_window(WindowId(2), Placement::Dock, 0.0);
        world.move_window(WindowId(2), world.tree().tile_of(WindowId(1)).unwrap(), Side::Bottom, 0.0);
        let before = rect_of(&world, WindowId(2));
        assert!(world.toggle_pin(WindowId(2), 0.0));
        assert_eq!(world.pin_of(WindowId(2)).map(|pin| pin.side), Some(Side::Bottom));
        assert!(rect_of(&world, WindowId(2)).approx_eq(&before, 1e-6));
        // Made taller while pinned, it comes back taller.
        world.resize_focused(0.0, -100.0, 0.0);
        world.toggle_pin(WindowId(2), 0.0);
        assert!(rect_of(&world, WindowId(2)).approx_eq(&Rect::new(0.0, 350.0, 1600.0, 550.0), 1e-6));
    }

    #[test]
    fn unpinning_beside_a_framed_window_keeps_the_screen_as_it_was() {
        let mut world = world();
        for window in 1..=3 {
            world.add_window(WindowId(window), Placement::Dock, 0.0);
        }
        world.toggle_pin(WindowId(3), 0.0);
        // Zoomed in on window 1; its old neighbour 2 is off screen.
        world.frame(world.tree().tile_of(WindowId(1)).unwrap(), 0.0);
        let (pinned, framed) = (rect_of(&world, WindowId(3)), rect_of(&world, WindowId(1)));
        world.toggle_pin(WindowId(3), 0.0);
        assert!(world.tree().tile_of(WindowId(3)).is_some());
        assert!(
            rect_of(&world, WindowId(3)).approx_eq(&pinned, 1e-6),
            "{:?} was {pinned:?}",
            rect_of(&world, WindowId(3))
        );
        assert!(
            rect_of(&world, WindowId(1)).approx_eq(&framed, 1e-6),
            "{:?} was {framed:?}",
            rect_of(&world, WindowId(1))
        );
        assert!(!world.screen().intersects(&rect_of(&world, WindowId(2))));
    }

    #[test]
    fn a_window_dropped_on_a_pinned_one_is_pinned_beside_it() {
        let mut world = pinned_right();
        let view = world.view(0.0);
        let pinned = rect_of(&world, WindowId(2));
        let below = Point::new(pinned.center().x, pinned.y + pinned.h * 0.75);
        let target = world.drop_target(below, WindowId(1), view);
        assert_eq!(target, Some(DropTarget::PinBeside(WindowId(2), Side::Bottom)));
        let preview = world.drop_preview(target.unwrap(), WindowId(1), view).unwrap();
        assert!(preview.approx_eq(&Rect::new(800.0, 450.0, 800.0, 450.0), 1e-6));
        world.apply_drop(WindowId(1), target.unwrap(), 0.0);
        assert_eq!(world.pin_of(WindowId(1)).map(|pin| pin.side), Some(Side::Right));
        assert!(rect_of(&world, WindowId(2)).approx_eq(&Rect::new(800.0, 0.0, 800.0, 450.0), 1e-6));
        assert!(rect_of(&world, WindowId(1)).approx_eq(&Rect::new(800.0, 450.0, 800.0, 450.0), 1e-6));
    }

    #[test]
    fn closing_a_maximized_window_goes_back_to_the_view_before() {
        let mut world = world();
        world.add_window(WindowId(1), Placement::Dock, 0.0);
        world.add_window(WindowId(2), Placement::Dock, 0.0);
        let before = (rect_of(&world, WindowId(1)), world.framed);
        world.maximize(0.0);
        assert_eq!(Some(world.framed), world.tree().tile_of(WindowId(2)));
        world.remove_window(WindowId(2), 0.0);
        // Window 1 fills the screen as the only one left, but from the view
        // that held both, not framed on its own.
        assert_eq!(world.framed, world.tree().resolve(before.1));
        assert_ne!(Some(world.framed), world.tree().tile_of(WindowId(1)));
    }

    #[test]
    fn windows_pinned_to_one_edge_resize_and_move_past_each_other() {
        let mut world = pinned_right();
        world.add_window(WindowId(3), Placement::Dock, 0.0);
        world.toggle_pin(WindowId(3), 0.0);
        world.move_pin(WindowId(3), Side::Right, 0.0);
        // The boundary between them moves, as between tiles.
        world.focus_window(WindowId(2), 0.0);
        assert!(world.resize_focused(0.0, 100.0, 0.0));
        assert!((rect_of(&world, WindowId(2)).h - 550.0).abs() < 1e-6);
        assert!((rect_of(&world, WindowId(3)).y - 550.0).abs() < 1e-6);
        let top = rect_of(&world, WindowId(2));
        assert_eq!(world.pin_edge_at(Point::new(top.center().x, top.bottom())), Some((WindowId(2), Side::Bottom)));
        // Moving down passes the window below, along the edge.
        world.move_focused(Dir::Down, 0.0);
        assert_eq!(world.pin_of(WindowId(2)).map(|pin| pin.side), Some(Side::Right));
        assert!(rect_of(&world, WindowId(2)).y > rect_of(&world, WindowId(3)).y);
    }

    #[test]
    fn unpinning_leaves_every_window_where_it_is() {
        // A wide window over a row of three; the first of the row pinned left.
        let mut world = world();
        for window in 1..=4 {
            world.add_window(WindowId(window), Placement::Dock, 0.0);
        }
        let top = world.tree().tile_of(WindowId(1)).unwrap();
        world.move_window(WindowId(2), top, Side::Bottom, 0.0);
        world.move_window(WindowId(3), world.tree().tile_of(WindowId(2)).unwrap(), Side::Right, 0.0);
        world.move_window(WindowId(4), world.tree().tile_of(WindowId(3)).unwrap(), Side::Right, 0.0);
        world.toggle_pin(WindowId(2), 0.0);
        assert_eq!(world.pin_of(WindowId(2)).map(|pin| pin.side), Some(Side::Left));
        let pinned: Vec<_> = (1..=4).map(|window| rect_of(&world, WindowId(window))).collect();
        world.toggle_pin(WindowId(2), 0.0);
        assert!(world.tree().tile_of(WindowId(2)).is_some());
        for (window, rect) in (1..=4).zip(pinned) {
            assert!(
                rect_of(&world, WindowId(window)).approx_eq(&rect, 1e-6),
                "window {window}: {:?} was {rect:?}",
                rect_of(&world, WindowId(window))
            );
        }
    }

    #[test]
    fn pins_on_one_edge_share_its_strip() {
        let mut world = pinned_right();
        world.add_window(WindowId(3), Placement::Dock, 0.0);
        world.toggle_pin(WindowId(3), 0.0);
        world.move_pin(WindowId(3), Side::Right, 0.0);
        let (top, bottom) = (rect_of(&world, WindowId(2)), rect_of(&world, WindowId(3)));
        assert!((top.h - 450.0).abs() < 1e-6 && (bottom.y - 450.0).abs() < 1e-6);
        assert!((top.x - bottom.x).abs() < 1e-6);
    }

    #[test]
    fn unpinning_puts_a_window_back_where_it_came_from() {
        let mut world = pinned_right();
        assert!(!world.toggle_pin(WindowId(2), 0.0));
        assert!(world.tree().tile_of(WindowId(2)).is_some());
        assert!(rect_of(&world, WindowId(1)).approx_eq(&Rect::new(0.0, 0.0, 800.0, 900.0), 1e-6));
        world.toggle_float(WindowId(2), 0.0);
        let floated = world.float_rect(WindowId(2)).unwrap();
        world.toggle_pin(WindowId(2), 0.0);
        // Super+V unpins and leaves it floating where it floated before.
        world.toggle_float(WindowId(2), 0.0);
        assert!(!world.is_pinned(WindowId(2)));
        assert_eq!(world.float_rect(WindowId(2)), Some(floated));
    }

    #[test]
    fn a_pin_survives_minimizing_and_a_saved_layout_but_not_closing() {
        let mut world = pinned_right();
        let pinned = rect_of(&world, WindowId(2));
        world.minimize(WindowId(2), 0.0);
        assert!(world.is_pinned(WindowId(2)));
        assert!(rect_of(&world, WindowId(1)).approx_eq(&Rect::new(0.0, 0.0, 1600.0, 900.0), 1e-6));
        world.restore(WindowId(2), 0.0);
        assert!(rect_of(&world, WindowId(2)).approx_eq(&pinned, 1e-6));
        let snapshot = world.snapshot();
        let remap = [1, 2].into_iter().map(|window| (WindowId(window), WindowId(window + 10))).collect();
        let mut again = World::new(world.settings.clone(), world.screen());
        assert!(again.restore_layout(&snapshot, &remap, 0.0));
        assert!(rect_of(&again, WindowId(12)).approx_eq(&pinned, 1e-6));
        again.remove_window(WindowId(12), 0.0);
        assert!(!again.is_pinned(WindowId(12)));
        assert!(rect_of(&again, WindowId(11)).approx_eq(&Rect::new(0.0, 0.0, 1600.0, 900.0), 1e-6));
    }

    #[test]
    fn the_gap_beside_a_pin_is_its_border() {
        let world = pinned_right();
        let left = rect_of(&world, WindowId(2)).x;
        assert_eq!(world.pin_edge_at(Point::new(left, 450.0)), Some((WindowId(2), Side::Left)));
        assert_eq!(world.pin_edge_at(Point::new(left - 50.0, 450.0)), None);
    }
}
