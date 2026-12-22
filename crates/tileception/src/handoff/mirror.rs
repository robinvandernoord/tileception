//! Mirroring: this machine's whole screen shown on another machine, as a
//! window there, or filling a browser's page.
//!
//! A machine requests mirroring with `Message::Mirror`. A paired browser can
//! reconnect at any time. It can mirror on connection if the local user
//! recently approved it, including by pairing it. If the browser lacks
//! approval when it connects or switches from extending to mirroring,
//! Tileception prompts the local user. Mirroring shows the screen that was
//! active at the time of the request. Its frame, with the pointer, is drawn into a
//! texture of its own the way a projector's mirror is (`mirroring.rs`), then
//! scaled to the size the viewer has for it and sent as the window `MIRROR`
//! through a picture stream like any shared window's (`stream.rs`). The
//! viewer's pointer, buttons, wheel and keys work this machine as its own
//! would, outside the edges and windows shared otherwise.
//!
//! While a screen is watched, the bar names who watches it (clicking that
//! offers to stop) and a thin line runs around the screen.

use std::{
    collections::{BTreeMap, BTreeSet},
    time::{Duration, Instant},
};

use smithay::{
    backend::renderer::gles::GlesRenderer,
    output::Output,
    utils::{Logical, Point, Size},
};
use tileception_core::Rect;
use tileception_handoff::{Features, Gesture, MIRROR, Message, PeerId, TouchPhase};
use tileception_notify::Urgency;

use super::{HandoffCommand, Link, stream::Stream};
use crate::{
    Tileception,
    gestures::{GestureKey, Motion},
    render::OutputElement,
    zoom::Frame,
};

/// The app id the screen window has where it is shown.
pub(crate) const APP_ID: &str = "tileception-mirror";

/// Someone watching one of this machine's screens.
pub(crate) struct Watch {
    /// The screen it watches, by name.
    pub(crate) output: String,
    /// None when the picture thread could not start.
    stream: Option<Stream>,
    /// The screen's last frame, at its own size.
    frame: Option<Frame>,
    /// The size the viewer has for it, in its pixels.
    wanted: Option<(u32, u32)>,
    /// The fingers its viewer has down.
    touches: BTreeSet<u32>,
    health: Health,
}

impl Watch {
    /// How the viewer keeps up, in words.
    pub(crate) fn health(&self) -> String {
        self.health.describe(self.stream.as_ref())
    }
}

/// How a viewer keeps up with what it is shown, for `handoff status` and the
/// log.
pub(super) struct Health {
    since: Instant,
    /// When the viewer last showed a picture and last used its input.
    shown: Option<Instant>,
    pub(super) used: Option<Instant>,
    /// Pictures shown so far, and how often the viewer asked for its video
    /// to start again.
    pictures: u64,
    pub(super) video_lost: u64,
}

impl Default for Health {
    fn default() -> Self {
        Health { since: Instant::now(), shown: None, used: None, pictures: 0, video_lost: 0 }
    }
}

impl Health {
    /// The viewer shows another picture.
    pub(super) fn answered(&mut self) {
        self.shown = Some(Instant::now());
        self.pictures += 1;
    }

    pub(super) fn describe(&self, stream: Option<&Stream>) -> String {
        let ago = |moment: Option<Instant>| {
            moment.map_or("never".into(), |moment| format!("{:.1} s ago", moment.elapsed().as_secs_f64()))
        };
        let waiting = match stream.and_then(Stream::unanswered) {
            Some(waiting) => format!("a picture is unanswered for {:.1} s", waiting.as_secs_f64()),
            None => "every picture was answered".into(),
        };
        format!(
            "{} pictures in {:.0} s, last shown {}, {waiting}, {}, last input {}, video restarted {} times",
            self.pictures,
            self.since.elapsed().as_secs_f64(),
            ago(self.shown),
            stream.map_or_else(String::new, |stream| stream.totals.link()),
            ago(self.used),
            self.video_lost
        )
    }
}

/// How long mirroring approval lasts after disconnect. Phone tabs often
/// sleep and reconnect.
const ALLOWED_AFTER: Duration = Duration::from_secs(15 * 60);

/// A picture that stays unanswered this long is worth a line in the log.
const NOTED: Duration = Duration::from_secs(3);

#[derive(Default)]
pub(crate) struct Watches {
    pub(crate) by_peer: BTreeMap<PeerId, Watch>,
    /// The notification that offers to stop them, while it shows.
    notice: Option<u32>,
    /// Notifications for resuming sharing or approving mirroring.
    pub(crate) retries: BTreeMap<PeerId, u32>,
    /// Mirroring approval by browser. `None` means the browser is connected.
    /// Otherwise the timestamp marks disconnection or approval while offline.
    allowed: BTreeMap<PeerId, Option<Instant>>,
}

