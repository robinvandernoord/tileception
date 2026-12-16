//! Pictures of this machine's windows shown on another.
//!
//! Once a frame, each such window is drawn into a texture of its own. What
//! changed since the last picture (the damage) is read back and handed to a
//! thread that compresses it and queues it behind other traffic. The next
//! picture waits until the other machine says this one arrived, so a slow
//! network lowers the rate instead of piling pictures up.
//!
//! Where both machines have the video codec, the thread also looks for a
//! part of the window that plays video and sends that part as H.264 while
//! it moves (`tileception_handoff::video`); everything else, and that part
//! once it stands still, is tiles as before.
//!
//! The pointer over such a window goes along too: when the other machine's
//! pointer is over it and its program sets a pointer picture of its own,
//! that picture is sent whenever it changes. A shape it asks for by name is
//! sent from this machine's cursor theme, frame by frame when it is animated.

use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            Bind, Offscreen,
            damage::OutputDamageTracker,
            element::{
                AsRenderElements, Kind,
                surface::{WaylandSurfaceRenderElement, render_elements_from_surface_tree},
                texture::TextureRenderElement,
            },
            gles::{GlesRenderer, GlesTexture},
        },
    },
    desktop::{PopupManager, Window, utils::bbox_from_surface_tree},
    input::pointer::{CursorIcon, CursorImageAttributes, CursorImageStatus},
    reexports::wayland_server::{Resource, backend::ObjectId, protocol::wl_surface::WlSurface},
    utils::{Buffer, IsAlive, Logical, Rectangle, Scale, Size, Transform},
    wayland::compositor::with_states,
    xwayland::X11Surface,
};
use tileception_core::WindowId;
use tileception_handoff::{
    Area, Header, Message, Messenger, PeerId, PointerImage, VideoPart, pack, pack_pointer,
    video::{self, codec::Codec},
};

use crate::{
    Tileception,
    capture::read_region,
    render::{OutputElement, enlarged, physical_point},
};

/// How long to wait for a picture to arrive before sending the next anyway.
const ACK_WAIT: Duration = Duration::from_secs(2);

/// A picture's pixels, the areas of it that changed, and where the window
/// and its popups are in it.
pub(crate) struct Captured {
    pixels: Vec<u8>,
    changed: Vec<Area>,
    body: Area,
    popups: Vec<Area>,
}

/// The largest picture sent, in pixels on a side.
const LARGEST: i32 = 16384;

/// What the pointer over one of this machine's windows shown elsewhere
/// looked like when that machine was last told.
#[derive(Default)]
pub(crate) struct CursorCapture {
    told: Option<(WindowId, Told)>,
    texture: Option<GlesTexture>,
    damage: Option<OutputDamageTracker>,
    size: (i32, i32),
    /// The theme, for shapes programs ask for by name.
    named: Option<crate::cursor::Cursor>,
    /// Each named shape's frames packed once, so an animation going round
    /// packs nothing new.
    packed: HashMap<(CursorIcon, usize), PointerImage>,
}

#[derive(Debug, Clone, PartialEq)]
enum Told {
    Default,
    Hidden,
    /// The theme frame and scale last sent for a named shape.
    Named(CursorIcon, usize, f64),
    /// The program's own pointer surface, sent again whenever it changes.
    Surface(ObjectId),
}

impl CursorCapture {
    fn forget(&mut self) {
        let named = self.named.take();
        let packed = std::mem::take(&mut self.packed);
        *self = CursorCapture::default();
        self.named = named;
        self.packed = packed;
    }
}

struct Job {
    /// Dropped, even halfway, once the stream's round moved past this one.
    round: u64,
    header: Header,
    pixels: Vec<u8>,
    changed: Vec<Area>,
}

/// What a stream sent so far, for `handoff status`.
#[derive(Default)]
pub(crate) struct Sent {
    pictures: AtomicU64,
    tile_bytes: AtomicU64,
    video_frames: AtomicU64,
    video_bytes: AtomicU64,
    /// The size of the area sent as video now, 0 when none is.
    video_width: AtomicU64,
    video_height: AtomicU64,
}

impl Sent {
    /// One line's worth: how much went as tiles and as video.
    pub(crate) fn summary(&self) -> String {
        let megabytes = |bytes: &AtomicU64| bytes.load(Ordering::Relaxed) as f64 / 1e6;
        let mut summary = format!(
            "{} pictures, {:.2} MB of tiles",
            self.pictures.load(Ordering::Relaxed),
            megabytes(&self.tile_bytes)
        );
        let frames = self.video_frames.load(Ordering::Relaxed);
        if frames > 0 {
            summary.push_str(&format!(", {:.2} MB of video in {frames} frames", megabytes(&self.video_bytes)));
        }
        let (width, height) = (self.video_width.load(Ordering::Relaxed), self.video_height.load(Ordering::Relaxed));
        if width > 0 {
            summary.push_str(&format!(", video now {width}x{height}"));
        }
        summary
    }

    fn playing(&self, area: Option<Area>) {
        let (width, height) = area.map_or((0, 0), |area| (area.width, area.height));
        self.video_width.store(u64::from(width), Ordering::Relaxed);
        self.video_height.store(u64::from(height), Ordering::Relaxed);
    }
}

