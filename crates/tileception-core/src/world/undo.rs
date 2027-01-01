//! Undoing and redoing the user's changes to one world's layout.
//!
//! The caller records a change by calling `begin_change` before it and
//! `commit_change` after it. The edits themselves record nothing, because
//! window rules, dialogs and moves between worlds make the same ones.
//! A step keeps the whole arrangement from before the change. Windows that
//! came or went since are left out of it, or find a place in it.

use std::collections::{HashMap, HashSet};

use super::{Float, Pin, World, fit_on};
use crate::geom::Rect;
use crate::tree::{Axis, LayoutNode, Node, NodeId, Side, Tree, WindowId};

/// Steps kept per world.
const MOST_STEPS: usize = 50;
/// Seconds within which another resize of the same window joins the last step.
const RESIZE_RUN: f64 = 1.0;

/// What the user is about to change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    /// One change, such as a move or a whole drag.
    Edit,
    /// One of several short resizes of a window, as a held key makes.
    ResizeStep(WindowId),
}

#[derive(Debug, Clone, Default)]
pub(super) struct Changes {
    /// The arrangements from before each change, oldest first.
    undo: Vec<Arrangement>,
    /// Those from after each undone change, the next to redo last.
    redo: Vec<Arrangement>,
    pending: Option<(ChangeKind, Arrangement)>,
    /// How many arrangements were taken down so far.
    taken: u64,
    /// The window resized by the last step, and when.
    resized: Option<(WindowId, f64)>,
}

/// Where windows are: the tree, floating rectangles and pins. Minimized
/// windows, the view and focus are not part of it.
#[derive(Debug, Clone)]
struct Arrangement {
    root: LayoutNode,
    /// `None` while the client has yet to choose its size.
    floats: HashMap<WindowId, Option<Rect>>,
    pins: Vec<Pin>,
    screen: Rect,
    float_room: Rect,
    /// Its number, in the order they were taken down.
    taken: u64,
}

/// A node, described so that it can be found in another tree.
enum Place {
    Root,
    Around(Vec<WindowId>),
}

impl World {
    /// Call before the user changes the layout, and `commit_change` after.
    /// A change still open is committed first.
    pub fn begin_change(&mut self, kind: ChangeKind, now: f64) {
        self.commit_change(now);
        self.changes.taken += 1;
        self.changes.pending = Some((kind, self.arrangement()));
    }

    /// Makes what changed since `begin_change` one step to undo. Does nothing
    /// when the windows that were there then are still arranged the same.
    pub fn commit_change(&mut self, now: f64) {
        let Some((kind, before)) = self.changes.pending.take() else { return };
        let after = self.arrangement();
        if !before.differs(&after) {
            return;
        }
        let changes = &mut self.changes;
        let joins = match (kind, changes.resized) {
            (ChangeKind::ResizeStep(window), Some((last, when))) => window == last && now - when < RESIZE_RUN,
            _ => false,
        };
        changes.redo.clear();
        if !joins {
            if changes.undo.len() == MOST_STEPS {
                changes.undo.remove(0);
            }
            changes.undo.push(before);
        }
        changes.resized = match kind {
            ChangeKind::ResizeStep(window) => Some((window, now)),
            ChangeKind::Edit => None,
        };
        // Resized back to where the run began: nothing to undo.
        if joins && changes.undo.last().is_some_and(|start| !start.differs(&after)) {
            changes.undo.pop();
            changes.resized = None;
        }
    }

    /// Forgets the change begun, for one that will not be a step.
    pub fn cancel_change(&mut self) {
        self.changes.pending = None;
    }

    /// Forgets every step, as when the room is divided differently.
    pub fn forget_changes(&mut self) {
        self.changes = Changes::default();
    }

    /// Takes back the last change to the layout, bringing back a cleared desk
    /// first. Returns false, having changed nothing, when there is none.
    pub fn undo(&mut self, now: f64) -> bool {
        self.step_through_changes(true, now)
    }

    /// Makes the last undone change again, as `undo` does.
    pub fn redo(&mut self, now: f64) -> bool {
        self.step_through_changes(false, now)
    }

    fn step_through_changes(&mut self, back: bool, now: f64) -> bool {
        self.commit_change(now);
        // Worked out on a copy, so that a step that fails changes nothing.
        let mut next = self.clone();
        next.bring_back_desk(now);
        next.changes.taken += 1;
        let current = next.arrangement();
        let Changes { undo, redo, .. } = &mut next.changes;
        let (source, other) = if back { (undo, redo) } else { (redo, undo) };
        // A change to windows that are gone or minimized shows nothing now. It
        // is passed over, but kept for when they are back.
        let Some(index) = source.iter().rposition(|step| step.differs(&current)) else { return false };
        // Of the steps from there on that look the same now, the one taken last
        // knows best how the windows that came and went fit in.
        let mut alike = vec![&source[index]];
        for step in source[..index].iter().rev() {
            if alike.iter().any(|known| step.differs_among(known, &current)) {
                break;
            }
            alike.push(step);
        }
        let target = alike
            .into_iter()
            .filter(|step| step.differs(&current))
            .max_by_key(|step| step.taken)
            .expect("the first of them differs")
            .clone();
        let passed = source.split_off(index).split_off(1);
        other.push(current);
        other.extend(passed.into_iter().rev());
        next.changes.resized = None;
        if !next.arrange(&target, now) {
            return false;
        }
        *self = next;
        true
    }

