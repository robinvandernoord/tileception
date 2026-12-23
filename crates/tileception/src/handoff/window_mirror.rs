//! Mirroring one window: a window of this machine shown in a browser too,
//! while it stays in use here.
//!
//! Only this machine's user starts it (`handoff show-window`, or the
//! launcher), which is all the permission it takes: nothing else of this
//! machine shows. The picture holds the window with its menus and dialogs, and
//! never what overlaps it here. It goes through a stream like that of a window
//! shown elsewhere (`stream.rs`), at the size the page has for it; the
//! window itself keeps its size and place.
//!
//! The page can use the window. Its pointer and keys are this machine's own,
//! which belong to whoever used them last, but they reach that window alone:
//! positions in the picture are turned into places in the window, wherever it
//! is here, also when it is minimized or on a workspace not shown. It goes on
//! drawing then.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    time::{Duration, Instant},
};

use smithay::{
    backend::{input::TouchSlot, renderer::gles::GlesRenderer},
    desktop::WindowSurfaceType,
    input::touch::{DownEvent, MotionEvent, UpEvent},
    utils::{Logical, Point, Rectangle, SERIAL_COUNTER},
    xwayland::X11Surface,
};
use tileception_core::WindowId;
use tileception_handoff::{Features, Message, PeerId, TouchPhase};

use super::{
    Handoff,
    mirror::{Health, picture_size},
    stream::{Measured, Piece, Stream, bounds_of, capture},
    windows::certain_overlay_owner,
};
use crate::{
    Tileception,
    state::{app_id, blocking_dialog, is_modal, window_title},
};

/// Slots of fingers on mirrored windows, apart from this machine's own
/// touchscreens and from browsers' screens.
const SLOTS: u32 = 8192;
const FINGERS: u32 = 64;
/// Pictures whose layout is kept until the page shows them.
const LAYOUTS: usize = 16;

/// An X11 menu or tooltip, and where it is on the X screen.
type Overlay = (X11Surface, Rectangle<i32, Logical>);

/// What the page was last told of a window.
#[derive(Debug, Clone, PartialEq)]
struct Told {
    title: String,
    app_id: String,
    size: (u32, u32),
    hidden: bool,
}

/// Where the windows are in a picture, to find what is at a point of it.
#[derive(Debug, Clone, PartialEq)]
struct Layout {
    /// All of the picture, in logical pixels from the window's top left.
    bounds: Rectangle<i32, Logical>,
    /// Pixels of the picture per logical pixel.
    scale: f64,
    /// The window and its dialogs, the lowest first.
    windows: Vec<Placed>,
}

#[derive(Debug, Clone, PartialEq)]
struct Placed {
    window: WindowId,
    own: Rectangle<i32, Logical>,
    popups: Vec<Rectangle<i32, Logical>>,
    /// X11 menus, drawn over every window.
    overlays: Vec<Rectangle<i32, Logical>>,
}

impl Layout {
    fn new(windows: &[WindowId], pieces: &[Measured], scale: f64) -> Layout {
        let placed = windows.iter().zip(pieces).map(|(window, piece)| Placed {
            window: *window,
            own: piece.own,
            popups: piece.popups.clone(),
            overlays: piece.overlays.iter().map(|(_, rect)| *rect).collect(),
        });
        Layout { bounds: bounds_of(pieces), scale, windows: placed.collect() }
    }

    /// The window at a point of the picture, in its pixels, and where in it,
    /// in logical pixels from its top left. A window that holds the pointer
    /// (`held`) gets it wherever it is.
    fn hit(&self, across: f64, down: f64, held: Option<WindowId>) -> Option<(WindowId, Point<f64, Logical>)> {
        if !across.is_finite() || !down.is_finite() || self.scale <= 0.0 {
            return None;
        }
        let inside = |offset: f64, length: i32| (offset / self.scale).clamp(0.0, (f64::from(length) - 0.01).max(0.0));
        let point: Point<f64, Logical> = (inside(across, self.bounds.size.w), inside(down, self.bounds.size.h)).into();
        let point = point + self.bounds.loc.to_f64();
        let covers = |rect: &Rectangle<i32, Logical>| rect.to_f64().contains(point);
        let found = held
            .and_then(|held| self.windows.iter().find(|placed| placed.window == held))
            .or_else(|| self.windows.iter().rev().find(|placed| placed.overlays.iter().any(covers)))
            .or_else(|| {
                self.windows.iter().rev().find(|placed| covers(&placed.own) || placed.popups.iter().any(covers))
            })
            .or_else(|| self.windows.first())?;
        Some((found.window, point - found.own.loc.to_f64()))
    }
}

/// A browser that sees one of this machine's windows.
pub(crate) struct WindowWatch {
    stream: Stream,
    told: Told,
    /// The size the page has for the picture, in its pixels.
    wanted: Option<(u32, u32)>,
    /// How the pictures sent are laid out, by number; the first is the one
    /// the page shows, which its positions are in.
    layouts: VecDeque<(u64, Layout)>,
    /// The page's pointer, in the picture's pixels.
    pointer: Option<(f64, f64)>,
    /// The buttons it holds down, and the window they went down on.
    held: BTreeSet<u32>,
    held_on: Option<WindowId>,
    /// Which of the window and its dialogs takes the page's keys.
    typed: WindowId,
    /// The fingers it has down.
    touches: BTreeSet<u32>,
    health: Health,
}