pub(crate) struct Stream {
    texture: Option<GlesTexture>,
    damage: Option<OutputDamageTracker>,
    /// The picture's size in pixels.
    size: (i32, i32),
    serial: u64,
    /// When the last picture went, until it arrived.
    sent: Option<Instant>,
    /// Since when pictures wait for an answer.
    unanswered: Option<Instant>,
    jobs: mpsc::SyncSender<Job>,
    busy: Arc<AtomicBool>,
    /// Goes up whenever sharing pauses, so pictures still queued then are
    /// not sent after all.
    round: Arc<AtomicU64>,
    /// The other machine could not show a video frame: the next one has to
    /// be a key frame.
    key: Arc<AtomicBool>,
    pub(crate) totals: Arc<Sent>,
}

/// Where a stream's thread puts the messages for the other machine: the
/// link, or a recorder in tests.
trait Outlet: Send + 'static {
    /// Queues bulk data, waiting for room; false when the link is gone.
    fn bulk(&self, peer: PeerId, message: Message) -> bool;
}

impl Outlet for Messenger {
    fn bulk(&self, peer: PeerId, message: Message) -> bool {
        self.send_bulk(peer, message)
    }
}

/// The thread's side of a stream.
struct Worker<O: Outlet> {
    peer: PeerId,
    outlet: O,
    round: Arc<AtomicU64>,
    busy: Arc<AtomicBool>,
    key: Arc<AtomicBool>,
    totals: Arc<Sent>,
    /// None where either machine lacks the codec: tiles only.
    video: Option<video::Sender>,
    /// The round the video sender's state belongs to.
    video_round: u64,
    /// The last picture sent, for sending its video area as tiles once the
    /// video stands still.
    last: Option<Job>,
    started: Instant,
}

impl<O: Outlet> Worker<O> {
    fn current(&self, round: u64) -> bool {
        self.round.load(Ordering::Acquire) == round
    }

    /// Sends the tiles of `areas`. False when the connection is gone.
    fn send_tiles(&self, job: &Job, areas: &[Area]) -> bool {
        for message in pack(&job.header, &job.pixels, areas) {
            if !self.current(job.round) {
                break;
            }
            let bytes: usize = message.tiles.iter().map(|tile| tile.pixels.len()).sum();
            if !self.outlet.bulk(self.peer, Message::WindowPicture(message)) {
                return false;
            }
            self.totals.tile_bytes.fetch_add(bytes as u64, Ordering::Relaxed);
        }
        true
    }

    /// Sends the parts of a video frame, as long as sharing was not paused
    /// since the picture they are from: like the tiles, nothing captured
    /// before a pause goes out after it, even when the frame was encoded or
    /// waited for room in the queue while sharing paused. False when the
    /// connection is gone.
    fn send_video(&self, round: u64, parts: Vec<VideoPart>) -> bool {
        for part in parts {
            if !self.current(round) {
                break;
            }
            let bytes = part.data.len() as u64;
            if !self.outlet.bulk(self.peer, Message::WindowVideo(part)) {
                return false;
            }
            self.totals.video_bytes.fetch_add(bytes, Ordering::Relaxed);
        }
        true
    }

    /// Sends one picture. False when the connection is gone.
    fn picture(&mut self, job: Job) -> bool {
        if !self.current(job.round) {
            return true;
        }
        let Some(sender) = self.video.as_mut() else {
            self.totals.pictures.fetch_add(1, Ordering::Relaxed);
            return self.send_tiles(&job, &job.changed);
        };
        // Pictures were dropped since the last one: what the other machine
        // shows is unknown, and video starts over.
        if self.video_round != job.round {
            sender.reset();
            self.video_round = job.round;
        }
        if self.key.swap(false, Ordering::AcqRel) {
            sender.want_key();
        }
        let now = self.started.elapsed();
        let outgoing = sender.picture(now, job.header.width, job.header.height, &job.pixels, &job.changed);
        let playing = sender.playing();
        self.totals.playing(playing);
        self.totals.pictures.fetch_add(1, Ordering::Relaxed);
        if !outgoing.video.is_empty() {
            self.totals.video_frames.fetch_add(1, Ordering::Relaxed);
        }
        // The frame first: the last message of the tiles shows the picture.
        if !self.send_video(job.round, outgoing.video) {
            return false;
        }
        let sent = self.send_tiles(&job, &outgoing.tiles);
        // Kept only while video plays: its area is sent from it once still.
        // Not a capture of a window nobody watches any more.
        self.last = playing.is_some().then_some(job);
        sent
    }

    /// No picture came for a while: a video that stands still is sent as
    /// tiles, from the last picture. False when the connection is gone.
    fn still(&mut self) -> bool {
        // A capture from before a pause is not sent, so not kept either.
        if self.last.as_ref().is_some_and(|job| !self.current(job.round)) {
            self.last = None;
        }
        let Some(sender) = self.video.as_mut() else { return true };
        let exact = sender.idle(self.started.elapsed());
        let playing = sender.playing();
        self.totals.playing(playing);
        let sent = match (exact, self.last.as_ref()) {
            (Some(area), Some(job)) => self.send_tiles(job, &[area]),
            _ => true,
        };
        // Video ended: the capture kept for its area (a whole window, 32 MiB
        // at 4K) is not needed again.
        if playing.is_none() {
            self.last = None;
        }
        sent
    }