    fn arrangement(&self) -> Arrangement {
        Arrangement {
            root: self.tree.snapshot(),
            floats: self.floats.iter().map(|(window, float)| (*window, float.sized.then_some(float.rect))).collect(),
            pins: self.pins.iter().filter(|pin| self.tree.is_floating(pin.window)).copied().collect(),
            screen: self.screen,
            float_room: self.float_room(),
            taken: self.changes.taken,
        }
    }

    /// Puts the windows in the layout where a step has them. Those it does not
    /// know keep their place beside their neighbours. The view, focus, history
    /// and saved views stay on the windows they were on. Returns false, and
    /// may leave the world half changed, if that does not work out.
    fn arrange(&mut self, step: &Arrangement, now: f64) -> bool {
        let mut present = self.tree.windows_in(self.tree.root());
        let mut tiled = Vec::new();
        tiled_windows(&step.root, &mut tiled);
        let remap = tiled.iter().filter(|window| present.contains(window)).map(|window| (*window, *window)).collect();
        // Floats are added last: a tile's neighbours are then only tiles.
        let Some(mut tree) = Tree::restore(&step.root, &remap) else { return false };
        let unknown: HashSet<WindowId> = present
            .iter()
            .filter(|window| !remap.contains_key(window) && !step.floats.contains_key(window))
            .copied()
            .collect();
        if let Some(rest) = graft(&self.tree, self.tree.root(), &mut tree, &unknown) {
            let side = if self.screen.w >= self.screen.h { Side::Right } else { Side::Bottom };
            tree.place_beside(rest, &[], side, 0.5);
        }
        // Floats stay stacked as they are, with those that were tiles on top.
        let floating = |window: &WindowId| !remap.contains_key(window);
        let (stay, join): (Vec<WindowId>, Vec<WindowId>) = present
            .iter()
            .copied()
            .filter(|window| floating(window) && tree.tile_of(*window).is_none())
            .partition(|window| self.tree.is_floating(*window));
        for window in stay.into_iter().chain(join) {
            tree.float(window);
        }
        let mut arranged = tree.windows_in(tree.root());
        arranged.sort();
        present.sort();
        if arranged != present {
            return false;
        }
        tree.share_removed_space = self.settings.share_removed_space;
        self.keep_tabs(&mut tree);

        // Node ids mean nothing in the new tree, so go by the windows there.
        let framed = self.place_of(self.framed);
        let history: Vec<Place> = self.history.iter().map(|node| self.place_of(*node)).collect();
        let saved: Vec<Option<Place>> =
            self.saved.iter().map(|slot| slot.as_ref().map(|view| self.place_of(view.node))).collect();
        self.tree = tree;
        self.framed = self.node_at(&framed);
        self.history = history.iter().map(|place| self.node_at(place)).collect();
        for (index, place) in saved.iter().enumerate() {
            let node = place.as_ref().map(|place| self.node_at(place));
            if let (Some(view), Some(node)) = (&mut self.saved[index], node) {
                view.node = node;
            }
        }

        self.arrange_floats(step);
        self.arrange_pins(step, &unknown);
        self.relayout();
        if let Some(tile) = self.focus.and_then(|window| self.tree.tile_of(window))
            && !self.overview
            && !self.tree.is_ancestor_or_self(self.framed, tile)
        {
            self.push_frame(self.tree.common_ancestor(self.framed, tile));
        }
        self.set_focus(self.focus);
        self.retarget(now);
        true
    }

    /// Shows the tabs in `tree` that are on show now, or used last.
    fn keep_tabs(&self, tree: &mut Tree) {
        let shown = self.tree.shown_windows_in(self.tree.root());
        let recent = |window: &WindowId| self.mru.iter().position(|used| used == window);
        for leaf in tree.leaves(tree.root()) {
            let Node::Tile { views, .. } = tree.node(leaf) else { continue };
            let on_show = views.iter().filter(|window| shown.contains(window)).max_by_key(|window| recent(window));
            if let Some(window) = on_show.or(views.iter().max_by_key(|window| recent(window))).copied() {
                tree.select_tab(window);
            }
        }
    }

    fn arrange_floats(&mut self, step: &Arrangement) {
        let room = self.float_room();
        let mut before = std::mem::take(&mut self.floats);
        for window in self.tree.floats().to_vec() {
            let now = before.remove(&window);
            let then = step.floats.get(&window).copied().flatten().map(|rect| step.fitted(rect, room));
            let float = match (now, then) {
                // Still waiting for its client to choose a size.
                (Some(now), _) if !now.sized => now,
                (_, Some(rect)) => Float { rect, sized: true },
                (Some(now), None) => now,
                (None, None) => Float { rect: self.default_float_rect(), sized: true },
            };
            self.floats.insert(window, float);
        }
        // Tiles now: they float there again when asked to.
        for (window, float) in before {
            if !self.is_pinned(window) {
                self.last_float.insert(window, float.rect);
            }
        }
    }

