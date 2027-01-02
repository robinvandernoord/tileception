//! A browser that extends this machine is one more screen of it.
//!
//! While it is linked at an edge, a virtual output as large as its page
//! stands there. Windows, shortcuts, dragging, layout and the bar work on it
//! as on a monitor, as it is one to the rest of Tileception; its picture goes
//! to the page as a watched screen's does (`mirror.rs`), and the page's
//! touches, keys and pointer come back the same way. This machine's own input
//! never goes elsewhere for it, unlike with another machine.
//!
//! The pointer is never lost on it. The page acknowledges a picture only once
//! it drew it, so a page that stopped showing anything is known: the mouse
//! cannot move onto its screen, and leaves it at its next movement. Touching
//! the page does not take the mouse along either: it goes on where it was.
//!
//! The output is named after the browser, so a browser that comes back gets
//! its windows back as a monitor plugged in again does. For `GRACE` after
//! the connection is lost nothing moves at all.

use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

use smithay::{
    backend::{input::TouchSlot, renderer::gles::GlesRenderer},
    output::{Mode, Output, PhysicalProperties, Subpixel},
    reexports::calloop::{
        RegistrationToken,
        timer::{TimeoutAction, Timer},
    },
    utils::{Logical, Point, Transform},
};
use tileception_core::Rect;
use tileception_handoff::{Features, Message, PeerId, Room, TouchPhase};
use tileception_notify::Urgency;

use super::{Edge, Side, edges::free_span};
use crate::Tileception;

/// Names of browsers' screens start with this.
const PREFIX: &str = "browser-";
/// How long a lost browser keeps its screen.
const GRACE: Duration = Duration::from_secs(15);
/// A page that has not shown a picture for this long shows none.
const UNANSWERED: Duration = Duration::from_millis(1500);
/// How often programs on a browser's screen draw, and it is sent, at most.
const FRAME: Duration = Duration::from_millis(15);
/// The size until the page says its own: an upright phone.
const DEFAULT: PageSize = PageSize { pixels: (1080, 1920), scale: 2.5 };
/// The touch slots of a page's fingers, apart from a touchscreen's here.
const SLOTS: u32 = 4096;
const FINGERS: u32 = 64;

/// Whether an output is a browser's page.
pub(crate) fn is_browser_screen(output: &Output) -> bool {
    is_browser_screen_name(&output.name())
}

pub(crate) fn is_browser_screen_name(name: &str) -> bool {
    name.starts_with(PREFIX)
}

/// The page, in its device's pixels, and how many of them make a logical one.
#[derive(Debug, Clone, Copy, PartialEq)]
struct PageSize {
    pixels: (i32, i32),
    scale: f64,
}

impl PageSize {
    /// From what the page says: its size in pixels, and in its own units.
    fn new(width: u32, height: u32, room: Room) -> PageSize {
        let pixels = |length: u32| i32::try_from(length).unwrap_or(i32::MAX).clamp(64, 8192);
        let scale = f64::from(width) / f64::from(room.width.max(1));
        PageSize { pixels: (pixels(width), pixels(height)), scale: crate::scale::tidy(scale) }
    }

    fn mode(self) -> Mode {
        Mode { size: self.pixels.into(), refresh: 60_000 }
    }
}

struct BrowserScreen {
    output: Output,
    edge: Edge,
    size: PageSize,
    /// Takes the screen away, while its browser is lost.
    lost: Option<RegistrationToken>,
    /// When its programs were last told to draw, and whether that was in
    /// the frame being made now.
    ticked: Option<Instant>,
    due: bool,
}

#[derive(Default)]
pub(crate) struct BrowserScreens {
    by_peer: BTreeMap<PeerId, BrowserScreen>,
    /// Last reported size per connected page. Pages report only size changes,
    /// so keep the cached size even if their output is removed.
    sizes: BTreeMap<PeerId, PageSize>,
    /// Where the mouse was when a page was touched: it goes on there.
    mouse: Option<(Output, Point<f64, Logical>)>,
    /// The page's own input was used last: it shows its own pointer, or
    /// needs none for fingers, so this machine's stays out of sight there.
    touched: bool,
    /// A frame is on its way for a screen that just had one.
    waking: bool,
}

impl BrowserScreens {
    pub(crate) fn has(&self, peer: PeerId) -> bool {
        self.by_peer.contains_key(&peer)
    }