impl Watches {
    /// Approves mirroring now if `connected` is true, or on the next
    /// connection within `ALLOWED_AFTER`.
    pub(crate) fn allow(&mut self, peer: PeerId, connected: bool) {
        self.allowed.insert(peer, if connected { None } else { Some(Instant::now()) });
    }

    /// Starts the `ALLOWED_AFTER` grace period when an approved browser disconnects.
    pub(crate) fn left(&mut self, peer: PeerId) {
        if let Some(away) = self.allowed.get_mut(&peer) {
            *away = Some(Instant::now());
        }
    }

    /// Checks the connected browser's mirroring approval and removes it if expired.
    pub(crate) fn may_mirror(&mut self, peer: PeerId) -> bool {
        match self.allowed.get(&peer) {
            Some(None) => true,
            Some(Some(away)) if away.elapsed() < ALLOWED_AFTER => {
                self.allowed.insert(peer, None);
                true
            }
            Some(Some(_)) => {
                self.allowed.remove(&peer);
                false
            }
            None => false,
        }
    }

    pub(crate) fn watching(&self, peer: PeerId) -> bool {
        self.by_peer.contains_key(&peer)
    }

    /// How long a picture has waited to be shown by `peer`: no time when
    /// none does, and `None` when nothing goes there.
    pub(crate) fn unanswered(&self, peer: PeerId) -> Option<Duration> {
        let stream = self.by_peer.get(&peer)?.stream.as_ref()?;
        Some(stream.unanswered().unwrap_or_default())
    }

    /// Whether `peer` has this finger down.
    pub(crate) fn touches(&self, peer: PeerId, contact: u32) -> bool {
        self.by_peer.get(&peer).is_some_and(|watch| watch.touches.contains(&contact))
    }

    pub(crate) fn touch(&mut self, peer: PeerId, contact: u32, down: bool) {
        let Some(watch) = self.by_peer.get_mut(&peer) else { return };
        if down {
            watch.touches.insert(contact);
        } else {
            watch.touches.remove(&contact);
        }
    }

    /// Lifts every finger of `peer`; whether it had any down.
    pub(crate) fn lift_all(&mut self, peer: PeerId) -> bool {
        self.by_peer.get_mut(&peer).is_some_and(|watch| !std::mem::take(&mut watch.touches).is_empty())
    }
}

/// How large the picture of a screen of `screen` pixels is when the viewer
/// has `wanted` pixels for it: as large as it fits with its shape kept,
/// never larger than the screen itself.
pub(crate) fn picture_size(screen: (i32, i32), wanted: Option<(u32, u32)>) -> (i32, i32) {
    let (width, height) = (f64::from(screen.0.max(1)), f64::from(screen.1.max(1)));
    let factor = wanted
        .map_or(1.0, |(across, down)| (f64::from(across.max(1)) / width).min(f64::from(down.max(1)) / height).min(1.0));
    (((width * factor).round() as i32).max(1), ((height * factor).round() as i32).max(1))
}

/// What the bar says about those who see a screen, and those who see a
/// window (with its title).
fn watched_label(screens: &[&str], windows: &[(&str, &str)]) -> Option<String> {
    /// Characters of a title that fit beside a name.
    const TITLE: usize = 24;
    match (screens, windows) {
        ([], []) => None,
        ([name], []) => Some(format!("{name} is watching")),
        ([], [(name, title)]) => {
            let short: String = title.chars().take(TITLE).collect();
            let more = if short.len() < title.len() { "\u{2026}" } else { "" };
            Some(format!("{name} sees {}{more}", short.trim_end()))
        }
        _ => {
            let names: BTreeSet<&str> = screens.iter().copied().chain(windows.iter().map(|(name, _)| *name)).collect();
            match names.len() {
                1 => names.first().map(|name| format!("{name} is watching")),
                count => Some(format!("{count} are watching")),
            }
        }
    }
}

/// Whether a message for the owner of a window is about the screen window.
fn for_screen(message: &Message) -> bool {
    let window = match message {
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
        | Message::WindowBack { window, .. } => *window,
        Message::ScreenGesture { .. } => return true,
        _ => return false,
    };
    window == MIRROR
}

impl Tileception {
    /// Shows the screen in use now to `peer`.
    pub(crate) fn start_watch(&mut self, peer: PeerId) -> Result<(), String> {
        let output = self.output.clone().ok_or("no screen to show")?;
        self.start_watch_of(peer, &output)
    }