    fn arrange_pins(&mut self, step: &Arrangement, unknown: &HashSet<WindowId>) {
        let (kept, own): (Vec<Pin>, Vec<Pin>) = std::mem::take(&mut self.pins)
            .into_iter()
            .filter(|pin| unknown.contains(&pin.window) || self.is_minimized(pin.window))
            .partition(|pin| !unknown.contains(&pin.window));
        let known = step.pins.iter().filter(|pin| self.tree.is_floating(pin.window)).copied();
        self.pins = kept.into_iter().chain(known).chain(own).collect();
        if step.screen == self.screen {
            return;
        }
        for index in 0..self.pins.len() {
            let pin = self.pins[index];
            if self.tree.is_floating(pin.window) {
                self.pins[index].size = self.clamp_pin_size(pin.side, pin.size, pin.window);
            }
        }
    }

    fn place_of(&self, node: NodeId) -> Place {
        let node = self.tree.resolve(node);
        if node == self.tree.root() {
            return Place::Root;
        }
        Place::Around(self.tree.windows_in(node).into_iter().filter(|window| !self.tree.is_floating(*window)).collect())
    }

    fn node_at(&self, place: &Place) -> NodeId {
        let Place::Around(windows) = place else { return self.tree.root() };
        windows
            .iter()
            .filter_map(|window| self.tree.tile_of(*window))
            .reduce(|first, second| self.tree.common_ancestor(first, second))
            .unwrap_or(self.tree.root())
    }
}

impl Arrangement {
    /// Whether the windows in both are arranged differently. Which tab is
    /// selected and how floats are stacked do not count.
    fn differs(&self, other: &Arrangement) -> bool {
        self.differs_among(other, other)
    }

    /// `differs`, for only the windows in `present`.
    fn differs_among(&self, other: &Arrangement, present: &Arrangement) -> bool {
        let (theirs, present) = (other.windows(), present.windows());
        let both: HashSet<WindowId> =
            self.windows().into_iter().filter(|window| theirs.contains(window) && present.contains(window)).collect();
        if !same_shape(shape(&self.root, &both).as_ref(), shape(&other.root, &both).as_ref()) {
            return true;
        }
        let pinned = |pins: &[Pin], window| pins.iter().any(|pin| pin.window == window);
        for window in &both {
            let same = match (self.floats.get(window), other.floats.get(window)) {
                (None, None) => true,
                (Some(mine), Some(theirs)) => {
                    let strips = pinned(&self.pins, *window) && pinned(&other.pins, *window);
                    let moved = |mine: Rect, theirs| !self.fitted(mine, other.float_room).approx_eq(theirs, 1e-6);
                    strips || !mine.zip(theirs.as_ref()).is_some_and(|(mine, theirs)| moved(mine, theirs))
                }
                _ => false,
            };
            if !same {
                return true;
            }
        }
        [Side::Left, Side::Right, Side::Top, Side::Bottom].into_iter().any(|side| {
            let (mine, theirs) = (strip(&self.pins, side, &both), strip(&other.pins, side, &both));
            mine.len() != theirs.len()
                || mine
                    .iter()
                    .zip(&theirs)
                    .any(|(mine, theirs)| mine.0 != theirs.0 || !close(mine.1, theirs.1) || !close(mine.2, theirs.2))
        })
    }

    fn windows(&self) -> HashSet<WindowId> {
        let mut windows = Vec::new();
        tiled_windows(&self.root, &mut windows);
        windows.into_iter().chain(self.floats.keys().copied()).collect()
    }

    /// A rectangle of this arrangement where it fits in another room, as when
    /// the room itself changes.
    fn fitted(&self, rect: Rect, room: Rect) -> Rect {
        let refit = room != self.float_room && (self.float_room.contains_rect(&rect) || !room.intersects(&rect));
        if refit { fit_on(rect, room) } else { rect }
    }
}

/// The windows of `both` pinned along an edge: each with its strip's size and
/// its part of the edge.
fn strip(pins: &[Pin], side: Side, both: &HashSet<WindowId>) -> Vec<(WindowId, f64, f64)> {
    let along: Vec<&Pin> = pins.iter().filter(|pin| pin.side == side && both.contains(&pin.window)).collect();
    let total: f64 = along.iter().map(|pin| pin.share).sum();
    along.iter().map(|pin| (pin.window, pin.size, pin.share / total)).collect()
}

fn close(first: f64, second: f64) -> bool {
    (first - second).abs() < 1e-6
}

fn tiled_windows(node: &LayoutNode, out: &mut Vec<WindowId>) {
    match node {
        LayoutNode::Tile { views, .. } => out.extend(views),
        LayoutNode::Split { children, .. } => children.iter().for_each(|child| tiled_windows(child, out)),
        LayoutNode::Desktop { .. } => {}
    }
}

/// How a tree looks: no Desktop, no rows within rows, sizes as fractions.
#[derive(Debug)]
enum Shape {
    Tile(Vec<WindowId>),
    Split(Axis, Vec<(f64, Shape)>),
}