    pub(crate) fn peers(&self) -> Vec<PeerId> {
        self.by_peer.keys().copied().collect()
    }

    /// Returns the browser name recorded when its screen was created.
    pub(super) fn name_of(&self, peer: PeerId) -> Option<String> {
        self.by_peer.get(&peer).map(|screen| screen.output.physical_properties().model)
    }

    /// Returns the placement edge for the screen of `peer`.
    pub(super) fn edge_at(&self, peer: PeerId) -> Option<&Edge> {
        self.by_peer.get(&peer).map(|screen| &screen.edge)
    }

    /// Returns the last reported size for `peer`, even before its output
    /// is placed.
    fn size_for(&self, peer: PeerId) -> PageSize {
        self.sizes.get(&peer).copied().unwrap_or(DEFAULT)
    }

    /// Drops the cached size for a disconnected browser.
    pub(super) fn forget_size(&mut self, peer: PeerId) {
        self.sizes.remove(&peer);
    }

    /// Forgets every page's size, once handoff stops.
    pub(super) fn forget_sizes(&mut self) {
        self.sizes.clear();
    }

    /// Removes an output. Keeps the reported size while the browser is
    /// `connected` so it can be placed again without another size report.
    fn remove(&mut self, peer: PeerId, connected: bool) -> Option<BrowserScreen> {
        if !connected {
            self.forget_size(peer);
        }
        self.by_peer.remove(&peer)
    }

    /// Whether `output` is the page of `peer` itself.
    pub(crate) fn is_of(&self, peer: PeerId, output: &str) -> bool {
        self.by_peer.get(&peer).is_some_and(|screen| screen.output.name() == output)
    }

    /// Whether a picture of `peer`'s own screen may be made in this frame.
    pub(crate) fn due(&self, peer: PeerId) -> bool {
        self.by_peer.get(&peer).is_none_or(|screen| screen.due)
    }

    fn named(&self, output: &str) -> Option<(PeerId, &BrowserScreen)> {
        self.by_peer.iter().find(|(_, screen)| screen.output.name() == output).map(|(peer, screen)| (*peer, screen))
    }

    /// The edge a browser's screen stands at.
    pub(crate) fn edge_of(&self, output: &Output) -> Option<&Edge> {
        self.named(&output.name()).map(|(_, screen)| &screen.edge)
    }

    /// How many of its pixels make a logical one on a browser's screen.
    pub(crate) fn scale_of(&self, output: &Output) -> Option<f64> {
        self.named(&output.name()).map(|(_, screen)| screen.size.scale)
    }
}

/// Where a screen of `size` stands beside an edge of `anchor`: centred on the
/// part of the edge no other screen lies beyond.
pub(crate) fn beside(anchor: Rect, side: Side, size: (f64, f64), others: &[Rect]) -> (i32, i32) {
    let (whole, own) = match side {
        Side::Left | Side::Right => (anchor.h, size.1),
        Side::Top | Side::Bottom => (anchor.w, size.0),
    };
    let (start, length) = free_span(anchor, side, others).map_or((0.0, whole), |span| (span.start, span.length));
    let along = start + (length - own) / 2.0;
    let (across, down) = match side {
        Side::Left => (anchor.x - size.0, anchor.y + along),
        Side::Right => (anchor.right(), anchor.y + along),
        Side::Top => (anchor.x + along, anchor.y - size.1),
        Side::Bottom => (anchor.x + along, anchor.bottom()),
    };
    (across.round() as i32, down.round() as i32)
}

impl Tileception {
    /// Whether `peer` is shown as a screen of this machine once linked.
    pub(super) fn becomes_screen(&self, peer: PeerId) -> bool {
        self.handoff.peers.get(&peer).is_some_and(|entry| entry.browser && entry.features.has(Features::SCREEN))
    }