    fn run(mut self, jobs: &mpsc::Receiver<Job>) {
        loop {
            let wait = self.video.as_ref().and_then(video::Sender::next_check);
            let job = match wait {
                Some(due) => match jobs.recv_timeout(due.saturating_sub(self.started.elapsed())) {
                    Ok(job) => Some(job),
                    Err(mpsc::RecvTimeoutError::Timeout) => None,
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                },
                None => match jobs.recv() {
                    Ok(job) => Some(job),
                    Err(mpsc::RecvError) => return,
                },
            };
            let connected = match job {
                Some(job) => {
                    let connected = self.picture(job);
                    self.busy.store(false, Ordering::Release);
                    connected
                }
                None => self.still(),
            };
            if !connected {
                return;
            }
        }
    }
}

impl Stream {
    /// Starts the thread that sends a window's pictures to `peer`. With
    /// `codec` (when both machines have it), video areas go as H.264.
    pub(crate) fn start(peer: PeerId, window: u64, messenger: Messenger, codec: Option<Codec>) -> Option<Stream> {
        Stream::start_with(peer, window, messenger, codec)
    }

    fn start_with(peer: PeerId, window: u64, outlet: impl Outlet, codec: Option<Codec>) -> Option<Stream> {
        let (jobs, receiver) = mpsc::sync_channel::<Job>(1);
        let round = Arc::new(AtomicU64::new(0));
        let busy = Arc::new(AtomicBool::new(false));
        let key = Arc::new(AtomicBool::new(false));
        let totals = Arc::new(Sent::default());
        let worker = Worker {
            peer,
            outlet,
            round: round.clone(),
            busy: busy.clone(),
            key: key.clone(),
            totals: totals.clone(),
            video: codec.map(|codec| video::Sender::new(codec, window)),
            video_round: 0,
            last: None,
            started: Instant::now(),
        };
        let started =
            std::thread::Builder::new().name("tileception-handoff-picture".into()).spawn(move || worker.run(&receiver));
        if let Err(error) = started {
            tracing::warn!("handoff: cannot send pictures of window {window}: {error}");
            return None;
        }
        Some(Stream {
            texture: None,
            damage: None,
            size: (0, 0),
            serial: 0,
            sent: None,
            unanswered: None,
            jobs,
            busy,
            round,
            key,
            totals,
        })
    }

    /// The other machine lost a video frame.
    pub(crate) fn video_lost(&self) {
        self.key.store(true, Ordering::Release);
    }

    pub(crate) fn acked(&mut self, serial: u64) {
        // Any answer shows that the other side still draws; a newer picture
        // waits from now on.
        self.unanswered = self.unanswered.filter(|_| serial != self.serial).map(|_| Instant::now());
        if serial == self.serial {
            self.sent = None;
        }
    }

    /// How long pictures have gone without an answer, while one waits.
    pub(crate) fn unanswered(&self) -> Option<Duration> {
        self.unanswered.map(|since| since.elapsed())
    }

    /// Pictures not sent yet are dropped, and the next one is a whole one.
    pub(crate) fn restart(&mut self) {
        self.round.fetch_add(1, Ordering::AcqRel);
        self.texture = None;
        self.damage = None;
        self.size = (0, 0);
        self.sent = None;
        self.unanswered = None;
    }

    pub(crate) fn waiting(&self) -> bool {
        self.busy.load(Ordering::Acquire) || self.sent.is_some_and(|since| since.elapsed() < ACK_WAIT)
    }

    /// The picture's size in pixels, as last captured.
    pub(crate) fn size(&self) -> (i32, i32) {
        self.size
    }

    /// Hands a captured picture of `window` to the thread that sends it.
    pub(crate) fn queue(&mut self, window: u64, scale: f64, grab: bool, captured: Captured) {
        let Captured { pixels, changed, body, popups } = captured;
        self.serial += 1;
        self.unanswered.get_or_insert_with(Instant::now);
        let header = Header {
            window,
            serial: self.serial,
            width: self.size.0 as u32,
            height: self.size.1 as u32,
            scale,
            body,
            popups,
            grab,
        };
        let round = self.round.load(Ordering::Acquire);
        self.busy.store(true, Ordering::Release);
        if self.jobs.try_send(Job { round, header, pixels, changed }).is_ok() {
            self.sent = Some(Instant::now());
        } else {
            // The worker is still sending an older picture. This capture
            // advanced damage tracking, so a dropped job must be followed by
            // a whole picture, never a delta. Keep any picture already in
            // flight intact. Only a pause invalidates its round; congestion
            // must not prevent a slow whole picture from ever finishing.
            self.texture = None;
            self.damage = None;
            self.size = (0, 0);
            self.busy.store(false, Ordering::Release);
            self.sent = Some(Instant::now());
        }
    }
}

impl Tileception {
    /// Drops pictures not sent yet of windows shown on `peer` (any machine
    /// without one), as sharing pauses.
    pub(crate) fn pause_streams(&mut self, peer: Option<PeerId>) {
        for away in self.handoff.windows.away.values_mut() {
            if peer.is_none_or(|peer| away.peer == peer)
                && let Some(stream) = away.stream.as_mut()
            {
                stream.restart();
            }
        }
    }