impl WindowWatch {
    fn layout(&self) -> Option<&Layout> {
        self.layouts.front().map(|(_, layout)| layout)
    }

    /// The page shows picture `serial`: later positions are in that one.
    fn shown(&mut self, serial: u64) {
        while self.layouts.get(1).is_some_and(|(next, _)| *next <= serial) {
            self.layouts.pop_front();
        }
    }

    fn sent(&mut self, serial: u64, layout: Layout) {
        // A dialog that opens takes the keys, as it does here.
        let before: Vec<WindowId> = self
            .layouts
            .back()
            .map(|(_, last)| last.windows.iter().map(|placed| placed.window).collect())
            .unwrap_or_default();
        if let Some(opened) = layout.windows.iter().skip(1).rev().find(|placed| !before.contains(&placed.window)) {
            self.typed = opened.window;
        }
        if self.layouts.len() >= LAYOUTS {
            self.layouts.pop_front();
        }
        self.layouts.push_back((serial, layout));
    }
}

/// A mirrored window that has this machine's pointer, from a page.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Pointing {
    peer: PeerId,
    /// The window the page sees, and which of it and its dialogs the pointer
    /// is in.
    mirrored: WindowId,
    inside: WindowId,
}

#[derive(Default)]
pub(crate) struct WindowWatches {
    watches: BTreeMap<(PeerId, WindowId), WindowWatch>,
    pointing: Option<Pointing>,
}

impl WindowWatches {
    pub(crate) fn is_empty(&self) -> bool {
        self.watches.is_empty()
    }

    pub(crate) fn watching(&self, peer: PeerId) -> bool {
        self.watches.keys().any(|(watcher, _)| *watcher == peer)
    }

    pub(crate) fn shows(&self, peer: PeerId, window: WindowId) -> bool {
        self.watches.contains_key(&(peer, window))
    }

    /// Whether any browser sees `window` itself.
    pub(crate) fn mirrored(&self, window: WindowId) -> bool {
        self.watches.keys().any(|(_, mirrored)| *mirrored == window)
    }

    pub(crate) fn peers(&self) -> BTreeSet<PeerId> {
        self.watches.keys().map(|(peer, _)| *peer).collect()
    }

    /// Every browser that sees a window, with what the window is called.
    pub(crate) fn watchers(&self) -> impl Iterator<Item = (PeerId, WindowId, &str)> {
        self.watches.iter().map(|((peer, window), watch)| (*peer, *window, watch.told.title.as_str()))
    }

    fn list(&self, peer: Option<PeerId>) -> Vec<(PeerId, WindowId)> {
        self.watches.keys().filter(|(watcher, _)| peer.is_none_or(|peer| *watcher == peer)).copied().collect()
    }
}

impl Handoff {
    /// The mirrored window that has the pointer from a page, and that page.
    pub(super) fn mirror_pointed(&self) -> Option<(WindowId, PeerId)> {
        let pointing = self.window_watches.pointing?;
        // Closed, or another machine's pointer took over since.
        (self.windows.pointed == Some(pointing.inside)).then_some((pointing.mirrored, pointing.peer))
    }

    /// Whether a page has the pointer in `window`, itself mirrored or a
    /// dialog of one that is.
    pub(crate) fn page_points_into(&self, window: WindowId) -> bool {
        self.mirror_pointed().is_some() && self.windows.pointed == Some(window)
    }

    /// The connected browsers that can show a window: their names, too.
    pub(crate) fn window_viewers(&self) -> Vec<(PeerId, String)> {
        self.peers
            .iter()
            .filter(|(peer, entry)| {
                entry.browser && entry.features.has(Features::WINDOW_MIRROR) && self.connected(**peer)
            })
            .map(|(peer, entry)| (*peer, entry.name.clone()))
            .collect()
    }

    /// The browser `handoff show-window` means: the one named, or the only
    /// one connected.
    pub(super) fn find_window_viewer(&self, name: Option<&str>) -> Result<PeerId, String> {
        if let Some(name) = name {
            let peer = self.find(Some(name))?;
            let entry = self.peers.get(&peer).ok_or("that browser is gone")?;
            if !entry.browser {
                return Err(format!("{} is a computer; only a paired browser can show a single window", entry.name));
            }
            if !self.connected(peer) {
                return Err(format!("{} is not connected", entry.name));
            }
            return Ok(peer);
        }
        let mut browsers = self.peers.iter().filter(|(peer, entry)| entry.browser && self.connected(**peer));
        match (browsers.next(), browsers.next()) {
            (Some((peer, _)), None) => Ok(*peer),
            (None, _) => Err("no paired browser is connected".into()),
            _ => Err("more than one browser is connected; name one".into()),
        }
    }
}

/// A window and the dialogs that belong to it, given each window's parent:
/// every dialog after its parent, the oldest first.
fn with_dialogs(window: WindowId, parents: &BTreeMap<WindowId, WindowId>) -> Vec<WindowId> {
    let mut group = vec![window];
    let mut next = 0;
    while let Some(parent) = group.get(next).copied() {
        next += 1;
        for (child, _) in parents.iter().filter(|(_, over)| **over == parent) {
            // Programs may claim anything, circles included.
            if !group.contains(child) {
                group.push(*child);
            }
        }
    }
    group
}