    /// A browser was placed at `edge`: its screen stands there from now on.
    pub(super) fn link_browser_screen(&mut self, peer: PeerId, edge: Edge) {
        let name = self.handoff.peers.get(&peer).map(|entry| entry.name.clone()).unwrap_or_default();
        self.handoff.browser_edges.insert(peer, edge.clone());
        let side = match edge.side {
            Side::Left => tileception_handoff::Side::Left,
            Side::Right => tileception_handoff::Side::Right,
            Side::Top => tileception_handoff::Side::Top,
            Side::Bottom => tileception_handoff::Side::Bottom,
        };
        self.handoff.send(peer, Message::Placed { side });
        let size = self.handoff.screens.size_for(peer);
        let output = match self.handoff.screens.by_peer.get_mut(&peer) {
            Some(screen) => {
                // Back in time: its screen never went.
                if let Some(timer) = screen.lost.take() {
                    self.loop_handle.remove(timer);
                }
                screen.edge = edge;
                let output = screen.output.clone();
                self.size_browser_screen(peer, size);
                output
            }
            None => {
                let body = format!(
                    "It is a screen at the {} edge of {}. Move the pointer or drag windows there.",
                    edge.side.name(),
                    edge.output
                );
                self.notify_locally(&format!("{name} extends this desktop"), &body, Urgency::Normal);
                self.add_browser_screen(peer, &name, edge, size)
            }
        };
        tracing::info!(
            "handoff: {name} is the screen {} of {}x{} at scale {}",
            output.name(),
            size.pixels.0,
            size.pixels.1,
            size.scale
        );
        // Windows shown there one by one, by a page from before this.
        self.windows_peer_gone(peer);
        // A new connection: its picture starts over.
        self.stop_watch(peer, false);
        if let Err(error) = self.start_watch_of(peer, &output) {
            tracing::warn!("handoff: cannot show {} to {peer:016x}: {error}", output.name());
        }
        if self.is_locked() {
            self.handoff.send(peer, Message::Paused);
        }
        self.schedule_render();
    }