    pub(super) fn start_watch_of(&mut self, peer: PeerId, output: &Output) -> Result<(), String> {
        let entry = self.handoff.peers.get(&peer).ok_or("that machine is gone")?;
        if !entry.features.has(Features::MIRROR) {
            return Err(format!("{} cannot show another screen", entry.name));
        }
        if self.handoff.watches.watching(peer) {
            return Ok(());
        }
        let messenger = self.handoff.messenger().ok_or("handoff is off")?;
        let codec = self.handoff.video_with(peer);
        let stream = Stream::start(peer, MIRROR, messenger, codec);
        let name = output.name();
        let bounds = super::output_bounds(output).unwrap_or_default();
        let machine = self.config.file.handoff.name.clone().unwrap_or_else(super::host_name);
        let viewer = entry.name.clone();
        let sent = self.handoff.send(
            peer,
            Message::WindowShown {
                window: MIRROR,
                title: format!("{machine} ({name})"),
                app_id: APP_ID.into(),
                width: bounds.w.round().max(1.0) as u32,
                height: bounds.h.round().max(1.0) as u32,
                grab: (0.5, 0.5),
                button: 0,
                float: false,
            },
        );
        if !sent {
            // A dismissed browser stays listed while away; it gets the screen
            // once it connects again.
            return Err(format!("{viewer} is not connected"));
        }
        tracing::info!("handoff: {viewer} watches {name}");
        let watch = Watch {
            output: name,
            stream,
            frame: None,
            wanted: None,
            touches: BTreeSet::new(),
            health: Health::default(),
        };
        self.handoff.watches.by_peer.insert(peer, watch);
        self.watches_changed();
        // What this machine copied can be pasted there.
        if !self.is_locked() {
            self.share_selections(peer);
        }
        Ok(())
    }

    /// Stops showing this machine's screen to `peer`, telling it unless it
    /// is gone.
    pub(crate) fn stop_watch(&mut self, peer: PeerId, tell: bool) -> bool {
        self.forget_touches(peer);
        let Some(watch) = self.handoff.watches.by_peer.remove(&peer) else { return false };
        tracing::info!("handoff: {peer:016x} no longer sees {}: {}", watch.output, watch.health());
        if tell {
            self.handoff.send(peer, Message::WindowGone { window: MIRROR });
        }
        // Whatever it held down through the screen comes up.
        self.forget_input(peer);
        self.watches_changed();
        true
    }

    /// The bar and the line around a watched screen or window change.
    pub(super) fn watches_changed(&mut self) {
        if self.watchers().next().is_none()
            && self.handoff.window_watches.is_empty()
            && let Some(notice) = self.handoff.watches.notice.take()
        {
            self.close_local_notification(notice);
        }
        self.schedule_render();
    }

    /// A machine or browser asks to see this machine's screen, or no longer.
    pub(crate) fn mirror_asked(&mut self, peer: PeerId, mirror: bool) {
        let Some(entry) = self.handoff.peers.get(&peer) else { return };
        if !entry.browser {
            if mirror {
                if let Err(error) = self.start_watch(peer) {
                    tracing::info!("handoff: cannot show this screen to {peer:016x}: {error}");
                }
            } else {
                self.stop_watch(peer, true);
            }
            return;
        }
        let waiting = !self.handoff.prompt.dismissed.contains(&peer);
        if entry.link == Link::Dismissed {
            if let Some(service) = &self.handoff.service {
                service.set_web_mirror(peer, mirror);
            }
            if waiting && !mirror {
                // A browser waiting for mirroring approval can switch to extending.
                self.withdraw_retry(peer);
                self.retry_peers(&[peer]);
                return;
            }
            // Reset the page's switch and prompt the local user, who must
            // approve mirroring or resume stopped sharing.
            self.handoff.send(peer, Message::Dismissed);
            if waiting {
                self.ask_to_mirror(peer);
            } else {
                self.offer_retry(peer);
            }
            return;
        }
        if mirror && !self.handoff.watches.may_mirror(peer) {
            // Record the browser's requested mode while the local user decides.
            if let Some(service) = &self.handoff.service {
                service.set_web_mirror(peer, true);
            }
            self.ask_before_mirroring(peer);
            return;
        }
        // A browser switches between mirroring and extending for good.
        self.switch_browser_mirror(peer, mirror);
    }

    /// Pauses all sharing while the browser waits for mirroring approval.
    /// This pause is temporary and is never saved as a stop.
    pub(crate) fn ask_before_mirroring(&mut self, peer: PeerId) {
        let Some(entry) = self.handoff.peers.get_mut(&peer) else { return };
        let was_linked = !matches!(entry.link, Link::Dismissed | Link::Asking { ours: None, theirs: _ });
        entry.link = Link::Dismissed;
        self.handoff.send(peer, Message::Dismissed);
        if was_linked {
            // Return the browser's windows to the local desktop, as when mirroring starts.
            self.unlink(peer);
            self.windows_peer_gone(peer);
            self.handoff.edges.forget(peer);
        }
        self.stop_watch(peer, true);
        self.drop_browser_screen(peer);
        self.ask_to_mirror(peer);
        self.schedule_render();
    }