fn shape(node: &LayoutNode, windows: &HashSet<WindowId>) -> Option<Shape> {
    match node {
        LayoutNode::Desktop { .. } => None,
        LayoutNode::Tile { views, .. } => {
            let views: Vec<WindowId> = views.iter().filter(|window| windows.contains(window)).copied().collect();
            (!views.is_empty()).then_some(Shape::Tile(views))
        }
        LayoutNode::Split { axis, children, weights } => {
            let mut parts: Vec<(f64, Shape)> = children
                .iter()
                .zip(weights)
                .filter_map(|(child, weight)| Some((*weight, shape(child, windows)?)))
                .collect();
            if parts.len() < 2 {
                return parts.pop().map(|(_, only)| only);
            }
            let total: f64 = parts.iter().map(|(weight, _)| weight).sum();
            let mut flat = Vec::new();
            for (weight, part) in parts {
                let share = weight / total;
                match part {
                    Shape::Split(inner, inside) if inner == *axis => {
                        flat.extend(inside.into_iter().map(|(part, child)| (part * share, child)));
                    }
                    part => flat.push((share, part)),
                }
            }
            Some(Shape::Split(*axis, flat))
        }
    }
}

fn same_shape(first: Option<&Shape>, second: Option<&Shape>) -> bool {
    match (first, second) {
        (None, None) => true,
        (Some(Shape::Tile(first)), Some(Shape::Tile(second))) => first == second,
        (Some(Shape::Split(first_axis, first)), Some(Shape::Split(second_axis, second))) => {
            first_axis == second_axis
                && first.len() == second.len()
                && first
                    .iter()
                    .zip(second)
                    .all(|(first, second)| close(first.0, second.0) && same_shape(Some(&first.1), Some(&second.1)))
        }
        _ => false,
    }
}