    fn add_browser_screen(&mut self, peer: PeerId, name: &str, edge: Edge, size: PageSize) -> Output {
        let output = Output::new(
            format!("{PREFIX}{:08x}", peer >> 32),
            PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: "Tileception".into(),
                model: name.into(),
            },
        );
        crate::edid::remember(&output, None);
        output.change_current_state(Some(size.mode()), Some(Transform::Normal), None, Some((0, 0).into()));
        output.set_preferred(size.mode());
        let screen = BrowserScreen { output: output.clone(), edge, size, lost: None, ticked: None, due: false };
        self.handoff.screens.by_peer.insert(peer, screen);
        self.connect_output(output.clone());
        output
    }

    /// What a page says its size is, such as when it is turned or its
    /// on-screen keyboard opens.
    pub(super) fn browser_page_sized(&mut self, peer: PeerId, width: u32, height: u32, room: Room) {
        let size = PageSize::new(width, height, room);
        self.handoff.screens.sizes.insert(peer, size);
        self.size_browser_screen(peer, size);
    }

    fn size_browser_screen(&mut self, peer: PeerId, size: PageSize) {
        let Some(screen) = self.handoff.screens.by_peer.get_mut(&peer) else { return };
        if screen.size == size {
            return;
        }
        let previous = screen.size.mode();
        screen.size = size;
        let output = screen.output.clone();
        output.change_current_state(Some(size.mode()), None, None, None);
        output.set_preferred(size.mode());
        if previous != size.mode() {
            output.delete_mode(previous);
        }
        self.with_output(&output, Tileception::apply_output_scale);
        self.arrange_outputs();
        self.schedule_render();
    }

    /// The connection to a browser went. Its screen stays a while, as most
    /// come back within seconds.
    pub(super) fn browser_screen_lost(&mut self, peer: PeerId) {
        let Some(screen) = self.handoff.screens.by_peer.get_mut(&peer) else { return };
        if screen.lost.is_some() {
            return;
        }
        tracing::info!("handoff: {} waits for its browser", screen.output.name());
        let timer = Timer::from_duration(GRACE);
        let timer = self.loop_handle.insert_source(timer, move |_, _, state| {
            if let Some(screen) = state.handoff.screens.by_peer.get_mut(&peer) {
                screen.lost = None;
                state.drop_browser_screen(peer);
            }
            TimeoutAction::Drop
        });
        match timer {
            Ok(timer) => screen.lost = Some(timer),
            Err(error) => {
                tracing::warn!("handoff: {error}");
                self.drop_browser_screen(peer);
            }
        }
    }

    /// Takes a browser's screen away: its windows move to another one, and
    /// return should the browser do so.
    pub(super) fn drop_browser_screen(&mut self, peer: PeerId) {
        self.withdraw_stop_extending(peer);
        if !self.handoff.screens.has(peer) {
            return;
        }
        self.stop_watch(peer, true);
        self.mouse_comes_home();
        let connected = self.handoff.connected(peer);
        let Some(screen) = self.handoff.screens.remove(peer, connected) else { return };
        if let Some(timer) = screen.lost {
            self.loop_handle.remove(timer);
        }
        tracing::info!("handoff: the screen {} goes", screen.output.name());
        self.remove_output(&screen.output);
        self.forget_connected_output(&screen.output);
        self.schedule_render();
    }

    /// Whether the page of a browser's screen shows what is sent to it.
    pub(crate) fn browser_screen_shows(&self, output: &Output) -> bool {
        let Some((peer, screen)) = self.handoff.screens.named(&output.name()) else { return false };
        screen.lost.is_none()
            && !self.is_locked()
            && self.handoff.watches.unanswered(peer).is_some_and(|waiting| waiting < UNANSWERED)
    }

    /// Whether the mouse may be on a screen. One of a browser that shows
    /// nothing is no place for it, unless there is no other.
    pub(crate) fn mouse_may_be_on(&self, output: &Output) -> bool {
        !is_browser_screen(output)
            || self.browser_screen_shows(output)
            || self.all_outputs().iter().all(is_browser_screen)
    }

    /// This machine's own mouse is used. Where a page was touched since, it
    /// goes on where it was; and it leaves a page that shows nothing.
    pub(crate) fn mouse_used(&mut self) {
        if self.handoff.screens.by_peer.is_empty() {
            return;
        }
        self.handoff.screens.touched = false;
        let Some(output) = self.output.clone().filter(is_browser_screen) else {
            self.handoff.screens.mouse = None;
            return;
        };
        if self.handoff.screens.mouse.is_some() {
            self.mouse_comes_home();
        } else if !self.mouse_may_be_on(&output) {
            tracing::info!("handoff: the mouse leaves {}, whose page shows nothing", output.name());
            self.mouse_comes_home();
        }
    }

    /// Brings the mouse and keyboard back from a browser's screen: where the
    /// mouse was before the page was touched, or the middle of the screen
    /// the browser is beside.
    pub(crate) fn mouse_comes_home(&mut self) -> bool {
        let before = self.handoff.screens.mouse.take();
        self.handoff.screens.touched = false;
        let Some(output) = self.output.clone().filter(is_browser_screen) else { return false };
        let before = before.filter(|(home, _)| self.output_named(&home.name()).is_some());
        let home = before.as_ref().map(|(home, _)| home.clone()).or_else(|| {
            let beside = self.handoff.screens.edge_of(&output).and_then(|edge| self.output_named(&edge.output));
            beside
                .filter(|output| !is_browser_screen(output))
                .or_else(|| self.all_outputs().into_iter().find(|output| !is_browser_screen(output)))
        });
        let Some(home) = home else { return false };
        // A window held by the mouse comes along.
        if let Some(drag) = self.move_drag {
            let _ = self.move_window_to_output(drag.window, &home);
        }
        self.activate_output(&home);
        let screen = self.output_rect();
        let point = before.map_or_else(
            || Point::from((screen.x + screen.w / 2.0, screen.y + screen.h / 2.0)),
            |(_, point)| {
                (point.x.clamp(screen.x, screen.right() - 1.0), point.y.clamp(screen.y, screen.bottom() - 1.0)).into()
            },
        );
        self.pointer = point;
        if let Some(drag) = self.move_drag.as_mut() {
            drag.target = None;
            drag.last = point;
        }
        let time = self.input_time();
        self.on_motion(point, time);
        self.schedule_render();
        true
    }

    /// A page's own pointer or finger is used on its screen at `point`.
    pub(super) fn browser_screen_used(&mut self, output: &Output) {
        if let Some(current) = self.output.clone().filter(|current| current != output) {
            if !is_browser_screen(&current) {
                self.handoff.screens.mouse = Some((current, self.pointer));
            }
            self.activate_output(output);
        }
        self.handoff.screens.touched = true;
    }

    /// Whether the pointer stays out of sight on the screen being drawn, as
    /// its page is used there.
    pub(crate) fn pointer_hidden_by_page(&self) -> bool {
        self.handoff.screens.touched && self.output.as_ref().is_some_and(is_browser_screen)
    }

    /// A finger on a watched screen, at `point` on it.
    pub(super) fn browser_touch(
        &mut self,
        peer: PeerId,
        contact: u32,
        phase: TouchPhase,
        output: &Output,
        point: Point<f64, Logical>,
    ) {
        let contact = contact % FINGERS;
        let slot = TouchSlot::from(Some(SLOTS + contact));
        let time = self.input_time();
        let down = self.handoff.watches.touches(peer, contact);
        match phase {
            TouchPhase::Down => {
                // One known already was lifted unseen.
                if down {
                    self.touch_up(slot, time);
                }
                self.browser_screen_used(output);
                self.handoff.watches.touch(peer, contact, true);
                self.touch_down(slot, point, time);
            }
            TouchPhase::Move if down => self.touch_motion(slot, point, time),
            TouchPhase::Up if down => {
                self.handoff.watches.touch(peer, contact, false);
                self.touch_up(slot, time);
            }
            TouchPhase::Cancel => self.forget_touches(peer),
            TouchPhase::Move | TouchPhase::Up => return,
        }
        self.touch_frame();
        self.schedule_render();
    }

    /// Takes away the fingers a page still has down.
    pub(super) fn forget_touches(&mut self, peer: PeerId) {
        if self.handoff.watches.lift_all(peer) {
            let time = self.input_time();
            self.touch_cancel(time);
        }
    }

    /// Runs browsers' screens, as a monitor's refresh does its own: what is
    /// shown counts as shown, and programs there draw their next frame.
    /// Called with every frame of the backend, whose rate may be another.
    pub(crate) fn process_browser_screens(&mut self, renderer: &mut GlesRenderer) {
        if self.handoff.screens.by_peer.is_empty() {
            return;
        }
        let now = Instant::now();
        let mut early = None;
        let mut due = Vec::new();
        for screen in self.handoff.screens.by_peer.values_mut() {
            let since = screen.ticked.map(|ticked| now.saturating_duration_since(ticked));
            screen.due = since.is_none_or(|since| since >= FRAME);
            if screen.due {
                screen.ticked = Some(now);
                due.push(screen.output.clone());
            } else {
                let wait = FRAME.saturating_sub(since.unwrap_or_default());
                early = Some(early.map_or(wait, |other: Duration| other.min(wait)));
            }
        }
        let elapsed = self.start.elapsed();
        for output in due {
            let shown = self.with_output(&output, |state| {
                state.update_bar();
                state.process_special_captures(renderer);
                state.process_captures(renderer, None);
                if let Some(feedback) = state.presentation_feedback(None) {
                    crate::frame_timing::presented_now(feedback, crate::frame_timing::refresh_of(&output));
                }
                for (_, window) in state.windows.iter().filter(|(window_id, _)| state.screen_shows(**window_id)) {
                    window.send_frame(&output, elapsed, Some(Duration::ZERO), |_, _| Some(output.clone()));
                }
                state.send_layer_frames(elapsed);
                let batch = state.take_fifo_barriers();
                state.fifo_in_flight(batch)
            });
            if let Some(frame) = shown.flatten() {
                // Once the backend has its renderer back, which the commits
                // this frees may need.
                self.loop_handle.insert_idle(move |state| state.release_fifo_frame(frame));
            }
        }
        if let Some(wait) = early.filter(|_| !self.handoff.screens.waking) {
            let timer = self.loop_handle.insert_source(Timer::from_duration(wait), |_, _, state| {
                state.handoff.screens.waking = false;
                state.schedule_render();
                TimeoutAction::Drop
            });
            self.handoff.screens.waking = timer.is_ok();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_s_size_and_scale_come_from_what_it_says() {
        let room = Room { left: 0, top: 0, width: 412, height: 915 };
        let size = PageSize::new(1082, 2402, room);
        assert_eq!(size.pixels, (1082, 2402));
        assert!((size.scale - 2.625).abs() < 0.01);
        // Nonsense still makes a screen.
        let size = PageSize::new(0, u32::MAX, Room::default());
        assert_eq!(size.pixels, (64, 8192));
        assert!(size.scale > 0.0);
    }

    fn screen(size: PageSize) -> BrowserScreen {
        let physical = PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: String::new(),
            model: String::new(),
        };
        let edge = Edge { output: "headless".into(), side: Side::Right };
        let output = Output::new(format!("{PREFIX}test"), physical);
        BrowserScreen { output, edge, size, lost: None, ticked: None, due: false }
    }

    #[test]
    fn a_page_s_size_is_kept_until_its_browser_is_gone() {
        let said = PageSize { pixels: (1280, 720), scale: 1.0 };
        let mut screens = BrowserScreens::default();
        assert_eq!(screens.size_for(1), DEFAULT);
        // The browser reports its size before placement.
        screens.sizes.insert(1, said);
        assert_eq!(screens.size_for(1), said);
        // The browser stays connected after output removal and sends no new size.
        screens.by_peer.insert(1, screen(said));
        assert!(screens.remove(1, true).is_some());
        assert_eq!(screens.size_for(1), said);
        // The browser disconnected before output removal. Other sizes stay cached.
        screens.sizes.insert(2, said);
        screens.by_peer.insert(1, screen(said));
        assert!(screens.remove(1, false).is_some());
        assert_eq!(screens.size_for(1), DEFAULT);
        assert_eq!(screens.sizes.keys().copied().collect::<Vec<_>>(), [2]);
        // Never placed, or handoff stopped.
        screens.forget_size(2);
        assert!(screens.sizes.is_empty());
        screens.sizes.insert(3, said);
        screens.forget_sizes();
        assert!(screens.sizes.is_empty());
    }

    #[test]
    fn a_lost_browser_extends_until_its_screen_goes() {
        use crate::handoff::{Handoff, Link, Peer};
        let size = PageSize { pixels: (1280, 720), scale: 1.0 };
        let mut handoff = Handoff::default();
        // A disconnected browser with a retained screen.
        let mut lost = screen(size);
        let physical = PhysicalProperties { model: "Chrome on Android".into(), ..lost.output.physical_properties() };
        lost.output = Output::new(format!("{PREFIX}lost"), physical);
        handoff.screens.by_peer.insert(1, lost);
        assert_eq!(handoff.extending(), [(1, "Chrome on Android".into())]);
        assert_eq!(handoff.find_viewer("chrome on android"), Ok(1));
        assert_eq!(handoff.find_viewer("0000000000000001"), Ok(1));
        assert!(handoff.find_viewer("Edge").is_err());
        // An ID match wins over another browser's name, even if the
        // browser with that ID is disconnected.
        let link = Link::Asking { ours: None, theirs: false };
        let peer =
            |name: &str| Peer { name: name.into(), link: link.clone(), features: Features::SCREEN, browser: true };
        handoff.peers.insert(0, peer("0000000000000001"));
        assert_eq!(handoff.find_viewer("0000000000000001"), Ok(1));
        handoff.peers.insert(1, peer("Chrome"));
        assert_eq!(handoff.find_viewer("0000000000000001"), Ok(1));
        assert_eq!(handoff.find(Some("0000000000000001")), Ok(1));
        handoff.peers.clear();
        // The browser stops extending when it switches to mirroring.
        let peer = Peer { name: "Chrome".into(), link: Link::Mirror, features: Features::SCREEN, browser: true };
        handoff.peers.insert(1, peer);
        assert!(handoff.extending().is_empty());
        handoff.peers.clear();
        handoff.screens.remove(1, false);
        assert!(handoff.extending().is_empty());
    }

    #[test]
    fn a_browser_stands_centred_beside_its_edge() {
        let desk = Rect::new(0.0, 0.0, 1920.0, 1080.0);
        assert_eq!(beside(desk, Side::Right, (400.0, 800.0), &[]), (1920, 140));
        assert_eq!(beside(desk, Side::Left, (400.0, 800.0), &[]), (-400, 140));
        assert_eq!(beside(desk, Side::Top, (400.0, 800.0), &[]), (760, -800));
        assert_eq!(beside(desk, Side::Bottom, (400.0, 800.0), &[]), (760, 1080));
        // On what a shorter neighbour leaves of the edge.
        let tall = Rect::new(0.0, 0.0, 2560.0, 1440.0);
        let short = Rect::new(2560.0, 0.0, 1920.0, 640.0);
        assert_eq!(beside(tall, Side::Right, (400.0, 800.0), &[short]), (2560, 640));
    }
}