    /// Asks the local user to approve screen mirroring for the browser.
    fn ask_to_mirror(&mut self, peer: PeerId) {
        let Some(name) = self.handoff.peers.get(&peer).map(|entry| entry.name.clone()) else { return };
        self.withdraw_retry(peer);
        let body = "It is paired with this computer. Allow it to see this screen and use its pointer and keyboard?";
        let allow = crate::commands::Command::Handoff(HandoffCommand::Retry(Some(format!("{peer:016x}"))));
        let buttons = vec![("Allow", Some(allow)), ("Ignore", None)];
        let summary = format!("{name} wants to mirror this screen");
        let notice = self.notify_locally_with(&summary, body, Urgency::Critical, buttons);
        self.handoff.watches.retries.insert(peer, notice);
    }

    /// A paired browser mirrors this machine's screen from now on, or
    /// extends it, also when it connects again.
    pub(crate) fn switch_browser_mirror(&mut self, peer: PeerId, mirror: bool) {
        // One forgotten meanwhile may still have messages waiting here.
        if !self.handoff.service.as_ref().is_some_and(|service| service.set_web_mirror(peer, mirror)) {
            return;
        }
        if self.handoff.peers.contains_key(&peer) {
            self.set_browser_mirror(peer, mirror);
        }
    }

    /// A browser mirrors this machine's screen from now on, or goes back to
    /// extending it, waiting to be placed at an edge.
    pub(crate) fn set_browser_mirror(&mut self, peer: PeerId, mirror: bool) {
        let Some(entry) = self.handoff.peers.get_mut(&peer) else { return };
        if mirror {
            // Not watching: it was away when this user allowed it again.
            if entry.link == Link::Mirror && self.handoff.watches.watching(peer) {
                return;
            }
            let was_linked =
                !matches!(entry.link, Link::Dismissed | Link::Mirror | Link::Asking { ours: None, theirs: _ });
            entry.link = Link::Mirror;
            self.set_dismissed(peer, false);
            if was_linked {
                // Its windows come home: it shows the whole screen instead.
                self.handoff.send(peer, Message::Dismissed);
                self.unlink(peer);
                self.windows_peer_gone(peer);
                self.handoff.edges.forget(peer);
                self.drop_browser_screen(peer);
            }
            if let Err(error) = self.start_watch(peer) {
                tracing::info!("handoff: cannot show this screen to {peer:016x}: {error}");
            }
        } else {
            if matches!(entry.link, Link::Linked { .. }) {
                // It extends already: its screen goes on.
                return;
            }
            if entry.link == Link::Mirror {
                entry.link = Link::Asking { ours: None, theirs: true };
            }
            self.stop_watch(peer, true);
            // Back where it was this session, if anywhere.
            if let Some(edge) = self.handoff.browser_edges.get(&peer).cloned()
                && let Err(error) = self.place_peer(peer, edge)
            {
                tracing::info!("handoff: {peer:016x} cannot go back to its edge: {error}");
            }
        }
        self.schedule_render();
    }

    /// A message about the screen window from the machine watching it.
    /// Gives the message back when it is not about that.
    pub(crate) fn watch_message(&mut self, peer: PeerId, message: Message) -> Option<Message> {
        if !for_screen(&message) {
            return Some(message);
        }
        // A page's own screen takes the page's size, also ahead of being one.
        if let Message::WindowSize { width, height, room, .. } = message
            && self.becomes_screen(peer)
            && self.handoff.peers.get(&peer).is_some_and(|entry| entry.link != Link::Mirror)
        {
            self.browser_page_sized(peer, width, height, room);
            return None;
        }
        if !self.handoff.watches.watching(peer) {
            return None;
        }
        if !matches!(message, Message::WindowAck { .. } | Message::WindowVideoLost { .. } | Message::WindowSize { .. })
            && let Some(watch) = self.handoff.watches.by_peer.get_mut(&peer)
        {
            watch.health.used = Some(Instant::now());
        }
        match message {
            Message::WindowTouch { contact, phase, across, down, .. } => {
                self.watch_touch(peer, contact, phase, across, down);
            }
            Message::WindowSize { width, height, .. } => {
                if let Some(watch) = self.handoff.watches.by_peer.get_mut(&peer) {
                    watch.wanted = Some((width.clamp(1, 16384), height.clamp(1, 16384)));
                }
                self.schedule_render();
            }
            Message::WindowPointer { across, down, .. } => self.watch_pointer(peer, across, down),
            Message::WindowButton { button, pressed, .. } => self.remote_button(peer, button, pressed),
            Message::WindowScroll { scroll, .. } => self.remote_scroll(peer, scroll),
            Message::WindowKey { key, pressed, .. } => self.remote_key(peer, key, pressed),
            Message::ScreenGesture { fingers, gesture } => self.watch_gesture(peer, fingers, gesture),
            Message::WindowAck { serial, .. } => {
                if let Some(watch) = self.handoff.watches.by_peer.get_mut(&peer) {
                    watch.health.answered();
                    let waited = watch.stream.as_ref().and_then(Stream::unanswered).unwrap_or_default();
                    if waited >= NOTED {
                        tracing::info!(
                            "handoff: {peer:016x} shows {} again, after {:.1} s without an answer: {}",
                            watch.output,
                            waited.as_secs_f64(),
                            watch.health()
                        );
                    }
                    if let Some(stream) = watch.stream.as_mut() {
                        stream.acked(serial);
                    }
                }
                self.schedule_render();
            }
            Message::WindowVideoLost { .. } => {
                if let Some(watch) = self.handoff.watches.by_peer.get_mut(&peer) {
                    watch.health.video_lost += 1;
                    if let Some(stream) = watch.stream.as_ref() {
                        stream.video_lost();
                    }
                }
            }
            Message::WindowClose { .. } | Message::WindowBack { .. } => {
                let browser = self.handoff.peers.get(&peer).is_some_and(|entry| entry.browser);
                if browser {
                    self.mirror_asked(peer, false);
                } else {
                    self.stop_watch(peer, true);
                }
            }
            // The keyboard and pointer here are whoever uses them last.
            _ => {}
        }
        None
    }