    /// Sends new pictures of this machine's windows shown elsewhere. Called
    /// by the backend once per frame, with its renderer.
    pub fn process_streams(&mut self, renderer: &mut GlesRenderer) {
        self.handoff.hold_pictures(self.is_locked());
        self.send_drag_preview();
        self.process_browser_screens(renderer);
        self.process_watches(renderer);
        if self.handoff.windows.away.is_empty() {
            return;
        }
        let paused: Vec<WindowId> = self
            .handoff
            .windows
            .away
            .iter()
            .filter(|(_, away)| self.is_locked() || self.handoff.active_edge(away.peer).is_none())
            .map(|(window, _)| *window)
            .collect();
        let windows: Vec<WindowId> = self.handoff.windows.away.keys().copied().collect();
        let scale = self.scale;
        for window in windows {
            let Some(placed) = self.windows.get(&window).cloned() else { continue };
            let overlays: Vec<(X11Surface, Rectangle<i32, Logical>)> = self
                .handoff
                .windows
                .overlays_of(window)
                .into_iter()
                .map(|overlay| {
                    let rect = self.overlay_geometry(&overlay);
                    (overlay, rect)
                })
                .collect();
            // A menu holds the pointer; a tooltip only shows.
            let grab = overlays.iter().any(|(overlay, _)| {
                use smithay::xwayland::xwm::WmWindowType;
                !matches!(overlay.window_type(), Some(WmWindowType::Tooltip | WmWindowType::Notification))
            });
            // None while the connection is lost.
            let Some(stream) = self.handoff.windows.away.get_mut(&window).and_then(|away| away.stream.as_mut()) else {
                continue;
            };
            // Nothing goes while sharing is paused, and the first picture
            // afterwards is a whole one.
            if paused.contains(&window) {
                stream.restart();
                continue;
            }
            if stream.waiting() {
                continue;
            }
            match capture(renderer, stream, &placed, &overlays, scale) {
                Ok(Some(captured)) => stream.queue(window.0, scale, grab, captured),
                Ok(None) => {}
                Err(error) => tracing::warn!("handoff: picture of window {}: {error}", window.0),
            }
            self.update_away_info(window);
        }
        self.send_away_cursor(renderer);
        // Not on any screen here, so frame callbacks keep them drawing.
        let Some(output) = self.output.clone() else { return };
        let elapsed = self.start.elapsed();
        for (window, away) in &self.handoff.windows.away {
            if away.stream.is_none() {
                continue;
            }
            if let Some(placed) = self.windows.get(window) {
                placed.send_frame(&output, elapsed, Some(Duration::ZERO), |_, _| Some(output.clone()));
            }
        }
    }
}

impl Tileception {
    /// Tells the machine whose pointer is over one of this machine's
    /// windows what its program wants the pointer to look like.
    fn send_away_cursor(&mut self, renderer: &mut GlesRenderer) {
        let windows = &self.handoff.windows;
        let target = windows
            .pointed
            .and_then(|window| {
                windows.away.get(&window).filter(|away| away.stream.is_some()).map(|away| (window, away.peer))
            })
            .filter(|(_, peer)| self.handoff.active_edge(*peer).is_some() && !self.is_locked());
        let Some((window, peer)) = target else {
            self.handoff.windows.cursor.forget();
            return;
        };
        let scale = self.scale;
        let status = self.cursor_status.clone();
        let capture = &mut self.handoff.windows.cursor;
        let (told, image) = match &status {
            CursorImageStatus::Named(icon) => {
                if capture.named.as_ref().is_none_or(|cursor| cursor.scale != scale) {
                    capture.named = Some(crate::cursor::Cursor::load(scale));
                    capture.packed.clear();
                }
                let Some(cursor) = capture.named.as_mut() else { return };
                let (frame, next) = cursor.shape(*icon);
                let told = Told::Named(*icon, frame.index, scale);
                let unchanged = capture.told.as_ref() == Some(&(window, told.clone()));
                // The theme's pixels are at hand: packed once per frame, no GPU.
                let image = (!unchanged).then(|| {
                    capture
                        .packed
                        .entry((*icon, frame.index))
                        .or_insert_with(|| {
                            let hotspot = (frame.hotspot.x.max(0) as u32, frame.hotspot.y.max(0) as u32);
                            pack_pointer(frame.width, frame.height, hotspot, scale, &frame.pixels)
                        })
                        .clone()
                });
                if let Some(wait) = next {
                    self.wake_for_cursor(wait);
                }
                let Some(image) = image else { return };
                (told, image)
            }
            CursorImageStatus::Surface(surface) if surface.alive() => {
                let told = Told::Surface(surface.id());
                if capture.told.as_ref() != Some(&(window, told.clone())) {
                    capture.forget();
                }
                match capture_pointer(renderer, capture, surface, scale) {
                    Ok(Some(image)) => (told, image),
                    Ok(None) => return,
                    Err(error) => {
                        tracing::warn!("handoff: pointer of window {}: {error}", window.0);
                        (told, PointerImage::Default)
                    }
                }
            }
            CursorImageStatus::Hidden => (Told::Hidden, PointerImage::Hidden),
            _ => (Told::Default, PointerImage::Default),
        };
        let capture = &mut self.handoff.windows.cursor;
        if !matches!(told, Told::Surface(_)) {
            if capture.told.as_ref() == Some(&(window, told.clone())) {
                return;
            }
            capture.forget();
        }
        capture.told = Some((window, told));
        self.handoff.send(peer, Message::WindowCursor { window: window.0, image });
    }
}