/// The button and optional window at the start of a pointer grab.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Grab {
    button: u32,
    owner: Option<WindowId>,
}

/// Returns true if a held button blocks the page's pointer input because
/// the press started outside the mirrored window and its dialogs (`group`).
/// `presses` lists the originating windows for buttons held by this machine
/// or a peer. It includes presses without a grab, such as on a panel, and
/// tracks presses during a menu grab independently of the menu owner.
/// Pages hold the buttons in `by_page`.
fn held_elsewhere(
    grab: Option<Grab>,
    presses: &[Option<WindowId>],
    by_page: &BTreeSet<u32>,
    group: &[WindowId],
) -> bool {
    let grabbed = grab.filter(|grab| !by_page.contains(&grab.button)).map(|grab| grab.owner);
    grabbed.iter().chain(presses).any(|owner| owner.is_none_or(|owner| !group.contains(&owner)))
}

/// The window and mirror a message from a page is about.
fn about(message: &Message) -> Option<WindowId> {
    match message {
        Message::WindowSize { window, .. }
        | Message::WindowPointer { window, .. }
        | Message::WindowButton { window, .. }
        | Message::WindowScroll { window, .. }
        | Message::WindowLeave { window }
        | Message::WindowFocus { window, .. }
        | Message::WindowKey { window, .. }
        | Message::WindowAck { window, .. }
        | Message::WindowVideoLost { window }
        | Message::WindowClose { window }
        | Message::WindowTouch { window, .. }
        | Message::WindowBack { window, .. }
        | Message::Unmirror { window } => Some(WindowId(*window)),
        _ => None,
    }
}

impl Tileception {
    /// Shows `window` in a browser as well, while it stays here.
    pub(crate) fn start_window_watch(&mut self, peer: PeerId, window: WindowId) -> Result<(), String> {
        if self.is_locked() {
            return Err("the session is locked".into());
        }
        let entry = self.handoff.peers.get(&peer).ok_or("that browser is gone")?;
        let viewer = entry.name.clone();
        if !entry.browser {
            return Err(format!("{viewer} is a computer; only a paired browser can show a single window"));
        }
        if !entry.features.has(Features::WINDOW_MIRROR) {
            return Err(format!("the page open in {viewer} is too old to show a single window; reload it"));
        }
        if self.handoff.windows.is_remote(window) {
            return Err("that window is another machine's".into());
        }
        if self.handoff.windows.away.contains_key(&window) {
            return Err("that window is shown on another machine already".into());
        }
        if !self.windows.contains_key(&window) {
            return Err("there is no such window".into());
        }
        if self.handoff.window_watches.shows(peer, window) {
            return Ok(());
        }
        let told = self.window_told(window).ok_or("that window has not drawn yet")?;
        tracing::info!(window = window.0, "handoff: {viewer} sees {:?}", told.title);
        let messenger = self.handoff.messenger().ok_or("handoff is off")?;
        let codec = self.handoff.video_with(peer);
        let stream = Stream::start(peer, window.0, messenger, codec).ok_or("its pictures cannot be sent")?;
        if !self.handoff.send(peer, mirrored(window, &told)) {
            return Err(format!("{viewer} is not connected"));
        }
        let watch = WindowWatch {
            stream,
            told,
            wanted: None,
            layouts: VecDeque::new(),
            pointer: None,
            held: BTreeSet::new(),
            held_on: None,
            typed: window,
            touches: BTreeSet::new(),
            health: Health::default(),
        };
        self.handoff.window_watches.watches.insert((peer, window), watch);
        // Minimized, it is told that it shows again.
        self.lay_out_with(window);
        self.watches_changed();
        Ok(())
    }

    /// Stops showing a window in a browser, telling it unless it is gone.
    pub(crate) fn stop_window_watch(&mut self, peer: PeerId, window: WindowId, tell: bool) -> bool {
        self.let_go_of_window(peer, window);
        let Some(watch) = self.handoff.window_watches.watches.remove(&(peer, window)) else { return false };
        let (title, health) = (&watch.told.title, watch.health.describe(Some(&watch.stream)));
        tracing::info!(window = window.0, "handoff: {peer:016x} no longer sees {title:?}: {health}");
        if tell {
            self.handoff.send(peer, Message::WindowGone { window: window.0 });
        }
        self.lay_out_with(window);
        self.watches_changed();
        true
    }

    /// Stops every window shown in `peer`, or in any browser; how many.
    pub(crate) fn stop_window_watches(&mut self, peer: Option<PeerId>, tell: bool) -> usize {
        let watches = self.handoff.window_watches.list(peer);
        for (peer, window) in &watches {
            self.stop_window_watch(*peer, *window, tell);
        }
        watches.len()
    }

    /// A window closed, or goes to another machine: nothing mirrors it.
    pub(super) fn unmirror_window(&mut self, window: WindowId) {
        for (peer, mirrored) in self.handoff.window_watches.list(None) {
            if mirrored == window {
                self.stop_window_watch(peer, window, true);
            }
        }
    }

    /// Lays out the area a window is in, if it still is in one.
    pub(super) fn lay_out_with(&mut self, window: WindowId) {
        if !self.windows.contains_key(&window) {
            return;
        }
        if let Some(area) = self.area_for_window(window) {
            self.with_area(&area, Tileception::apply_layout);
        }
    }