    /// A point of the picture `peer` sees: the screen, and where on it.
    fn watched_point(&self, peer: PeerId, across: f64, down: f64) -> Option<(Output, Point<f64, Logical>)> {
        if !across.is_finite() || !down.is_finite() {
            return None;
        }
        let watch = self.handoff.watches.by_peer.get(&peer)?;
        let output = self.output_named(&watch.output)?;
        let screen = super::output_bounds(&output)?;
        let picture = watch.stream.as_ref().map(Stream::size).filter(|size| size.0 > 0 && size.1 > 0);
        let (width, height) = picture.unwrap_or((screen.w as i32, screen.h as i32));
        let fraction = |offset: f64, length: i32| (offset / f64::from(length.max(1))).clamp(0.0, 0.9999);
        Some((output, (fraction(across, width) * screen.w, fraction(down, height) * screen.h).into()))
    }

    /// The viewer uses this machine's input now: this machine's own comes
    /// back from wherever it went.
    pub(super) fn watcher_uses_input(&mut self) {
        if self.handoff.forwarding.is_some() {
            self.stop_forwarding(super::forward::Back::Home);
        }
        self.handoff.away = false;
    }

    /// A finger on a page that is a screen of this machine.
    fn watch_touch(&mut self, peer: PeerId, contact: u32, phase: TouchPhase, across: f64, down: f64) {
        // Lifting one always goes through, or it would stay down.
        if phase == TouchPhase::Down && !self.remote_input_allowed(peer) {
            return;
        }
        let Some((output, point)) = self.watched_point(peer, across, down) else { return };
        if phase == TouchPhase::Down {
            self.watcher_uses_input();
        }
        self.browser_touch(peer, contact, phase, &output, point);
    }

    /// The viewer's pointer over the screen, in the picture's pixels.
    fn watch_pointer(&mut self, peer: PeerId, across: f64, down: f64) {
        if !self.remote_input_allowed(peer) {
            return;
        }
        let Some((output, point)) = self.watched_point(peer, across, down) else { return };
        self.watcher_uses_input();
        let position = if self.handoff.screens.is_of(peer, &output.name()) {
            self.browser_screen_used(&output);
            point
        } else {
            // `desktop_motion` starts from the screen in use.
            let here = self.output.as_ref().map(|current| current.current_location()).unwrap_or_default();
            self.desktop_motion(point + (output.current_location() - here).to_f64())
        };
        let time = self.input_time();
        self.on_motion(position, time);
        self.schedule_render();
    }

    /// Fingers on the viewer's touchscreen made a gesture: it runs as on this
    /// machine's own touchscreen, or its touchpad when the touchscreen has no
    /// binding for it, where the pointer is (the viewer moves it to the
    /// fingers first).
    fn watch_gesture(&mut self, peer: PeerId, fingers: u8, gesture: Gesture) {
        if !self.remote_input_allowed(peer) {
            return;
        }
        let motion = match gesture {
            Gesture::SwipeLeft => Motion::Left,
            Gesture::SwipeRight => Motion::Right,
            Gesture::SwipeUp => Motion::Up,
            Gesture::SwipeDown => Motion::Down,
            Gesture::PinchIn => Motion::In,
            Gesture::PinchOut => Motion::Out,
        };
        let mods = self.gesture_mods();
        let fingers = u32::from(fingers.clamp(3, 5));
        // What the touchscreen has no binding for runs as on the touchpad,
        // such as four fingers for the overview.
        let touch = GestureKey::Touch(fingers, motion);
        let gesture =
            if self.config.lookup(mods, touch.key()).is_some() { touch } else { GestureKey::Pad(fingers, motion) };
        self.run_gesture_key(gesture, mods);
        self.schedule_render();
    }