/// Draws a pointer surface into the capture's texture, returning it when it
/// changed since the last time.
fn capture_pointer(
    renderer: &mut GlesRenderer,
    capture: &mut CursorCapture,
    surface: &WlSurface,
    scale: f64,
) -> Result<Option<PointerImage>, String> {
    let hotspot = with_states(surface, |states| {
        states
            .data_map
            .get::<std::sync::Mutex<CursorImageAttributes>>()
            .and_then(|attributes| attributes.lock().ok().map(|attributes| attributes.hotspot))
            .unwrap_or_default()
    });
    let bounds = bbox_from_surface_tree(surface, (0, 0));
    if bounds.size.w <= 0 || bounds.size.h <= 0 {
        return Ok(Some(PointerImage::Hidden));
    }
    let to_pixels = |logical: i32| (f64::from(logical) * scale).round() as i32;
    let size = (to_pixels(bounds.size.w), to_pixels(bounds.size.h));
    if capture.size != size || capture.texture.is_none() || capture.damage.is_none() {
        let buffer_size: Size<i32, Buffer> = size.into();
        capture.texture =
            Some(renderer.create_buffer(Fourcc::Abgr8888, buffer_size).map_err(|error| error.to_string())?);
        capture.damage = Some(OutputDamageTracker::new(size, 1.0, Transform::Normal));
        capture.size = size;
    }
    let (Some(texture), Some(damage)) = (capture.texture.as_mut(), capture.damage.as_mut()) else { return Ok(None) };
    let origin = physical_point((-f64::from(bounds.loc.x), -f64::from(bounds.loc.y)), scale);
    let surfaces: Vec<WaylandSurfaceRenderElement<GlesRenderer>> =
        render_elements_from_surface_tree(renderer, surface, origin, 1.0, 1.0, Kind::Cursor);
    let elements: Vec<OutputElement> = enlarged(surfaces, origin, scale).collect();
    {
        let mut target = renderer.bind(texture).map_err(|error| error.to_string())?;
        let result = damage
            .render_output(renderer, &mut target, 1, &elements, [0.0, 0.0, 0.0, 0.0])
            .map_err(|error| format!("{error:?}"))?;
        if result.damage.is_none_or(|damage| damage.is_empty()) {
            return Ok(None);
        }
        result.sync.wait().map_err(|error| format!("{error:?}"))?;
    }
    let whole = Rectangle::<i32, Buffer>::new((0, 0).into(), size.into());
    let pixels = read_region(renderer, texture, whole)?;
    let hotspot = (
        to_pixels(hotspot.x - bounds.loc.x).clamp(0, size.0) as u32,
        to_pixels(hotspot.y - bounds.loc.y).clamp(0, size.1) as u32,
    );
    Ok(Some(pack_pointer(size.0 as u32, size.1 as u32, hotspot, scale, &pixels)))
}

/// Where a window and its popups go in its picture.
#[derive(Debug, PartialEq)]
struct Placed {
    /// All of them, in logical pixels from the window's top left.
    bounds: Rectangle<i32, Logical>,
    /// The picture's size in pixels.
    size: (i32, i32),
    body: Area,
    popups: Vec<Area>,
}

/// Fits a window (`own`) and its popups, in logical pixels from its top
/// left, into one picture of `scale` pixels per logical pixel.
fn place(own: Rectangle<i32, Logical>, popups: &[Rectangle<i32, Logical>], scale: f64) -> Placed {
    let bounds = popups.iter().fold(own, |bounds, popup| bounds.merge(*popup));
    let to_pixels = |logical: i32| (f64::from(logical) * scale).round() as i32;
    let size = (to_pixels(bounds.size.w).min(LARGEST), to_pixels(bounds.size.h).min(LARGEST));
    // A rectangle from the window's top left, in the picture's pixels.
    let area = |rect: &Rectangle<i32, Logical>| {
        let left = to_pixels(rect.loc.x - bounds.loc.x).clamp(0, size.0);
        let top = to_pixels(rect.loc.y - bounds.loc.y).clamp(0, size.1);
        Area {
            left: left as u32,
            top: top as u32,
            width: to_pixels(rect.size.w).min(size.0 - left).max(0) as u32,
            height: to_pixels(rect.size.h).min(size.1 - top).max(0) as u32,
        }
    };
    Placed { bounds, size, body: area(&own), popups: popups.iter().map(area).collect() }
}