    /// Whether a browser sees `window`: itself, or as a dialog of one.
    pub(crate) fn in_mirrored_window(&self, window: WindowId) -> bool {
        if self.handoff.window_watches.is_empty() {
            return false;
        }
        let mut next = Some(window);
        // No longer than there are windows, whatever the programs claim.
        for _ in 0..=self.windows.len() {
            let Some(current) = next else { return false };
            if self.handoff.window_watches.mirrored(current) {
                return true;
            }
            next = self.parent_window(current);
        }
        false
    }

    /// What a page is to know of a window; None before it drew.
    fn window_told(&mut self, window: WindowId) -> Option<Told> {
        let now = self.now();
        let hidden = !self.drawn_everywhere(now).iter().any(|drawn| drawn.window_id == window);
        let placed = self.windows.get(&window)?;
        let size = placed.geometry().size;
        (size.w > 0 && size.h > 0).then(|| Told {
            title: window_title(placed),
            app_id: app_id(placed),
            size: (size.w as u32, size.h as u32),
            hidden,
        })
    }

    /// The windows in the picture of `window`: itself, and its dialogs.
    fn mirrored_group(&self, window: WindowId) -> Vec<WindowId> {
        let parents: BTreeMap<WindowId, WindowId> = self
            .windows
            .keys()
            .filter(|dialog| **dialog != window && !self.handoff.windows.away.contains_key(dialog))
            .filter_map(|dialog| Some((*dialog, self.parent_window(*dialog)?)))
            .collect();
        with_dialogs(window, &parents)
    }

    /// Those windows with where they go: each dialog in the middle of its
    /// parent, wherever the user has it here.
    fn mirrored_pieces(&mut self, window: WindowId) -> (Vec<WindowId>, Vec<Measured>) {
        let group = self.mirrored_group(window);
        let mut overlays = self.mirrored_overlays(&group);
        let mut windows = Vec::new();
        let mut pieces: Vec<Measured> = Vec::new();
        for member in group {
            let Some(placed) = self.windows.get(&member).cloned() else { continue };
            let corner = if member == window {
                Point::default()
            } else {
                let parent = self.parent_window(member);
                let Some(over) = windows.iter().position(|placed| Some(*placed) == parent) else { continue };
                let (over, size) = (pieces[over].own, placed.geometry().size);
                over.loc + Point::from(((over.size.w - size.w) / 2, (over.size.h - size.h) / 2))
            };
            let overlays = overlays.remove(&member).unwrap_or_default();
            if let Some(measured) = (Piece { window: placed, corner, overlays }).measure() {
                windows.push(member);
                pieces.push(measured);
            }
        }
        // Without the window itself there is nothing to show its dialogs over.
        if windows.first() != Some(&window) {
            return (Vec::new(), Vec::new());
        }
        (windows, pieces)
    }

    /// The X11 menus and tooltips of these windows, lowest first. One that
    /// may be another window's stays out (`certain_overlay_owner`).
    fn mirrored_overlays(&mut self, group: &[WindowId]) -> BTreeMap<WindowId, Vec<Overlay>> {
        let mut found: BTreeMap<WindowId, Vec<Overlay>> = BTreeMap::new();
        let x11 = |window: &WindowId| self.windows.get(window).is_some_and(|window| window.x11_surface().is_some());
        if self.x11_overlays.is_empty() || !group.iter().any(x11) {
            return found;
        }
        let overlays: Vec<X11Surface> = self
            .x11_overlays
            .iter()
            .filter(|overlay| !self.handoff.windows.overlay_is_away(overlay))
            .cloned()
            .collect();
        // Also those shown elsewhere: a menu may be one of theirs.
        let all: Vec<WindowId> = self.windows.keys().copied().collect();
        let stacking = self.x11_stacking();
        let mut claimed = Vec::new();
        for overlay in overlays {
            let shown = self.programs_windows(&overlay, &all, &stacking);
            let Some(owner) = certain_overlay_owner(overlay.is_transient_for(), &shown, &claimed) else { continue };
            claimed.push((overlay.window_id(), owner, true));
            if group.contains(&owner) {
                let rect = self.overlay_geometry(&overlay);
                found.entry(owner).or_default().push((overlay, rect));
            }
        }
        found
    }

    /// Sends new pictures of mirrored windows, none while the session is
    /// locked, and keeps those drawing that no screen shows. Called once a
    /// frame.
    pub(super) fn process_window_watches(&mut self, renderer: &mut GlesRenderer) {
        if self.handoff.window_watches.is_empty() || self.is_locked() {
            return;
        }
        for (peer, window) in self.handoff.window_watches.list(None) {
            self.tell_mirrored(peer, window);
            let key = (peer, window);
            if self.handoff.window_watches.watches.get(&key).is_none_or(|watch| watch.stream.waiting()) {
                continue;
            }
            let (windows, pieces) = self.mirrored_pieces(window);
            if pieces.is_empty() {
                continue;
            }
            // Never sharper than the screen the window is on.
            let area = self.area_for_window(window);
            let full = area.and_then(|area| self.with_area(&area, |state| state.scale)).unwrap_or(self.scale);
            let bounds = bounds_of(&pieces);
            let pixels = |logical: i32| (f64::from(logical) * full).round() as i32;
            let whole = (pixels(bounds.size.w).max(1), pixels(bounds.size.h).max(1));
            let Some(watch) = self.handoff.window_watches.watches.get_mut(&key) else { continue };
            let size = picture_size(whole, watch.wanted);
            let scale = full * f64::from(size.0) / f64::from(whole.0);
            match capture(renderer, &mut watch.stream, &pieces, scale) {
                Ok(Some(captured)) => {
                    let captured = captured.into_one(watch.stream.size());
                    watch.stream.queue(window.0, 1.0, false, captured);
                    let serial = watch.stream.serial();
                    watch.sent(serial, Layout::new(&windows, &pieces, scale));
                }
                Ok(None) => {}
                Err(error) => tracing::warn!("handoff: picture of window {}: {error}", window.0),
            }
        }
        self.wake_mirrored();
    }