    /// Drops pictures of watched screens not sent yet, as the session locks.
    pub(super) fn pause_watches(&mut self) {
        for watch in self.handoff.watches.by_peer.values_mut() {
            watch.frame = None;
            if let Some(stream) = watch.stream.as_mut() {
                stream.restart();
            }
        }
    }

    /// Sends new pictures of watched screens, none while the session is
    /// locked. Called once a frame.
    pub(crate) fn process_watches(&mut self, renderer: &mut GlesRenderer) {
        if self.handoff.watches.by_peer.is_empty() || self.is_locked() {
            return;
        }
        let peers: Vec<PeerId> = self.handoff.watches.by_peer.keys().copied().collect();
        for peer in peers {
            let Some(watch) = self.handoff.watches.by_peer.get_mut(&peer) else { continue };
            if !self.handoff.screens.due(peer) && self.handoff.screens.is_of(peer, &watch.output) {
                continue;
            }
            if watch.stream.as_ref().is_none_or(Stream::waiting) {
                continue;
            }
            let name = watch.output.clone();
            let frame = watch.frame.take();
            let Some(output) = self.output_named(&name) else {
                // The screen went.
                self.stop_watch(peer, true);
                continue;
            };
            let drawn = self.with_output(&output, |state| state.draw_watched(renderer, frame)).flatten();
            let Some(watch) = self.handoff.watches.by_peer.get_mut(&peer) else { continue };
            let Some(frame) = drawn else { continue };
            let size = picture_size((frame.size.w, frame.size.h), watch.wanted);
            let Some(stream) = watch.stream.as_mut() else { continue };
            match super::stream::capture_frame(renderer, stream, &frame, size) {
                // Pixels per logical pixel is the viewer's to decide: it
                // shows the picture at whatever size it asked for.
                Ok(Some(captured)) => stream.queue(MIRROR, 1.0, false, captured),
                Ok(None) => {}
                Err(error) => tracing::warn!("handoff: picture of {name}: {error}"),
            }
            watch.frame = Some(frame);
        }
    }

    /// Draws the context screen's whole frame, pointer included, into
    /// `frame` (a new one when it has another size).
    fn draw_watched(&mut self, renderer: &mut GlesRenderer, frame: Option<Frame>) -> Option<Frame> {
        // The shapes of the last draw are used again. Otherwise each would
        // get a new id, which counts as a change, so a still screen would be
        // sent over and over.
        if let Some(shapes) = self.shapes.get() {
            shapes.next_frame(self.output.as_ref());
        }
        let pointer = self.drawn_pointer(renderer);
        let scene = self.scene(renderer, None);
        let elements: Vec<&OutputElement> = pointer.iter().chain(&scene.elements).collect();
        let (width, height) = scene.size;
        let size: Size<i32, smithay::utils::Physical> = (width, height).into();
        let mut frame = match frame.filter(|frame| frame.size == size) {
            Some(frame) => frame,
            None => match Frame::new(renderer, size) {
                Ok(frame) => frame,
                Err(error) => {
                    tracing::warn!("handoff: cannot draw the watched screen: {error}");
                    return None;
                }
            },
        };
        if let Err(error) = frame.draw(renderer, &elements, scene.clear) {
            tracing::warn!("handoff: cannot draw the watched screen: {error}");
            return None;
        }
        Some(frame)
    }

    /// Those who see a screen that is not their own.
    fn watchers(&self) -> impl Iterator<Item = (PeerId, &Watch)> {
        let watches = self.handoff.watches.by_peer.iter().map(|(peer, watch)| (*peer, watch));
        watches.filter(|(peer, watch)| !self.handoff.screens.is_of(*peer, &watch.output))
    }

    /// Bar label for those who see a screen or a window: one name (and the
    /// window's), or a count.
    pub(crate) fn watchers_label(&self) -> Option<String> {
        let screens: Vec<&str> = self.watchers().filter_map(|(peer, _)| self.watcher_name(peer)).collect();
        let windows: Vec<(&str, &str)> = self
            .handoff
            .window_watches
            .watchers()
            .filter_map(|(peer, _, title)| Some((self.watcher_name(peer)?, title)))
            .collect();
        watched_label(&screens, &windows)
    }

    fn watcher_name(&self, peer: PeerId) -> Option<&str> {
        self.handoff.peers.get(&peer).map(|entry| entry.name.as_str())
    }