/// Puts the `unknown` tiles below `node` of the old tree into the new one,
/// each beside the neighbours it has in the old tree, keeping whole groups of
/// them together. Returns those without a neighbour in the new tree, for the
/// split around `node` to place.
fn graft(old: &Tree, node: NodeId, new: &mut Tree, unknown: &HashSet<WindowId>) -> Option<LayoutNode> {
    let (axis, children) = match old.node(node) {
        Node::Desktop { .. } => return None,
        Node::Tile { views, .. } => {
            let (own, known): (Vec<WindowId>, Vec<WindowId>) =
                views.iter().copied().partition(|window| unknown.contains(window));
            let Some(tile) = known.iter().find_map(|window| new.tile_of(*window)) else {
                return (!own.is_empty()).then_some(LayoutNode::Tile { views: own, selected: 0 });
            };
            for window in own {
                new.tab(window, tile);
            }
            return None;
        }
        Node::Split { axis, children, .. } => (*axis, children),
    };
    let mut groups: Vec<Option<LayoutNode>> = children.iter().map(|child| graft(old, *child, new, unknown)).collect();
    let windows: Vec<Vec<WindowId>> = children
        .iter()
        .map(|child| old.windows_in(*child).into_iter().filter(|window| !old.is_floating(*window)).collect())
        .collect();
    let shares: Vec<f64> = children.iter().map(|child| old.share_of(*child).unwrap_or(0.5)).collect();
    let in_new = |new: &Tree, index: usize| -> Vec<WindowId> {
        windows[index].iter().filter(|window| new.tile_of(**window).is_some()).copied().collect()
    };
    let is_in_new = |new: &Tree, index: &usize| !in_new(new, *index).is_empty();

    let Some(first) = (0..children.len()).find(|index| is_in_new(new, index)) else {
        let (mut kept, mut weights) = (Vec::new(), Vec::new());
        for (group, share) in groups.into_iter().zip(shares) {
            match group {
                None => {}
                // What is left of a column may be a row, which joins this one.
                Some(LayoutNode::Split { axis: inner, children: inside, weights: parts }) if inner == axis => {
                    let total: f64 = parts.iter().sum();
                    kept.extend(inside);
                    weights.extend(parts.iter().map(|part| part / total * share));
                }
                Some(group) => {
                    kept.push(group);
                    weights.push(share);
                }
            }
        }
        return if kept.len() < 2 { kept.pop() } else { Some(LayoutNode::Split { axis, children: kept, weights }) };
    };
    let (trailing, leading) = match axis {
        Axis::Horizontal => (Side::Right, Side::Left),
        Axis::Vertical => (Side::Bottom, Side::Top),
    };
    // Each goes beside a child that is there already, working outwards, with
    // its share among those there so far.
    let mut total: f64 = (0..children.len()).filter(|index| is_in_new(new, index)).map(|index| shares[index]).sum();
    for index in (first + 1..children.len()).chain((0..first).rev()) {
        let Some(group) = groups[index].take() else { continue };
        let (neighbour, side) = if index > first {
            ((0..index).rev().find(|other| is_in_new(new, other)), trailing)
        } else {
            ((index + 1..children.len()).find(|other| is_in_new(new, other)), leading)
        };
        let beside = neighbour.map(|other| in_new(new, other)).unwrap_or_default();
        total += shares[index];
        new.place_beside(group, &beside, side, shares[index] / total);
    }
    None
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test setup and assertions should fail immediately on unexpected errors")]
mod tests {
    use super::*;
    use crate::world::{Dir, DropTarget, Placement, Settings};

    const SCREEN: Rect = Rect { x: 0.0, y: 0.0, w: 1600.0, h: 900.0 };

    fn win(number: u64) -> WindowId {
        WindowId(number)
    }

    fn empty() -> World {
        World::new(Settings { gap: 0.0, animation: 0.0, ..Settings::default() }, SCREEN)
    }

    /// Windows 1 to `count`, side by side.
    fn row(count: u64) -> World {
        let mut world = empty();
        for number in 1..=count {
            world.add_window(win(number), Placement::Dock, 0.0);
            if number > 1 {
                let before = world.tree.tile_of(win(number - 1)).unwrap();
                world.move_window(win(number), before, Side::Right, 0.0);
            }
        }
        world
    }

    fn edit(world: &mut World, change: impl FnOnce(&mut World)) {
        world.begin_change(ChangeKind::Edit, 0.0);
        change(world);
        world.commit_change(0.0);
    }

    fn resize(world: &mut World, pixels: f64, now: f64) {
        world.begin_change(ChangeKind::ResizeStep(world.focus().unwrap()), now);
        world.resize_focused(pixels, 0.0, now);
        world.commit_change(now);
    }

    fn drop_on(world: &mut World, window: u64, target: u64, side: Side) {
        let tile = world.tree.tile_of(win(target)).unwrap();
        world.apply_drop(win(window), DropTarget::Edge(tile, side), 0.0);
    }

    fn differs(world: &World, arrangement: &Arrangement) -> bool {
        arrangement.differs(&world.arrangement())
    }

    fn rect(world: &World, number: u64) -> Rect {
        let placements = world.placements(Rect::UNIT);
        placements.into_iter().find(|placement| placement.window == win(number)).unwrap().rect
    }

    fn assert_row(world: &World, numbers: &[u64]) {
        world.tree.check_invariants();
        let width = SCREEN.w / numbers.len() as f64;
        for (index, number) in numbers.iter().enumerate() {
            let want = Rect::new(index as f64 * width, 0.0, width, SCREEN.h);
            assert!(rect(world, *number).approx_eq(&want, 1e-6), "{number}: {:?}, not {want:?}", rect(world, *number));
        }
    }

    #[test]
    fn every_kind_of_change_is_undone_and_redone() {
        type Change = fn(&mut World);
        let changes: [(&str, Change); 10] = [
            ("move", |world| world.move_focused(Dir::Left, 0.0)),
            ("drop", |world| drop_on(world, 1, 3, Side::Bottom)),
            ("tabs", |world| {
                let tile = world.tree.tile_of(win(1)).unwrap();
                world.apply_drop(win(3), DropTarget::Tab(tile), 0.0);
            }),
            ("resize", |world| assert!(world.resize_focused(-120.0, 0.0, 0.0))),
            ("split direction", |world| world.toggle_split(0.0)),
            ("split of a selection", |world| world.toggle_split_windows(&[win(1), win(2)], 0.0)),
            ("move of a selection", |world| world.move_windows(&[win(1), win(2)], Dir::Right, 0.0)),
            ("float", |world| world.toggle_float(win(2), 0.0)),
            ("pin", |world| assert!(world.toggle_pin(win(3), 0.0))),
            ("pin elsewhere", |world| {
                world.toggle_pin(win(3), 0.0);
                world.move_pin(win(3), Side::Top, 0.0);
            }),
        ];
        for (name, change) in changes {
            let mut world = row(3);
            let before = world.arrangement();
            edit(&mut world, change);
            let after = world.arrangement();
            assert!(before.differs(&after), "{name} changes nothing");
            assert!(world.undo(0.0), "{name}");
            assert!(!differs(&world, &before), "undo {name}");
            assert!(!world.undo(0.0), "{name} is one step");
            assert!(world.redo(0.0), "{name}");
            assert!(!differs(&world, &after), "redo {name}");
            assert!(!world.redo(0.0), "{name}");
        }
    }

    #[test]
    fn floats_and_pins_go_back_where_they_were() {
        let mut world = row(3);
        world.toggle_float(win(3), 0.0);
        let first = Rect::new(100.0, 100.0, 400.0, 300.0);
        world.set_float_rect(win(3), first);
        edit(&mut world, |world| world.set_float_rect(win(3), Rect::new(1100.0, 300.0, 400.0, 300.0)));
        edit(&mut world, |world| assert!(world.toggle_pin(win(3), 0.0)));
        edit(&mut world, |world| assert!(world.resize_focused(-50.0, 0.0, 0.0)));
        let pinned = world.float_rect(win(3)).unwrap();
        for _ in 0..3 {
            assert!(world.undo(0.0));
        }
        assert!(!world.is_pinned(win(3)));
        assert_eq!(world.float_rect(win(3)), Some(first));
        for _ in 0..3 {
            assert!(world.redo(0.0));
        }
        assert!(world.is_pinned(win(3)));
        assert!(world.float_rect(win(3)).unwrap().approx_eq(&pinned, 1e-6));
    }

    #[test]
    fn what_changes_nothing_is_no_step() {
        let mut world = row(2);
        edit(&mut world, |_| {});
        edit(&mut world, |world| world.focus_window(win(1), 0.0));
        edit(&mut world, |world| world.cycle(true, 0.0));
        edit(&mut world, |world| world.maximize(0.0));
        // Opening a window is not the user's to undo, in a drag either.
        edit(&mut world, |world| world.add_window(win(3), Placement::Float, 0.0));
        assert!(!world.undo(0.0));
        world.begin_change(ChangeKind::Edit, 0.0);
        world.move_focused(Dir::Left, 0.0);
        world.cancel_change();
        world.commit_change(0.0);
        assert!(!world.undo(0.0));
    }

    #[test]
    fn a_run_of_resizes_is_one_step() {
        let mut world = row(3);
        let before = world.arrangement();
        resize(&mut world, 40.0, 1.0);
        resize(&mut world, 40.0, 1.5);
        resize(&mut world, 40.0, 2.4);
        let first_run = world.arrangement();
        resize(&mut world, 40.0, 4.0);
        assert!(world.undo(5.0));
        assert!(!differs(&world, &first_run), "a pause starts a new step");
        // Another window, or anything in between, does too.
        resize(&mut world, 40.0, 5.1);
        world.focus_window(win(1), 5.1);
        let second = world.arrangement();
        resize(&mut world, 40.0, 5.2);
        assert!(world.undo(5.3));
        assert!(!differs(&world, &second));
        assert!(world.undo(5.3));
        assert!(!differs(&world, &first_run));
        assert!(world.undo(5.3));
        assert!(!differs(&world, &before));
        assert!(!world.undo(5.3));
    }

    #[test]
    fn resizing_back_within_a_run_leaves_no_step() {
        let mut world = row(2);
        resize(&mut world, 40.0, 1.0);
        resize(&mut world, -40.0, 1.1);
        assert!(!world.undo(1.2));
    }

    #[test]
    fn a_new_change_clears_redo() {
        let mut world = row(3);
        edit(&mut world, |world| world.move_focused(Dir::Left, 0.0));
        assert!(world.undo(0.0));
        edit(&mut world, |world| world.toggle_split(0.0));
        assert!(!world.redo(0.0));
    }

    #[test]
    fn only_the_latest_steps_are_kept() {
        let mut world = row(2);
        for _ in 0..MOST_STEPS + 10 {
            edit(&mut world, |world| world.toggle_split(0.0));
        }
        let undone = std::iter::from_fn(|| world.undo(0.0).then_some(())).count();
        assert_eq!(undone, MOST_STEPS);
        let redone = std::iter::from_fn(|| world.redo(0.0).then_some(())).count();
        assert_eq!(redone, MOST_STEPS);
    }

    #[test]
    fn closed_windows_stay_out_of_older_steps() {
        let mut world = row(4);
        edit(&mut world, |world| world.move_focused(Dir::Left, 0.0));
        edit(&mut world, |world| drop_on(world, 1, 2, Side::Bottom));
        world.remove_window(win(3), 0.0);
        assert!(world.undo(0.0));
        assert!(!world.undo(0.0), "the move past 3 no longer shows");
        assert_row(&world, &[1, 2, 4]);
    }

    #[test]
    fn a_step_about_a_closed_window_is_passed_over() {
        let mut world = row(4);
        edit(&mut world, |world| world.move_focused(Dir::Left, 0.0));
        edit(&mut world, |world| world.move_windows(&[win(1)], Dir::Right, 0.0));
        world.remove_window(win(1), 0.0);
        assert!(world.undo(0.0));
        assert_row(&world, &[2, 3, 4]);
        assert!(world.redo(0.0));
        assert_row(&world, &[2, 4, 3]);
        assert!(!world.redo(0.0));
    }

    #[test]
    fn a_closed_window_leaves_no_row_in_a_row() {
        // [1 | [2 / [3 | 4]]], where closing 2 leaves a row in the row.
        let mut world = row(4);
        world.toggle_split_windows(&[win(3), win(4)], 0.0);
        world.toggle_split_windows(&[win(2), win(3), win(4)], 0.0);
        world.toggle_split_windows(&[win(3), win(4)], 0.0);
        edit(&mut world, |world| drop_on(world, 1, 2, Side::Top));
        world.remove_window(win(2), 0.0);
        assert!(world.undo(0.0));
        world.tree.check_invariants();
        for node in world.tree.subtree(world.tree.root()) {
            let Node::Split { axis, children, .. } = world.tree.node(node) else { continue };
            for child in children {
                assert!(!matches!(world.tree.node(*child), Node::Split { axis: inner, .. } if inner == axis));
            }
        }
        assert!(rect(&world, 1).x < rect(&world, 3).x && rect(&world, 3).x < rect(&world, 4).x);
    }

    #[test]
    fn new_windows_stay_beside_their_neighbours() {
        let mut world = row(2);
        edit(&mut world, |world| world.move_focused(Dir::Left, 0.0));
        // [2 | 1 | 3 | 4], then undone.
        for number in [3, 4] {
            world.add_window(win(number), Placement::Float, 0.0);
            drop_on(&mut world, number, number - if number == 3 { 2 } else { 1 }, Side::Right);
        }
        assert_row(&world, &[2, 1, 3, 4]);
        assert!(world.undo(0.0));
        assert_row(&world, &[1, 3, 4, 2]);
        assert!(world.redo(0.0));
        assert_row(&world, &[2, 1, 3, 4]);
    }

    #[test]
    fn a_new_group_stays_together() {
        let mut world = row(2);
        edit(&mut world, |world| world.move_focused(Dir::Left, 0.0));
        // [2 | 1] over [3 | 4], with 5 as a tab of 1 and 6 floating.
        for number in 3..=6 {
            world.add_window(win(number), Placement::Float, 0.0);
        }
        world.move_window(win(3), world.tree.root(), Side::Bottom, 0.0);
        drop_on(&mut world, 4, 3, Side::Right);
        let tile = world.tree.tile_of(win(1)).unwrap();
        world.apply_drop(win(5), DropTarget::Tab(tile), 0.0);
        let float = world.float_rect(win(6));
        let (third, fourth) = (rect(&world, 3), rect(&world, 4));
        assert!(world.undo(0.0));
        world.tree.check_invariants();
        assert!(rect(&world, 3).approx_eq(&third, 1e-6) && rect(&world, 4).approx_eq(&fourth, 1e-6));
        assert_eq!(world.tree.tile_of(win(5)), world.tree.tile_of(win(1)));
        assert_eq!(world.float_rect(win(6)), float);
        assert!(rect(&world, 5).x < rect(&world, 2).x);
    }

    #[test]
    fn a_new_tile_keeps_a_place_when_its_neighbours_float() {
        let mut world = row(1);
        edit(&mut world, |world| world.toggle_float(win(1), 0.0));
        world.add_window(win(2), Placement::Dock, 0.0);
        assert!(world.undo(0.0));
        assert_row(&world, &[1, 2]);
        assert!(world.redo(0.0));
        assert!(world.tree.is_floating(win(1)));
        assert_eq!(rect(&world, 2), SCREEN);
    }

    #[test]
    fn minimized_windows_stay_minimized_and_come_back() {
        let mut world = row(3);
        edit(&mut world, |world| world.move_focused(Dir::Left, 0.0));
        world.minimize(win(2), 0.0);
        assert!(!world.undo(0.0), "the others are arranged as before");
        edit(&mut world, |world| world.toggle_split(0.0));
        assert!(world.undo(0.0));
        assert!(world.is_minimized(win(2)));
        assert_row(&world, &[1, 3]);
        assert!(world.restore(win(2), 0.0));
        assert!(world.undo(0.0), "the move shows again");
        assert_row(&world, &[1, 2, 3]);
    }

    #[test]
    fn a_cleared_desk_comes_back_first() {
        let mut world = row(3);
        assert!(!world.undo(0.0));
        assert!(world.clear_desk(0.0));
        assert!(!world.undo(0.0) && world.desk_cleared(), "nothing to undo leaves the desk clear");
        world.bring_back_desk(0.0);
        edit(&mut world, |world| world.move_focused(Dir::Left, 0.0));
        world.clear_desk(0.0);
        assert!(world.undo(0.0));
        assert!(!world.desk_cleared());
        assert_row(&world, &[1, 2, 3]);
        world.clear_desk(0.0);
        assert!(world.redo(0.0));
        assert_row(&world, &[1, 3, 2]);
    }

    #[test]
    fn a_smaller_screen_still_holds_floats_and_pins() {
        let mut world = row(2);
        world.toggle_float(win(2), 0.0);
        world.set_float_rect(win(2), Rect::new(1100.0, 500.0, 400.0, 300.0));
        edit(&mut world, |world| world.toggle_float(win(2), 0.0));
        edit(&mut world, |world| {
            world.toggle_pin(win(2), 0.0);
            world.resize_focused(-1200.0, 0.0, 0.0);
        });
        edit(&mut world, |world| world.toggle_float(win(2), 0.0));
        world.set_screen(Rect::new(0.0, 0.0, 800.0, 600.0));
        assert!(world.undo(0.0));
        assert!(world.is_pinned(win(2)));
        assert!(world.layout_room().w >= 800.0 * 0.35 - 1e-6);
        assert!(world.undo(0.0) && world.undo(0.0));
        assert!(world.screen().contains_rect(&world.float_rect(win(2)).unwrap()));
    }

    #[test]
    fn the_view_focus_and_saved_views_stay() {
        let mut world = row(4);
        world.focus_window(win(1), 0.0);
        world.maximize(0.0);
        world.save_view(1);
        world.focus_window(win(4), 0.0);
        world.back(0.0);
        world.back(0.0);
        world.save_view(2);
        world.focus_window(win(1), 0.0);
        world.maximize(0.0);
        world.settings.share_removed_space = false;
        world.tree.share_removed_space = false;
        edit(&mut world, |world| world.move_windows(&[win(3)], Dir::Right, 0.0));
        world.focus_window(win(1), 0.0);
        world.maximize(0.0);
        let framed = world.tree.windows_in(world.framed());
        let history = world.history.len();
        assert!(world.undo(0.0));
        assert_eq!(world.focus(), Some(win(1)));
        assert_eq!(world.tree.windows_in(world.framed()), framed);
        assert_eq!(world.history.len(), history);
        assert!(world.can_travel(-1));
        assert!(!world.tree.share_removed_space);
        assert_eq!(world.tree.windows_in(world.saved_view_node(1).unwrap()), [win(1)]);
        assert_eq!(world.saved_view_node(2), Some(world.tree.root()));
    }

    #[test]
    fn the_view_widens_when_focus_would_leave_it() {
        let mut world = row(3);
        edit(&mut world, |world| world.toggle_float(win(3), 0.0));
        world.focus_window(win(1), 0.0);
        world.maximize(0.0);
        world.focus_window(win(3), 0.0);
        assert!(world.undo(0.0));
        let tile = world.tree.tile_of(win(3)).unwrap();
        assert!(world.tree.is_ancestor_or_self(world.framed(), tile));
        assert_eq!(world.focus(), Some(win(3)));
    }

    #[test]
    fn the_tab_on_show_stays_on_show() {
        let mut world = row(4);
        let tile = world.tree.tile_of(win(1)).unwrap();
        world.apply_drop(win(2), DropTarget::Tab(tile), 0.0);
        world.focus_window(win(4), 0.0);
        edit(&mut world, |world| world.move_focused(Dir::Left, 0.0));
        world.focus_window(win(1), 0.0);
        world.focus_window(win(4), 0.0);
        assert!(world.undo(0.0));
        assert!(world.tree.shown_windows_in(world.tree.root()).contains(&win(1)));
    }

    #[test]
    fn a_float_waiting_for_its_size_keeps_waiting() {
        let mut world = row(2);
        world.add_window(win(3), Placement::Float, 0.0);
        world.focus_window(win(2), 0.0);
        edit(&mut world, |world| world.move_focused(Dir::Left, 0.0));
        assert!(world.undo(0.0));
        assert!(world.float_needs_size(win(3)));
        world.size_float(win(3), 300.0, 200.0);
        assert!(!world.undo(0.0), "the size it chose is not a change to undo");
        assert!(world.redo(0.0));
        assert_eq!(world.float_rect(win(3)).unwrap().w, 300.0);
    }

    #[test]
    fn combining_areas_clears_the_steps() {
        let mut world = row(2);
        edit(&mut world, |world| world.move_focused(Dir::Left, 0.0));
        world.absorb(empty(), (0.5, 0.5), 0.0);
        assert!(!world.undo(0.0));
    }

    #[test]
    fn random_changes_undone_keep_every_window() {
        let mut seed: u64 = 11;
        let mut next = |limit: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((seed >> 33) % limit as u64) as usize
        };
        let sides = [Side::Left, Side::Right, Side::Top, Side::Bottom];
        let dirs = [Dir::Left, Dir::Right, Dir::Up, Dir::Down];
        let (mut undone, mut redone) = (0, 0);
        for round in 0..1000 {
            let mut world = empty();
            world.settings.share_removed_space = round % 2 == 0;
            world.tree.share_removed_space = round % 2 == 0;
            let mut count = 0;
            let mut live: Vec<WindowId> = Vec::new();
            for step in 0..60 {
                let now = step as f64 * 0.4;
                match next(16) {
                    0..=2 => {
                        count += 1;
                        live.push(win(count));
                        let placement = if next(4) == 0 { Placement::Float } else { Placement::Dock };
                        world.add_window(win(count), placement, now);
                    }
                    3 if !live.is_empty() => {
                        let closed = live.swap_remove(next(live.len()));
                        world.remove_window(closed, now);
                    }
                    4 if !live.is_empty() => {
                        world.minimize(live[next(live.len())], now);
                    }
                    5 => {
                        world.restore_last(now);
                    }
                    6 if next(3) == 0 => {
                        world.toggle_desk(now);
                    }
                    7 | 8 => {
                        let before = world.arrangement();
                        let cleared = world.desk_cleared();
                        if world.undo(now) {
                            undone += 1;
                            let after = world.arrangement();
                            assert!(world.redo(now));
                            assert!(cleared || !differs(&world, &before), "redo after undo");
                            assert!(world.undo(now));
                            assert!(!differs(&world, &after), "undo after redo");
                        }
                    }
                    9 => {
                        redone += usize::from(world.redo(now));
                    }
                    10 if !live.is_empty() => {
                        world.focus_window(live[next(live.len())], now);
                        if next(2) == 0 {
                            world.maximize(now);
                        }
                    }
                    11 if world.focus().is_some() => resize(&mut world, next(300) as f64 - 150.0, now),
                    _ if !live.is_empty() => {
                        let window = live[next(live.len())];
                        let (other, side, dir) = (live[next(live.len())], sides[next(4)], dirs[next(4)]);
                        let what = next(6);
                        edit(&mut world, |world| match what {
                            0 if world.contains_window(window) => world.toggle_float(window, now),
                            1 if world.contains_window(window) => {
                                world.toggle_pin(window, now);
                            }
                            2 => world.toggle_split(now),
                            3 => world.move_focused(dir, now),
                            what if world.contains_window(window) => {
                                let Some(tile) = world.tree.tile_of(other) else { return };
                                let target =
                                    if what == 4 { DropTarget::Tab(tile) } else { DropTarget::Edge(tile, side) };
                                world.apply_drop(window, target, now);
                            }
                            _ => {}
                        });
                    }
                    _ => {}
                }
                world.tree.check_invariants();
                let mut all = world.tree.windows_in(world.tree.root());
                assert!(world.tree.floats().iter().all(|window| world.float_rect(*window).is_some()));
                all.extend(world.minimized());
                all.sort();
                live.sort();
                assert_eq!(all, live);
                assert!(world.focus().is_none_or(|window| world.contains_window(window)));
            }
        }
        assert!(undone > 500 && redone > 100, "{undone} undone, {redone} redone");
    }
}