    /// Frame callbacks for mirrored windows that no screen gives any, so
    /// their programs go on drawing.
    fn wake_mirrored(&self) {
        let Some(output) = self.output.clone() else { return };
        let elapsed = self.start.elapsed();
        let mirrored: BTreeSet<WindowId> =
            self.handoff.window_watches.watches.keys().flat_map(|(_, window)| self.mirrored_group(*window)).collect();
        for window in mirrored.into_iter().filter(|window| self.minimized_anywhere(*window)) {
            if let Some(placed) = self.windows.get(&window) {
                placed.send_frame(&output, elapsed, Some(Duration::ZERO), |_, _| Some(output.clone()));
            }
        }
    }

    /// Tells a page when the title, the size or whether it shows changed.
    fn tell_mirrored(&mut self, peer: PeerId, window: WindowId) {
        let Some(told) = self.window_told(window) else { return };
        let Some(watch) = self.handoff.window_watches.watches.get_mut(&(peer, window)) else { return };
        if watch.told != told {
            watch.told = told.clone();
            self.handoff.send(peer, mirrored(window, &told));
        }
    }

    /// Drops pictures of mirrored windows not sent yet, as the session locks,
    /// and whatever their pages hold down.
    pub(super) fn pause_window_watches(&mut self) {
        for (peer, window) in self.handoff.window_watches.list(None) {
            self.let_go_of_window(peer, window);
        }
        for watch in self.handoff.window_watches.watches.values_mut() {
            watch.stream.restart();
        }
    }

    // --- The page's input ---

    /// A message about a mirrored window from the page that shows it. Gives
    /// the message back when it is not about one.
    pub(super) fn window_watch_message(&mut self, peer: PeerId, message: Message) -> Option<Message> {
        let Some(window) = about(&message) else { return Some(message) };
        let Some(watch) = self.handoff.window_watches.watches.get_mut(&(peer, window)) else {
            // One that just stopped may still be asked about.
            return (!matches!(message, Message::Unmirror { .. })).then_some(message);
        };
        match message {
            Message::WindowAck { serial, .. } => {
                watch.health.answered();
                watch.shown(serial);
                watch.stream.acked(serial);
            }
            Message::WindowVideoLost { .. } => {
                watch.health.video_lost += 1;
                watch.stream.video_lost();
            }
            // The size of its picture; the window keeps its own.
            Message::WindowSize { width, height, .. } => {
                watch.wanted = Some((width.clamp(1, 16384), height.clamp(1, 16384)));
            }
            Message::Unmirror { .. } | Message::WindowClose { .. } | Message::WindowBack { .. } => {
                self.stop_window_watch(peer, window, true);
            }
            // Letting go always goes through.
            Message::WindowLeave { .. } => self.mirror_left(peer, window),
            Message::WindowFocus { focused: false, .. } => self.mirror_unfocused(peer, window),
            Message::WindowFocus { .. } => {}
            Message::WindowButton { button, pressed: false, .. } => self.mirror_released(peer, window, button),
            Message::WindowTouch { contact, phase, across, down, .. } => {
                if phase != TouchPhase::Down || self.window_input_allowed(peer, window) {
                    self.mirror_touch(peer, window, contact % FINGERS, phase, (across, down));
                }
            }
            // Only of a key it still holds, and without taking the keyboard
            // back from whoever uses it now.
            Message::WindowKey { key, pressed: false, .. } => self.release_away_key(peer, key),
            Message::WindowKey { key, .. } => {
                if self.window_input_allowed(peer, window) {
                    self.mirror_key(peer, window, key);
                }
            }
            message => {
                if self.window_input_allowed(peer, window) {
                    self.mirror_pointer(peer, window, message);
                }
            }
        }
        self.schedule_render();
        None
    }

    /// Whether a page may use this window now. Not `remote_input_allowed`,
    /// which is for all of this machine: this page sees one window.
    fn window_input_allowed(&mut self, peer: PeerId, window: WindowId) -> bool {
        self.handoff.window_watches.shows(peer, window) && !self.is_locked() && !self.idle_activity()
    }

    /// Checks for a button held outside the mirrored `window` and its dialogs.
    /// Until release, the surface that received the press gets every pointer
    /// event regardless of where `away_pointer` sets focus.
    fn pointer_held_elsewhere(&self, window: WindowId) -> bool {
        let start = self.seat.get_pointer().and_then(|pointer| pointer.grab_start_data());
        let mut presses: Vec<_> = self.handoff.held.button_windows().map(|window| window.map(WindowId)).collect();
        if self.touch.presses() {
            presses.push(None);
        }
        // An open menu has a grab without a button.
        let grab = start.filter(|start| start.button != 0).map(|start| Grab {
            button: start.button,
            owner: start.focus.and_then(|(surface, _)| self.window_of(&surface)),
        });
        if grab.is_none() && presses.is_empty() {
            return false;
        }
        let by_page = self.handoff.window_watches.watches.values().flat_map(|watch| &watch.held).copied().collect();
        held_elsewhere(grab, &presses, &by_page, &self.mirrored_group(window))
    }