    /// The bar's mark was clicked: offers to stop each watcher.
    pub(crate) fn offer_stop_watching(&mut self) {
        let watchers: Vec<(bool, String)> = self
            .watchers()
            .filter_map(|(peer, _)| self.handoff.peers.get(&peer).map(|entry| (entry.browser, entry.name.clone())))
            .collect();
        let windows: Vec<String> = self
            .handoff
            .window_watches
            .watchers()
            .filter_map(|(peer, _, title)| Some(format!("{} sees {title:?}", self.watcher_name(peer)?)))
            .collect();
        if watchers.is_empty() && windows.is_empty() {
            return;
        }
        if let Some(old) = self.handoff.watches.notice.take() {
            self.close_local_notification(old);
        }
        let names: Vec<&str> = watchers.iter().map(|(_, name)| name.as_str()).collect();
        let screen = match names.as_slice() {
            [] => None,
            [name] => Some(format!("{name} sees this screen")),
            _ => Some(format!("{} see this screen", names.join(", "))),
        };
        let summary = screen.iter().chain(&windows).cloned().collect::<Vec<_>>().join("; ");
        let sees = match (watchers.is_empty(), windows.is_empty()) {
            (false, true) => "They see everything on this screen and can use its pointer and keyboard.",
            (true, _) => "Only that window shows there, with its menus and dialogs, and it can be used from there.",
            (false, false) => {
                "Those who see this screen see everything on it and can use its pointer and keyboard; the others see \
                 and use one window."
            }
        };
        let browsers = watchers.iter().filter(|(browser, _)| *browser).count();
        let after = match (browsers, watchers.len() - browsers) {
            (0, 0) => "You can show the window again at any time.",
            (_, 0) => "A stopped browser sees nothing until you allow it again.",
            (0, _) => "A stopped computer can show this screen again.",
            _ => "A stopped browser sees nothing until you allow it again; a computer can show this screen again.",
        };
        let body = format!("{sees} Choose Stop to end that now. {after}");
        let stop = crate::commands::Command::Handoff(HandoffCommand::Unwatch(None));
        let buttons = vec![("Stop", Some(stop)), ("Keep", None)];
        let notice = self.notify_locally_with(&summary, &body, Urgency::Normal, buttons);
        self.handoff.watches.notice = Some(notice);
    }

    /// The offer to allow a stopped browser again no longer applies.
    pub(crate) fn withdraw_retry(&mut self, peer: PeerId) {
        if let Some(notice) = self.handoff.watches.retries.remove(&peer) {
            self.close_local_notification(notice);
        }
    }

    /// A browser this user stopped connected again, or asks to share: offers
    /// to allow it. It shares nothing until then.
    pub(crate) fn offer_retry(&mut self, peer: PeerId) {
        let Some(name) = self.handoff.peers.get(&peer).map(|entry| entry.name.clone()) else { return };
        self.withdraw_retry(peer);
        let mirror = self.handoff.service.as_ref().is_some_and(|service| service.web_mirrors(peer));
        let body = if mirror {
            "You stopped sharing with it. Allow it to see this screen and use its pointer and keyboard again?"
        } else {
            "You stopped sharing with it. Allow it to extend this screen again?"
        };
        let allow = crate::commands::Command::Handoff(HandoffCommand::Retry(Some(format!("{peer:016x}"))));
        let buttons = vec![("Allow", Some(allow)), ("Ignore", None)];
        let notice = self.notify_locally_with(&format!("{name} wants to connect"), body, Urgency::Normal, buttons);
        self.handoff.watches.retries.insert(peer, notice);
    }

    /// Ends the watching of this machine's screen and windows by one or all.
    /// A browser that only saw a window stays as it is otherwise.
    pub(crate) fn unwatch(&mut self, peer: Option<PeerId>) -> Result<(), String> {
        let windows = self.stop_window_watches(peer, true);
        let peers: Vec<PeerId> = match peer {
            Some(peer) => vec![peer],
            None => self.watchers().map(|(peer, _)| peer).collect(),
        };
        let peers: Vec<PeerId> = peers.into_iter().filter(|peer| self.handoff.watches.watching(*peer)).collect();
        if peers.is_empty() && windows == 0 {
            return Err("nobody watches this screen or a window of it".into());
        }
        for peer in peers {
            let browser = self.handoff.peers.get(&peer).is_some_and(|entry| entry.browser);
            self.stop_watch(peer, true);
            if browser {
                // Stopped from here: it shares nothing until asked again.
                self.dismiss_peer(peer);
            }
        }
        Ok(())
    }