/// Draws a window and its popups (or, for an X11 window, its `overlays`:
/// menus and tooltips) into its stream's texture, returning its pixels and
/// what changed, or nothing when nothing did.
fn capture(
    renderer: &mut GlesRenderer,
    stream: &mut Stream,
    window: &Window,
    overlays: &[(X11Surface, Rectangle<i32, Logical>)],
    scale: f64,
) -> Result<Option<Captured>, String> {
    let geometry: Rectangle<i32, Logical> = window.geometry();
    if geometry.size.w <= 0 || geometry.size.h <= 0 {
        return Ok(None);
    }
    // The window and its popups, from the window's own top left (without
    // shadows): popups may reach past it on any side.
    let own = Rectangle::<i32, Logical>::from_size(geometry.size);
    let mut popups: Vec<Rectangle<i32, Logical>> = window
        .toplevel()
        .map(|toplevel| {
            PopupManager::popups_for_surface(toplevel.wl_surface())
                .map(|(popup, offset)| Rectangle::new(offset, popup.geometry().size))
                .filter(|popup| popup.size.w > 0 && popup.size.h > 0)
                .collect()
        })
        .unwrap_or_default();
    // X11 menus place themselves on the X screen, from the window's corner
    // there.
    let root = window.x11_surface().map_or_else(Default::default, |x11| x11.geometry().loc);
    let overlays: Vec<(WlSurface, Rectangle<i32, Logical>)> = overlays
        .iter()
        .filter_map(|(overlay, rect)| {
            let surface = overlay.wl_surface()?;
            (rect.size.w > 0 && rect.size.h > 0).then(|| (surface, Rectangle::new(rect.loc - root, rect.size)))
        })
        .collect();
    popups.extend(overlays.iter().map(|(_, rect)| *rect));
    let Placed { bounds, size, body, popups } = place(own, &popups, scale);
    if stream.size != size || stream.texture.is_none() || stream.damage.is_none() {
        let buffer_size: Size<i32, Buffer> = size.into();
        stream.texture =
            Some(renderer.create_buffer(Fourcc::Abgr8888, buffer_size).map_err(|error| error.to_string())?);
        stream.damage = Some(OutputDamageTracker::new(size, 1.0, Transform::Normal));
        stream.size = size;
    }
    let (Some(texture), Some(damage)) = (stream.texture.as_mut(), stream.damage.as_mut()) else { return Ok(None) };
    // The window's surface origin, placed so that the bounds start at the
    // texture's top left. Rendering a window includes its popups.
    let origin =
        physical_point((-f64::from(geometry.loc.x + bounds.loc.x), -f64::from(geometry.loc.y + bounds.loc.y)), scale);
    // Topmost first: the last menu opened over the others, over the window.
    let mut elements: Vec<OutputElement> = Vec::new();
    for (surface, rect) in overlays.iter().rev() {
        let corner =
            physical_point((f64::from(rect.loc.x - bounds.loc.x), f64::from(rect.loc.y - bounds.loc.y)), scale);
        let surfaces = render_elements_from_surface_tree(renderer, surface, corner, 1.0, 1.0, Kind::Unspecified);
        elements.extend(enlarged(surfaces, corner, scale));
    }
    let surfaces: Vec<WaylandSurfaceRenderElement<GlesRenderer>> =
        window.render_elements(renderer, origin, Scale::from(1.0), 1.0);
    elements.extend(enlarged(surfaces, origin, scale));
    let changed = {
        let mut target = renderer.bind(texture).map_err(|error| error.to_string())?;
        let result = damage
            .render_output(renderer, &mut target, 1, &elements, [0.0, 0.0, 0.0, 0.0])
            .map_err(|error| format!("{error:?}"))?;
        let Some(rectangles) = result.damage.cloned() else { return Ok(None) };
        result.sync.wait().map_err(|error| format!("{error:?}"))?;
        rectangles
    };
    let changed: Vec<Area> = changed
        .iter()
        .filter(|rectangle| rectangle.size.w > 0 && rectangle.size.h > 0)
        .map(|rectangle| Area {
            left: rectangle.loc.x.max(0) as u32,
            top: rectangle.loc.y.max(0) as u32,
            width: rectangle.size.w as u32,
            height: rectangle.size.h as u32,
        })
        .collect();
    if changed.is_empty() {
        return Ok(None);
    }
    let whole = Rectangle::<i32, Buffer>::new((0, 0).into(), size.into());
    let pixels = read_region(renderer, texture, whole)?;
    Ok(Some(Captured { pixels, changed, body, popups }))
}