    /// Sends pointer motion, button presses and scrolling from the page to
    /// the mirrored window. Drops those events while a button is held outside
    /// the window and its dialogs.
    fn mirror_pointer(&mut self, peer: PeerId, window: WindowId, message: Message) {
        let key = (peer, window);
        let held_elsewhere = self.pointer_held_elsewhere(window);
        let Some(watch) = self.handoff.window_watches.watches.get_mut(&key) else { return };
        // Track the page's pointer even when dropping motion events, so the
        // next accepted click uses the latest position.
        if let Message::WindowPointer { across, down, .. } = message {
            watch.pointer = Some((across, down));
        }
        if held_elsewhere {
            return;
        }
        watch.health.used = Some(Instant::now());
        let Some((across, down)) = watch.pointer else { return };
        let Some((inside, point)) = watch.layout().and_then(|layout| layout.hit(across, down, watch.held_on)) else {
            return;
        };
        self.watcher_uses_input();
        let before = self.handoff.window_watches.pointing;
        if before.is_some_and(|before| (before.peer, before.mirrored) != key) {
            self.mirror_buttons_up();
        }
        // Also ahead of a press or the wheel: this machine's own pointer may
        // have taken it elsewhere since.
        self.handoff.window_watches.pointing = Some(Pointing { peer, mirrored: window, inside });
        self.away_pointer(inside, point.x, point.y);
        match message {
            Message::WindowButton { button, .. } => {
                if let Some(watch) = self.handoff.window_watches.watches.get_mut(&key) {
                    watch.held.insert(button);
                    watch.held_on = Some(inside);
                    watch.typed = inside;
                }
                self.away_button(button, true);
            }
            Message::WindowScroll { scroll, .. } => self.away_scroll(scroll),
            _ => {}
        }
    }

    fn mirror_released(&mut self, peer: PeerId, window: WindowId, button: u32) {
        let Some(watch) = self.handoff.window_watches.watches.get_mut(&(peer, window)) else { return };
        // Let go of already when this machine's own mouse took over.
        if !watch.held.remove(&button) {
            return;
        }
        if watch.held.is_empty() {
            watch.held_on = None;
        }
        self.away_button(button, false);
    }

    /// A key pressed for the window or the dialog in use. As with a window
    /// shown elsewhere, only that window gets it: no shortcut here runs.
    fn mirror_key(&mut self, peer: PeerId, window: WindowId, key: u32) {
        let group = self.mirrored_group(window);
        let modals: Vec<(WindowId, WindowId)> = group
            .iter()
            .filter(|dialog| self.windows.get(dialog).and_then(|dialog| dialog.toplevel()).is_some_and(is_modal))
            .filter_map(|dialog| Some((*dialog, self.parent_window(*dialog)?)))
            .collect();
        let Some(watch) = self.handoff.window_watches.watches.get_mut(&(peer, window)) else { return };
        if !group.contains(&watch.typed) {
            watch.typed = window;
        }
        let target = blocking_dialog(watch.typed, &modals).unwrap_or(watch.typed);
        watch.health.used = Some(Instant::now());
        self.watcher_uses_input();
        self.away_key(peer, target, key, true);
    }

    /// Lets go of the keys that pages hold down in mirrored windows, as this
    /// machine's own input takes over.
    pub(super) fn release_mirror_keys(&mut self) {
        for peer in self.handoff.window_watches.peers() {
            self.release_away_keys(peer);
        }
    }

    /// The page's pointer left the picture, or its page.
    fn mirror_left(&mut self, peer: PeerId, window: WindowId) {
        if self.handoff.mirror_pointed() == Some((window, peer)) {
            self.mirror_used_here();
        }
    }

    /// The page shows something else, or lost the keyboard.
    fn mirror_unfocused(&mut self, peer: PeerId, window: WindowId) {
        self.release_away_keys(peer);
        let typing = self.handoff.windows.typing;
        if let Some(typing) = typing.filter(|typing| self.mirrored_group(window).contains(typing)) {
            self.handoff.windows.typing = None;
            self.close_menus(typing);
            self.force_keyboard_focus_sync();
            self.lay_out_with(window);
        }
    }