    /// The line around a watched screen, so its user sees it is watched.
    pub(crate) fn watched_elements(&self, renderer: &mut GlesRenderer) -> Vec<OutputElement> {
        let Some(output) = self.output.as_ref() else { return Vec::new() };
        // A mirrored window that covers the screen has no frame of its own
        // to show that it is watched.
        let covers = self.fullscreen.is_some_and(|window| self.handoff.window_watches.mirrored(window));
        if !covers && !self.watchers().any(|(_, watch)| watch.output == output.name()) {
            return Vec::new();
        }
        let area = self.output_rect();
        let line = self.theme.danger.alpha(0.85);
        let edge = 2.0;
        let mut painter = crate::ui::Painter::new(self, renderer);
        painter.fill(Rect::new(area.x, area.y, area.w, edge), line, 0.0);
        painter.fill(Rect::new(area.x, area.bottom() - edge, area.w, edge), line, 0.0);
        painter.fill(Rect::new(area.x, area.y + edge, edge, area.h - edge * 2.0), line, 0.0);
        painter.fill(Rect::new(area.right() - edge, area.y + edge, edge, area.h - edge * 2.0), line, 0.0);
        painter.finish()
    }

    // --- As the machine showing another's screen ---

    /// Asks another machine to show its screen here, as a window.
    pub(crate) fn mirror_peer(&mut self, peer: PeerId) -> Result<(), String> {
        let entry = self.handoff.peers.get(&peer).ok_or("that machine is gone")?;
        if entry.browser {
            return Err("a browser has no screen to show".into());
        }
        if !entry.features.has(Features::MIRROR) {
            return Err(format!("{} runs an older Tileception version that cannot mirror its screen", entry.name));
        }
        if let Some(window) = self.handoff.windows.mirror_of(peer) {
            let now = self.now();
            self.world.focus_window(window, now);
            self.apply_layout();
            return Ok(());
        }
        // Keys typed into it type with this machine's layout.
        self.tell_keymap(peer);
        self.handoff.windows.screens_asked.insert(peer);
        self.handoff.send(peer, Message::Mirror { wanted: true });
        Ok(())
    }

    /// Stops showing another machine's screen here.
    pub(crate) fn unmirror_peer(&mut self, peer: PeerId) -> Result<(), String> {
        let window = self.handoff.windows.mirror_of(peer).ok_or("its screen is not shown here")?;
        self.handoff.send(peer, Message::Mirror { wanted: false });
        self.drop_remote(window);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_browser_mirrors_without_asking_only_soon_after_a_yes() {
        let mut watches = Watches::default();
        // A browser paired long ago or requesting mirroring on its own needs approval.
        assert!(!watches.may_mirror(1));
        // Pairing grants approval for the first connection.
        watches.allow(1, false);
        assert!(watches.may_mirror(1));
        // Approval lasts through the connection and a quick reconnect.
        assert!(watches.may_mirror(1));
        watches.left(1);
        assert!(watches.may_mirror(1));
        // After the grace period expires, each request needs approval.
        watches.left(1);
        watches.allowed.insert(1, Some(Instant::now() - ALLOWED_AFTER));
        assert!(!watches.may_mirror(1));
        assert!(!watches.may_mirror(1));
        // Disconnecting grants no approval to an unapproved browser.
        watches.left(2);
        assert!(!watches.may_mirror(2));
    }

    #[test]
    fn a_picture_fits_what_the_viewer_has_and_keeps_its_shape() {
        assert_eq!(picture_size((3840, 2160), Some((1920, 1200))), (1920, 1080));
        assert_eq!(picture_size((1920, 1080), Some((540, 1200))), (540, 304));
    }

    #[test]
    fn a_picture_is_never_larger_than_the_screen() {
        assert_eq!(picture_size((1280, 800), Some((2560, 1600))), (1280, 800));
        assert_eq!(picture_size((1280, 800), None), (1280, 800));
    }

    #[test]
    fn the_bar_names_a_single_watcher_and_its_window() {
        assert_eq!(watched_label(&[], &[]), None);
        assert_eq!(watched_label(&["Phone"], &[]).as_deref(), Some("Phone is watching"));
        assert_eq!(watched_label(&[], &[("Phone", "Notes")]).as_deref(), Some("Phone sees Notes"));
        let long = watched_label(&[], &[("Phone", "A very long title of a document \u{2014} Editor")]);
        assert_eq!(long.as_deref(), Some("Phone sees A very long title of a d\u{2026}"));
        // The same browser twice is still one.
        assert_eq!(watched_label(&["Phone"], &[("Phone", "Notes")]).as_deref(), Some("Phone is watching"));
        assert_eq!(watched_label(&["Desk"], &[("Phone", "Notes")]).as_deref(), Some("2 are watching"));
    }

    #[test]
    fn only_messages_about_the_screen_window_are_the_watch_s() {
        assert!(for_screen(&Message::WindowAck { window: MIRROR, serial: 1 }));
        assert!(!for_screen(&Message::WindowAck { window: 4, serial: 1 }));
        // As shown on a viewer, never one the owner gets.
        assert!(!for_screen(&Message::WindowGone { window: MIRROR }));
    }
}