/// Draws a whole screen's last frame into a stream's texture at `size`
/// pixels (scaled down when the screen has more), returning its pixels and
/// what changed, or nothing when nothing did.
pub(crate) fn capture_frame(
    renderer: &mut GlesRenderer,
    stream: &mut Stream,
    frame: &crate::zoom::Frame,
    size: (i32, i32),
) -> Result<Option<Captured>, String> {
    let size = (size.0.clamp(1, LARGEST), size.1.clamp(1, LARGEST));
    if stream.size != size || stream.texture.is_none() || stream.damage.is_none() {
        let buffer_size: Size<i32, Buffer> = size.into();
        stream.texture =
            Some(renderer.create_buffer(Fourcc::Abgr8888, buffer_size).map_err(|error| error.to_string())?);
        stream.damage = Some(OutputDamageTracker::new(size, 1.0, Transform::Normal));
        stream.size = size;
    }
    let (Some(texture), Some(damage)) = (stream.texture.as_mut(), stream.damage.as_mut()) else { return Ok(None) };
    let shown = TextureRenderElement::from_texture_render_buffer(
        (0.0, 0.0),
        &frame.buffer,
        None,
        Some(Rectangle::from_size((f64::from(frame.size.w), f64::from(frame.size.h)).into())),
        Some(Size::from(size)),
        Kind::Unspecified,
    );
    let elements = [OutputElement::Texture(shown)];
    let changed = {
        let mut target = renderer.bind(texture).map_err(|error| error.to_string())?;
        let result = damage
            .render_output(renderer, &mut target, 1, &elements, [0.0, 0.0, 0.0, 1.0])
            .map_err(|error| format!("{error:?}"))?;
        let Some(rectangles) = result.damage.cloned() else { return Ok(None) };
        result.sync.wait().map_err(|error| format!("{error:?}"))?;
        rectangles
    };
    let changed: Vec<Area> = changed
        .iter()
        .filter_map(|rectangle| rectangle.intersection(Rectangle::from_size(size.into())))
        .filter(|rectangle| rectangle.size.w > 0 && rectangle.size.h > 0)
        .map(|rectangle| Area {
            left: rectangle.loc.x.max(0) as u32,
            top: rectangle.loc.y.max(0) as u32,
            width: rectangle.size.w as u32,
            height: rectangle.size.h as u32,
        })
        .collect();
    if changed.is_empty() {
        return Ok(None);
    }
    let whole = Rectangle::<i32, Buffer>::new((0, 0).into(), size.into());
    let pixels = read_region(renderer, texture, whole)?;
    let body = Area { left: 0, top: 0, width: size.0 as u32, height: size.1 as u32 };
    Ok(Some(Captured { pixels, changed, body, popups: Vec::new() }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: i32, top: i32, width: i32, height: i32) -> Rectangle<i32, Logical> {
        Rectangle::new((left, top).into(), (width, height).into())
    }

    #[test]
    fn what_was_sent_reads_as_one_line() {
        let sent = Sent::default();
        sent.pictures.store(12, Ordering::Relaxed);
        sent.tile_bytes.store(1_500_000, Ordering::Relaxed);
        assert_eq!(sent.summary(), "12 pictures, 1.50 MB of tiles");
        sent.video_frames.store(7, Ordering::Relaxed);
        sent.video_bytes.store(20_000, Ordering::Relaxed);
        sent.playing(Some(Area { left: 10, top: 20, width: 640, height: 360 }));
        assert_eq!(sent.summary(), "12 pictures, 1.50 MB of tiles, 0.02 MB of video in 7 frames, video now 640x360");
        sent.playing(None);
        assert_eq!(sent.summary(), "12 pictures, 1.50 MB of tiles, 0.02 MB of video in 7 frames");
    }

    #[test]
    fn a_window_alone_is_the_whole_picture() {
        let placed = place(rect(0, 0, 400, 300), &[], 1.5);
        assert_eq!(placed.size, (600, 450));
        assert_eq!(placed.body, Area { left: 0, top: 0, width: 600, height: 450 });
        assert!(placed.popups.is_empty());
    }

    #[test]
    fn popups_past_the_window_widen_the_picture() {
        // A menu hanging below and to the left, and a submenu off the right.
        let menu = rect(-50, 280, 200, 100);
        let submenu = rect(380, 10, 120, 60);
        let placed = place(rect(0, 0, 400, 300), &[menu, submenu], 2.0);
        assert_eq!(placed.bounds, rect(-50, 0, 550, 380));
        assert_eq!(placed.size, (1100, 760));
        assert_eq!(placed.body, Area { left: 100, top: 0, width: 800, height: 600 });
        assert_eq!(
            placed.popups,
            vec![
                Area { left: 0, top: 560, width: 400, height: 200 },
                Area { left: 860, top: 20, width: 240, height: 120 },
            ]
        );
    }

    #[test]
    fn a_huge_picture_is_cut_off() {
        let placed = place(rect(0, 0, 400, 300), &[rect(0, 0, 20000, 10)], 1.0);
        assert_eq!(placed.size, (LARGEST, 300));
        assert_eq!(placed.popups[0].width, LARGEST as u32);
    }

    /// Records what a stream's thread sends, and can pause sharing (as
    /// the compositor does with `Stream::restart`) when a video frame starts
    /// to go out.
    #[derive(Clone, Default)]
    struct Recorder {
        sent: Arc<std::sync::Mutex<Vec<Message>>>,
        /// The round to move on once a video part is sent.
        pause_on_video: Option<Arc<AtomicU64>>,
    }

    impl Recorder {
        fn take(&self) -> Vec<Message> {
            std::mem::take(&mut *self.sent.lock().expect("the lock"))
        }
    }

    impl Outlet for Recorder {
        fn bulk(&self, _peer: PeerId, message: Message) -> bool {
            if matches!(message, Message::WindowVideo(_))
                && let Some(round) = &self.pause_on_video
            {
                round.fetch_add(1, Ordering::AcqRel);
            }
            self.sent.lock().expect("the lock").push(message);
            true
        }
    }

    const WIDTH: u32 = 640;
    const HEIGHT: u32 = 480;
    const VIDEO: Area = Area { left: 64, top: 64, width: 384, height: 288 };
    const FRAME: Duration = Duration::from_millis(33);

    fn whole() -> Area {
        Area { left: 0, top: 0, width: WIDTH, height: HEIGHT }
    }

    /// A grey window with a moving pattern in `VIDEO`.
    fn moving(step: u32) -> Vec<u8> {
        let mut pixels = vec![0u8; (WIDTH * HEIGHT * 4) as usize];
        for (index, pixel) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let (column, line) = (index as u32 % WIDTH, index as u32 / WIDTH);
            let inside = (VIDEO.left..VIDEO.left + VIDEO.width).contains(&column)
                && (VIDEO.top..VIDEO.top + VIDEO.height).contains(&line);
            let colour = if inside {
                let wave = ((column + step * 7) / 4 % 64) as u8 * 3;
                [wave, 255 - wave, (line / 2 % 128) as u8 + (step % 100) as u8, 255]
            } else {
                [200, 200, 200, 255]
            };
            pixel.copy_from_slice(&colour);
        }
        pixels
    }

    fn job(round: u64, step: u32) -> Job {
        let header = Header {
            window: 5,
            serial: u64::from(step) + 1,
            width: WIDTH,
            height: HEIGHT,
            scale: 1.0,
            body: whole(),
            popups: Vec::new(),
            grab: false,
        };
        Job { round, header, pixels: moving(step), changed: vec![if step == 0 { whole() } else { VIDEO }] }
    }

    fn make_worker(outlet: Recorder, round: Arc<AtomicU64>, codec: Option<Codec>) -> Worker<Recorder> {
        Worker {
            peer: 1,
            outlet,
            round,
            busy: Arc::new(AtomicBool::new(false)),
            key: Arc::new(AtomicBool::new(false)),
            totals: Arc::new(Sent::default()),
            video: codec.map(|codec| video::Sender::new(codec, 5)),
            video_round: 0,
            last: None,
            started: Instant::now(),
        }
    }

    /// Makes the worker's clock read `time`.
    fn set_clock(worker: &mut Worker<Recorder>, time: Duration) {
        worker.started = Instant::now().checked_sub(time).expect("a clock that has run this long");
    }

    fn video_parts(messages: &[Message]) -> Vec<VideoPart> {
        messages
            .iter()
            .filter_map(|message| match message {
                Message::WindowVideo(part) => Some(part.clone()),
                _ => None,
            })
            .collect()
    }

    fn part(index: u32, last: bool) -> VideoPart {
        VideoPart { window: 5, width: 8, height: 8, area: VIDEO, start: false, index, last, data: vec![1, 2, 3] }
    }

    #[test]
    fn video_parts_queued_before_a_pause_are_not_sent_after_it() {
        let round = Arc::new(AtomicU64::new(3));
        // Sharing pauses while the first part of a frame goes out.
        let recorder = Recorder { pause_on_video: Some(round.clone()), ..Recorder::default() };
        let worker = make_worker(recorder.clone(), round.clone(), None);
        assert!(worker.send_video(3, vec![part(0, false), part(1, false), part(2, true)]));
        assert_eq!(video_parts(&recorder.take()).len(), 1, "the parts after the pause were sent");
        // A frame of the new round goes out whole, up to its own pause.
        let quiet = Recorder::default();
        let worker = make_worker(quiet.clone(), round, None);
        assert!(worker.send_video(4, vec![part(0, false), part(1, true)]));
        assert_eq!(video_parts(&quiet.take()).len(), 2);
        // Parts of a stale round are not sent at all.
        assert!(worker.send_video(3, vec![part(0, true)]));
        assert!(quiet.take().is_empty());
    }

    #[test]
    fn the_capture_kept_for_video_goes_when_video_ends() {
        let Some(codec) = tileception_handoff::video::codec::test_codec() else { return };
        let recorder = Recorder::default();
        let round = Arc::new(AtomicU64::new(0));
        let mut worker = make_worker(recorder.clone(), round, Some(codec));
        let mut when = Duration::ZERO;
        for step in 0..60 {
            set_clock(&mut worker, when);
            assert!(worker.picture(job(0, step)));
            when += FRAME;
        }
        assert!(worker.last.is_some(), "kept while video plays");
        assert!(!video_parts(&recorder.take()).is_empty());
        // It stands still: its area is sent as tiles, from the capture.
        set_clock(&mut worker, when + video::detect::STILL);
        assert!(worker.still());
        assert!(worker.last.is_some());
        let exact = recorder.take();
        assert!(exact.iter().any(|message| matches!(message, Message::WindowPicture(_))), "{exact:?}");
        // And later video ends: the capture (the whole window) is dropped.
        set_clock(&mut worker, when + video::detect::LEAVE + FRAME);
        assert!(worker.still());
        assert_eq!(worker.video.as_ref().and_then(video::Sender::playing), None);
        assert!(worker.last.is_none(), "a whole window kept for nothing");
    }

    #[test]
    fn a_frame_the_other_machine_lost_is_followed_by_a_key_frame() {
        let Some(codec) = tileception_handoff::video::codec::test_codec() else { return };
        let recorder = Recorder::default();
        let stream = Stream::start_with(1, 5, recorder.clone(), Some(codec.clone())).expect("a stream");
        let mut receiver = video::Receiver::new(codec);
        let mut canvas = tileception_handoff::Canvas::default();
        let started = Instant::now();
        // As `process_streams` hands the thread one picture at a time.
        let send = |step: u32| {
            stream.busy.store(true, Ordering::Release);
            stream.jobs.send(job(stream.round.load(Ordering::Acquire), step)).expect("the thread is there");
            while stream.busy.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(1));
            }
            video_parts(&recorder.take())
        };
        let mut step = 0;
        let mut frames_before = 0;
        while frames_before < 8 {
            // Frames go at the pace of the clock the detector reads.
            std::thread::sleep((FRAME * step).saturating_sub(started.elapsed()));
            for part in send(step) {
                assert_ne!(receiver.part(&part, &mut canvas), video::Received::Lost);
                frames_before += usize::from(part.last);
            }
            step += 1;
            assert!(step < 200, "video never started");
        }
        // A frame goes missing: the receiver sees a part out of order and says
        // so, and the owner's side passes it on as it does for a
        // `WindowVideoLost`.
        std::thread::sleep((FRAME * step).saturating_sub(started.elapsed()));
        let mut parts = send(step);
        step += 1;
        let mut broken = parts.remove(0);
        broken.index = 1;
        assert_eq!(receiver.part(&broken, &mut canvas), video::Received::Lost);
        stream.video_lost();
        // The next frame the thread sends is a key frame that shows.
        std::thread::sleep((FRAME * step).saturating_sub(started.elapsed()));
        let parts = send(step);
        assert!(!parts.is_empty() && parts.iter().all(|part| part.start), "the frame after a loss is a key frame");
        let results: Vec<_> = parts.iter().map(|part| receiver.part(part, &mut canvas)).collect();
        assert_eq!(results.last(), Some(&video::Received::Painted));
        // Then ordinary frames again.
        step += 1;
        std::thread::sleep((FRAME * step).saturating_sub(started.elapsed()));
        let parts = send(step);
        assert!(!parts.is_empty() && parts.iter().all(|part| !part.start));
    }
}