    /// A finger on the picture, for a page that sends them as touch.
    fn mirror_touch(&mut self, peer: PeerId, window: WindowId, contact: u32, phase: TouchPhase, place: (f64, f64)) {
        let time = self.input_time();
        let Some(watch) = self.handoff.window_watches.watches.get_mut(&(peer, window)) else { return };
        watch.health.used = Some(Instant::now());
        let down = watch.touches.contains(&contact);
        let held = watch.held_on.filter(|_| down);
        let found = watch.layout().and_then(|layout| layout.hit(place.0, place.1, held));
        let slot = TouchSlot::from(Some(SLOTS + contact));
        let touch = self.seat.get_touch().expect("seat has touch");
        match phase {
            TouchPhase::Down if !down => {
                let Some((inside, point)) = found else { return };
                let Some(placed) = self.windows.get(&inside).cloned() else { return };
                watch.touches.insert(contact);
                watch.held_on = Some(inside);
                watch.typed = inside;
                self.watcher_uses_input();
                self.type_into(inside);
                let location = placed.geometry().loc.to_f64() + point;
                let focus = placed
                    .surface_under(location, WindowSurfaceType::ALL)
                    .map(|(surface, offset)| (surface, offset.to_f64()));
                let serial = SERIAL_COUNTER.next_serial();
                touch.down(self, focus, &DownEvent { slot, location, serial, time });
            }
            TouchPhase::Move if down => {
                let Some((inside, point)) = found else { return };
                let Some(origin) = self.windows.get(&inside).map(|placed| placed.geometry().loc) else { return };
                // Each finger stays with the surface it went down on.
                touch.motion(self, None, &MotionEvent { slot, location: origin.to_f64() + point, time });
            }
            TouchPhase::Up if down => {
                watch.touches.remove(&contact);
                if watch.touches.is_empty() && watch.held.is_empty() {
                    watch.held_on = None;
                }
                touch.up(self, &UpEvent { slot, serial: SERIAL_COUNTER.next_serial(), time });
            }
            TouchPhase::Cancel => return self.mirror_fingers_up(peer, window),
            _ => return,
        }
        touch.frame(self);
    }

    fn mirror_fingers_up(&mut self, peer: PeerId, window: WindowId) {
        let Some(watch) = self.handoff.window_watches.watches.get_mut(&(peer, window)) else { return };
        if !std::mem::take(&mut watch.touches).is_empty() {
            watch.held_on = None;
            let touch = self.seat.get_touch().expect("seat has touch");
            touch.cancel(self);
        }
    }

    /// Lifts the buttons that pages hold down in mirrored windows.
    fn mirror_buttons_up(&mut self) {
        let mut buttons = BTreeSet::new();
        for watch in self.handoff.window_watches.watches.values_mut() {
            buttons.append(&mut watch.held);
            if watch.touches.is_empty() {
                watch.held_on = None;
            }
        }
        for button in buttons {
            self.away_button(button, false);
        }
    }

    /// The pointer leaves the mirrored window a page had it in, letting go
    /// of what the page held down. Whoever takes it moves it next.
    pub(crate) fn mirror_lets_go(&mut self) {
        if let Some(pointing) = self.handoff.window_watches.pointing.take() {
            self.mirror_buttons_up();
            if self.handoff.windows.pointed == Some(pointing.inside) {
                self.handoff.windows.pointed = None;
            }
        }
    }

    /// The pointer is used here again, without moving first: it goes back
    /// from a mirrored window to where it shows here.
    pub(crate) fn mirror_used_here(&mut self) {
        if self.handoff.window_watches.pointing.is_none() {
            return;
        }
        self.mirror_lets_go();
        let time = self.input_time();
        self.on_motion(self.pointer, time);
        // A page's click raised its X11 window over the one that has the
        // pointer now, and the X server would give that one's clicks to it.
        let focus = self.seat.get_pointer().and_then(|pointer| pointer.current_focus());
        let under = focus.and_then(|surface| self.window_id(&surface)).and_then(|window| self.windows.get(&window));
        if let Some(x11) = under.and_then(|window| window.x11_surface()).cloned() {
            self.raise_x11(&x11);
        }
    }

    /// A page lets go of a window: its buttons, fingers and keys come up, and
    /// this machine's pointer and keyboard are its own again.
    fn let_go_of_window(&mut self, peer: PeerId, window: WindowId) {
        if !self.handoff.window_watches.shows(peer, window) {
            return;
        }
        self.mirror_fingers_up(peer, window);
        if self.handoff.window_watches.pointing.is_some_and(|there| (there.peer, there.mirrored) == (peer, window)) {
            self.mirror_used_here();
        }
        self.mirror_unfocused(peer, window);
    }

    /// Lines for `handoff status` about windows mirrored to browsers.
    pub(super) fn mirrored_status(&self) -> Vec<String> {
        let watches = self.handoff.window_watches.watches.iter();
        watches
            .map(|((peer, window), watch)| {
                let viewer =
                    self.handoff.peers.get(peer).map_or_else(|| format!("{peer:016x}"), |entry| entry.name.clone());
                let hidden = if watch.told.hidden { ", hidden here" } else { "" };
                let health = watch.health.describe(Some(&watch.stream));
                format!("window {} {:?} is mirrored to {viewer}{hidden}; {health}", window.0, watch.told.title)
            })
            .collect()
    }
}

fn mirrored(window: WindowId, told: &Told) -> Message {
    Message::WindowMirrored {
        window: window.0,
        title: told.title.clone(),
        app_id: told.app_id.clone(),
        width: told.size.0,
        height: told.size.1,
        hidden: told.hidden,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: i32, top: i32, width: i32, height: i32) -> Rectangle<i32, Logical> {
        Rectangle::new((left, top).into(), (width, height).into())
    }

    fn placed(window: u64, own: Rectangle<i32, Logical>) -> Placed {
        Placed { window: WindowId(window), own, popups: Vec::new(), overlays: Vec::new() }
    }

    #[test]
    fn a_point_of_the_picture_is_a_place_in_the_window() {
        let layout =
            Layout { bounds: rect(0, 0, 400, 300), scale: 1.5, windows: vec![placed(1, rect(0, 0, 400, 300))] };
        assert_eq!(layout.hit(150.0, 75.0, None), Some((WindowId(1), (100.0, 50.0).into())));
        // Past the picture is its edge.
        let (_, point) = layout.hit(9000.0, -4.0, None).expect("the window");
        assert!(point.x > 399.0 && point.x < 400.0 && point.y == 0.0);
        assert_eq!(layout.hit(f64::NAN, 0.0, None), None);
    }

    #[test]
    fn a_menu_past_the_window_shifts_the_picture_and_not_the_places() {
        let mut window = placed(1, rect(0, 0, 400, 300));
        window.popups.push(rect(-50, 280, 200, 100));
        let layout = Layout { bounds: rect(-50, 0, 450, 380), scale: 2.0, windows: vec![window] };
        // The window's own corner, and the menu beside and below it.
        assert_eq!(layout.hit(100.0, 0.0, None), Some((WindowId(1), (0.0, 0.0).into())));
        assert_eq!(layout.hit(0.0, 700.0, None), Some((WindowId(1), (-50.0, 350.0).into())));
    }

    #[test]
    fn a_dialog_over_the_window_gets_what_is_on_it() {
        let windows = vec![placed(1, rect(0, 0, 400, 300)), placed(2, rect(100, 100, 200, 100))];
        let mut layout = Layout { bounds: rect(0, 0, 400, 300), scale: 1.0, windows };
        assert_eq!(layout.hit(110.0, 120.0, None), Some((WindowId(2), (10.0, 20.0).into())));
        assert_eq!(layout.hit(10.0, 20.0, None), Some((WindowId(1), (10.0, 20.0).into())));
        // A press holds the pointer until it is let go.
        assert_eq!(layout.hit(110.0, 120.0, Some(WindowId(1))), Some((WindowId(1), (110.0, 120.0).into())));
        // An X11 menu of the window is over the dialog.
        layout.windows[0].overlays.push(rect(90, 90, 50, 50));
        assert_eq!(layout.hit(110.0, 120.0, None), Some((WindowId(1), (110.0, 120.0).into())));
    }

    #[test]
    fn dialogs_come_after_the_window_they_belong_to() {
        let win = WindowId;
        let parents = BTreeMap::from([(win(5), win(1)), (win(3), win(5)), (win(4), win(1)), (win(9), win(8))]);
        assert_eq!(with_dialogs(win(1), &parents), vec![win(1), win(4), win(5), win(3)]);
        assert_eq!(with_dialogs(win(7), &parents), vec![win(7)]);
        // Two that claim each other.
        let circle = BTreeMap::from([(win(1), win(2)), (win(2), win(1))]);
        assert_eq!(with_dialogs(win(1), &circle), vec![win(1), win(2)]);
    }

    #[test]
    fn a_button_held_elsewhere_keeps_the_pointer_from_a_page() {
        let win = WindowId;
        let (none, left) = (BTreeSet::new(), BTreeSet::from([272]));
        // The mirrored window and its dialog.
        let group = [win(1), win(2)];
        let grab = |owner: Option<u64>| Some(Grab { button: 272, owner: owner.map(WindowId) });
        assert!(!held_elsewhere(None, &[], &none, &group));
        assert!(!held_elsewhere(grab(Some(1)), &[Some(win(1))], &none, &group));
        assert!(!held_elsewhere(grab(Some(2)), &[Some(win(2))], &none, &group));
        assert!(held_elsewhere(grab(Some(3)), &[Some(win(3))], &none, &group));
        // On empty desktop, or a drag carried in from another machine.
        assert!(held_elsewhere(grab(None), &[None], &none, &group));
        // A window shown on a peer can have a grab with no button tracked
        // locally.
        assert!(held_elsewhere(grab(Some(3)), &[], &none, &group));
        // Ignore grabs from page input, even in another mirrored window.
        assert!(!held_elsewhere(grab(Some(1)), &[], &left, &group));
        assert!(!held_elsewhere(grab(Some(3)), &[], &left, &group));
    }

    #[test]
    fn a_press_without_a_grab_of_its_own_counts_where_it_went_down() {
        // Check presses on a panel, in another window and in the mirrored
        // window or its menu. The result is the same with no grab or with a
        // menu grab, regardless of who opened the menu.
        let (none, group) = (BTreeSet::new(), [WindowId(1)]);
        assert!(held_elsewhere(None, &[None], &none, &group));
        assert!(held_elsewhere(None, &[Some(WindowId(3))], &none, &group));
        assert!(!held_elsewhere(None, &[Some(WindowId(1))], &none, &group));
        // A panel press blocks the page even with another button held in the window.
        assert!(held_elsewhere(None, &[Some(WindowId(1)), None], &none, &group));
    }

    #[test]
    fn the_page_s_input_and_wishes_are_about_a_window() {
        assert_eq!(about(&Message::Unmirror { window: 4 }), Some(WindowId(4)));
        assert_eq!(about(&Message::WindowAck { window: 4, serial: 1 }), Some(WindowId(4)));
        assert_eq!(about(&Message::Leave), None);
        // As shown on a viewer, never one the owner gets.
        assert_eq!(about(&Message::WindowGone { window: 4 }), None);
    }
}
