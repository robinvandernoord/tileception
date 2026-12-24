//! Pictures of this machine's windows shown on another.
//!
//! Once per frame, each such window is drawn into its own texture. Damaged regions since the last picture are read back
//! and passed to a worker thread that updates the full picture, compresses it and queues it behind other traffic. Only
//! a few small pictures may be in flight at once (see `InFlight`); further pictures wait for acknowledgement from the
//! peer, so a slow network lowers the rate instead of building a backlog.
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
    collections::{HashMap, VecDeque},
    sync::{
        Arc, Condvar, Mutex,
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
    Area, Canvas, Header, Message, Messenger, Patch, PeerId, PointerImage, Shown, VideoPart, cut, pack, pack_pointer,
    video::{self, codec::Codec, detect::outside},
};

use crate::{
    Tileception,
    capture::{read_region, read_region_into, regions_to_read},
    render::{OutputElement, enlarged, physical_point},
};

/// How long to wait for pictures to arrive before sending the next anyway. The
/// connection loses nothing, so a late answer means a slow link, and another
/// picture behind it makes that worse. This is for a viewer that never answers.
const ACK_WAIT: Duration = Duration::from_secs(10);
/// The most pictures on their way at once,
const MOST_IN_FLIGHT: usize = 6;
/// and the most bytes of them after which another may still follow: about
/// 50 ms on a link of 10 Mbit/s, so a slow one builds up little delay.
const BYTES_IN_FLIGHT: u64 = 64 * 1024;

/// The pictures sent that the other machine has not answered yet.
///
/// With only one at a time, a lost packet is always the last one sent. Nothing
/// behind it shows the loss, so it is sent again only after a timeout: on
/// Wi-Fi the picture then stands still for a fifth of a second. With more on
/// the way, the next one shows it at once.
/// A change that takes longer than this as tiles goes as video first.
const LONG: Duration = Duration::from_millis(100);
/// Less than this says little about how fast the link is.
const MEASURED: u64 = 64 * 1024;
/// Less than this is sent as tiles on any link.
const SMALL: usize = 128 * 1024;
/// Approximate compressed bytes per piece of a lossless update after video
/// stops moving on a slow link. Newer pictures can go out between pieces.
const PIECE: usize = 32 * 1024;
/// Maximum number of lossless update pieces awaiting acknowledgment before a timeout.
const PIECES: u64 = 3;
/// They start this long after video stands still. On a slow link, its next
/// frame may only be late, and pieces would hold it up further.
const SETTLE: Duration = Duration::from_millis(700);
/// Pieces are numbered from here, apart from the pictures, and small enough for
/// JavaScript to hold exactly.
const FIRST_PIECE: u64 = 1 << 52;

#[derive(Default)]
struct InFlight {
    /// Each one's serial, when it went, and the stream's bytes before it.
    pictures: VecDeque<(u64, Instant, u64)>,
}

impl InFlight {
    fn add(&mut self, serial: u64, bytes_before: u64) {
        if self.pictures.len() >= MOST_IN_FLIGHT {
            self.pictures.pop_front();
        }
        self.pictures.push_back((serial, Instant::now(), bytes_before));
    }

    /// Pictures arrive in order, so the ones before `serial` did too. Returns
    /// how long the last of them took, and how many bytes it was when the
    /// stream has sent `bytes` in all.
    fn answered(&mut self, serial: u64, bytes: u64) -> Option<(Duration, u64)> {
        let mut last = None;
        while let Some((_, when, before)) = self.pictures.pop_front_if(|(waiting, ..)| *waiting <= serial) {
            let until = self.pictures.front().map_or(bytes, |(_, _, before)| *before);
            last = Some((when.elapsed(), until.saturating_sub(before)));
        }
        last
    }

    /// Whether the next picture has to wait; `bytes` is what the stream has
    /// sent in all.
    fn full(&self, bytes: u64) -> bool {
        let (Some((_, _, before)), Some((_, newest, _))) = (self.pictures.front(), self.pictures.back()) else {
            return false;
        };
        let many = self.pictures.len() >= MOST_IN_FLIGHT || bytes.saturating_sub(*before) >= BYTES_IN_FLIGHT;
        many && newest.elapsed() < ACK_WAIT
    }
}

/// Read-back pixels for a picture, its changed areas, and the bounds of the
/// window and its popups.
pub(crate) struct Captured {
    changes: Changes,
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

/// Changes in a picture since the previous one.
struct Changes {
    /// Updated pixel patches; every area in `changed` lies within one of these
    /// patches.
    patches: Vec<Patch>,
    /// True if the first patch covers the whole picture, regardless of previous
    /// state.
    whole: bool,
    changed: Vec<Area>,
}

struct Job {
    /// Dropped, even halfway, once the stream's round moved past this one.
    round: u64,
    header: Header,
    changes: Changes,
}

/// Metadata for the last picture sent; its pixels are stored in the worker's
/// `frame`.
struct Last {
    round: u64,
    header: Header,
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
    /// Bytes a second that larger pictures took to be answered; 0 unknown.
    rate: AtomicU64,
    /// How long the last answer took, in milliseconds.
    answer: AtomicU64,
    /// The last piece answered; see `FIRST_PIECE`.
    piece: AtomicU64,
}

impl Sent {
    fn answered(&self, took: Duration, bytes: u64) {
        self.answer.store(took.as_millis() as u64, Ordering::Relaxed);
        if bytes >= MEASURED {
            // A lost packet makes one picture slow, not the link: only several
            // in a row bring this down.
            let rate = (bytes as f64 / took.as_secs_f64().max(0.001)) as u64;
            let before = self.rate.load(Ordering::Relaxed);
            self.rate.store(rate.max(before / 4 * 3).max(1), Ordering::Relaxed);
        }
    }

    /// Whether `bytes` would hold up the pictures after them.
    fn takes_long(&self, bytes: usize) -> bool {
        let rate = self.rate.load(Ordering::Relaxed);
        rate > 0 && bytes >= SMALL && bytes as f64 / rate as f64 > LONG.as_secs_f64()
    }

    /// How the link does, in words.
    pub(crate) fn link(&self) -> String {
        let rate = match self.rate.load(Ordering::Relaxed) {
            0 => "link speed unknown".to_owned(),
            rate => format!("link about {:.0} Mbit/s", rate as f64 * 8.0 / 1e6),
        };
        format!("last answer took {} ms, {rate}", self.answer.load(Ordering::Relaxed))
    }

    fn bytes(&self) -> u64 {
        self.tile_bytes.load(Ordering::Relaxed) + self.video_bytes.load(Ordering::Relaxed)
    }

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

struct Wake {
    job: Option<Job>,
    piece_acked: bool,
    closed: bool,
}

enum Next {
    Job(Job),
    PieceAcked,
    Timeout,
    Closed,
}

/// Single-slot job mailbox that also wakes the worker on piece acknowledgements
/// without occupying the job slot.
struct Mailbox {
    state: Mutex<Wake>,
    ready: Condvar,
}

impl Mailbox {
    fn new() -> Self {
        Self { state: Mutex::new(Wake { job: None, piece_acked: false, closed: false }), ready: Condvar::new() }
    }

    fn try_send(&self, job: Job) -> bool {
        let mut state = self.state.lock().expect("handoff mailbox mutex");
        if state.job.is_some() || state.closed {
            return false;
        }
        state.job = Some(job);
        self.ready.notify_one();
        true
    }

    #[cfg(test)]
    fn send(&self, job: Job) -> bool {
        let mut state = self.state.lock().expect("handoff mailbox mutex");
        while state.job.is_some() && !state.closed {
            state = self.ready.wait(state).expect("handoff mailbox mutex");
        }
        if state.closed {
            return false;
        }
        state.job = Some(job);
        self.ready.notify_one();
        true
    }

    fn notify_piece(&self) {
        let mut state = self.state.lock().expect("handoff mailbox mutex");
        state.piece_acked = true;
        self.ready.notify_one();
    }

    fn close(&self) {
        let mut state = self.state.lock().expect("handoff mailbox mutex");
        state.closed = true;
        self.ready.notify_one();
    }

    fn recv(&self) -> Next {
        let mut state = self.state.lock().expect("handoff mailbox mutex");
        loop {
            if let Some(job) = state.job.take() {
                self.ready.notify_one();
                return Next::Job(job);
            }
            if std::mem::take(&mut state.piece_acked) {
                return Next::PieceAcked;
            }
            if state.closed {
                return Next::Closed;
            }
            state = self.ready.wait(state).expect("handoff mailbox mutex");
        }
    }

    fn recv_timeout(&self, wait: Duration) -> Next {
        let deadline = Instant::now() + wait;
        let mut state = self.state.lock().expect("handoff mailbox mutex");
        loop {
            if let Some(job) = state.job.take() {
                self.ready.notify_one();
                return Next::Job(job);
            }
            if std::mem::take(&mut state.piece_acked) {
                return Next::PieceAcked;
            }
            if state.closed {
                return Next::Closed;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Next::Timeout;
            }
            let (next_state, _) = self.ready.wait_timeout(state, remaining).expect("handoff mailbox mutex");
            state = next_state;
        }
    }
}

pub(crate) struct Stream {
    texture: Option<GlesTexture>,
    damage: Option<OutputDamageTracker>,
    /// True when the worker has no picture that the next changes apply to, so
    /// it needs a full one.
    whole: bool,
    /// Recycled patch buffers returned by the worker thread for reuse.
    spares: mpsc::Receiver<Vec<u8>>,
    /// The picture's size in pixels.
    size: (i32, i32),
    serial: u64,
    in_flight: InFlight,
    /// Since when pictures wait for an answer.
    unanswered: Option<Instant>,
    mailbox: Arc<Mailbox>,
    busy: Arc<AtomicBool>,
    /// Goes up whenever sharing pauses, so pictures still queued then are
    /// not sent after all.
    round: Arc<AtomicU64>,
    /// The other machine could not show a video frame: the next one has to
    /// be a key frame.
    key: Arc<AtomicBool>,
    pub(crate) totals: Arc<Sent>,
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.mailbox.close();
    }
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

fn pixels(areas: &[Area]) -> usize {
    areas.iter().map(|area| area.width as usize * area.height as usize).sum()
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
    /// What the other machine shows, and the round that belongs to.
    shown: Shown,
    shown_round: u64,
    /// The window as last captured, kept up to date with each job's patches.
    frame: Canvas,
    /// Returns used patch buffers to the capturing side for reuse.
    spares: mpsc::Sender<Vec<u8>>,
    /// The last picture sent, for sending its video area as tiles once the
    /// video stands still.
    last: Option<Last>,
    /// What of the last video still has to be sent exactly, on a slow link.
    pieces: VecDeque<Area>,
    /// When they may go.
    pieces_from: Instant,
    /// The last piece sent, and when.
    piece: u64,
    piece_at: Instant,
    started: Instant,
}

impl<O: Outlet> Worker<O> {
    fn current(&self, round: u64) -> bool {
        self.round.load(Ordering::Acquire) == round
    }

    /// Sends already-packed picture messages until the round changes or the
    /// link closes. False when the connection is gone.
    fn send_packed(&self, round: u64, messages: Vec<tileception_handoff::Picture>) -> bool {
        for message in messages {
            if !self.current(round) {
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

    /// Sends the tiles of `areas` that differ from what the other machine
    /// shows. False when the connection is gone.
    fn send_tiles(&mut self, round: u64, header: &Header, areas: &[Area]) -> bool {
        let areas = self.shown.differences(header.width, header.height, &self.frame.pixels, areas);
        let messages = pack(header, &self.frame.pixels, &areas);
        self.send_packed(round, messages)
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

    /// Updates `frame` with the incoming patches. Returns `false` if the
    /// patches do not match the current frame.
    fn update(&mut self, header: &Header, patches: Vec<Patch>, whole: bool) -> bool {
        let mut patches = patches.into_iter();
        let mut fits = (self.frame.width, self.frame.height) == (header.width, header.height);
        if whole && let Some(patch) = patches.next() {
            // Replaces `frame.pixels` with the full patch without copying.
            fits = patch.pixels.len() == header.width as usize * header.height as usize * 4;
            self.frame.width = header.width;
            self.frame.height = header.height;
            let before = std::mem::replace(&mut self.frame.pixels, patch.pixels);
            if !before.is_empty() {
                let _ = self.spares.send(before);
            }
        }
        for patch in patches {
            fits = fits && self.frame.patch(&patch);
            // The stream and its spares receiver may already be dropped.
            let _ = self.spares.send(patch.pixels);
        }
        fits
    }

    /// Sends one picture. False when the connection is gone.
    fn picture(&mut self, job: Job) -> bool {
        if !self.current(job.round) {
            return true;
        }
        if self.shown_round != job.round {
            self.shown.reset();
            self.shown_round = job.round;
        }
        if self.video_round != job.round
            || self
                .last
                .as_ref()
                .is_some_and(|last| (last.header.width, last.header.height) != (job.header.width, job.header.height))
        {
            self.pieces.clear();
        }
        // Compare against the previous frame before updating `self.frame`.
        let since_last = self.since_last(&job);
        let Job { round, header, changes: Changes { patches, whole, changed: damaged } } = job;
        if !self.update(&header, patches, whole) {
            tracing::warn!("handoff: picture for window {} does not match the previous frame", header.window);
            return true;
        }
        if self.video.is_none() {
            self.totals.pictures.fetch_add(1, Ordering::Relaxed);
            return self.send_tiles(round, &header, &damaged);
        }
        let changed = self.changed(&header, damaged, since_last);
        let Some(sender) = self.video.as_mut() else { return true };
        // Pictures were dropped since the last one: what the other machine
        // shows is unknown, and video starts over.
        if self.video_round != round {
            sender.reset();
            self.video_round = round;
        }
        if self.key.swap(false, Ordering::AcqRel) {
            sender.want_key();
        }
        let now = self.started.elapsed();
        let beside = sender.beside(now, header.width, header.height, &changed);
        let (hurry, packed) = self.takes_long(&header, &beside);
        let Some(sender) = self.video.as_mut() else { return true };
        if hurry {
            sender.begin(now, header.width, header.height, &self.frame.pixels, &changed);
        }
        let outgoing = sender.picture(now, header.width, header.height, &self.frame.pixels, &changed);
        let playing = sender.playing();
        self.totals.playing(playing);
        self.totals.pictures.fetch_add(1, Ordering::Relaxed);
        let mut forgot = false;
        if !outgoing.video.is_empty() {
            self.totals.video_frames.fetch_add(1, Ordering::Relaxed);
            if let Some(area) = playing {
                self.shown.forget(area);
                forgot = true;
                // Drop pending lossless tiles where video resumes. Send that
                // area losslessly once it stops moving again. Keep the tiles
                // outside the video area queued.
                self.pieces = self.pieces.iter().flat_map(|piece| outside(*piece, area)).collect();
            }
        }
        // The frame first: the last message of the tiles shows the picture.
        if !self.send_video(round, outgoing.video) {
            return false;
        }
        let mut tiles = outgoing.tiles;
        if self.totals.takes_long(pixels(&outgoing.exact) * 4) {
            self.later(&outgoing.exact, &header);
        } else {
            tiles.extend(outgoing.exact);
        }
        let sent = if let Some(messages) = packed.filter(|_| !forgot && tiles == beside) {
            let _ = self.shown.differences(header.width, header.height, &self.frame.pixels, &beside);
            self.send_packed(round, messages)
        } else {
            self.send_tiles(round, &header, &tiles)
        };
        // Keep `self.last` only while video plays so its area can be sent once
        // it stands still.
        self.last = (playing.is_some() || !self.pieces.is_empty()).then_some(Last { round, header });
        sent
    }

    /// What to take for changed in a picture, when looking for video. Programs
    /// redraw a whole window for a blinking cursor: that must not pass for a
    /// video that plays on. A real one changes nearly all it redraws, and then
    /// its own rectangles say best where it is.
    fn changed(&self, header: &Header, damaged: Vec<Area>, since_last: Option<Vec<Area>>) -> Vec<Area> {
        let areas =
            since_last.unwrap_or_else(|| self.shown.look(header.width, header.height, &self.frame.pixels, &damaged));
        if pixels(&areas) * 2 >= pixels(&damaged) { damaged } else { areas }
    }

    /// Returns which areas of `job` differ from the previous picture while
    /// video plays, since the exact pixels sent as video are unknown whereas
    /// the captured picture is known.
    fn since_last(&self, job: &Job) -> Option<Vec<Area>> {
        let last = self.last.as_ref()?;
        ((last.header.width, last.header.height) == (job.header.width, job.header.height))
            .then(|| self.frame.changes(&job.changes.patches, &job.changes.changed))
    }

    /// Whether sending `changed` as tiles would hold up the pictures after it,
    /// returning the packed messages when they were compressed so the caller
    /// can reuse them instead of packing a second time.
    fn takes_long(&self, header: &Header, changed: &[Area]) -> (bool, Option<Vec<tileception_handoff::Picture>>) {
        if !self.totals.takes_long(pixels(changed) * 4) {
            return (false, None);
        }
        let differs = self.shown.look(header.width, header.height, &self.frame.pixels, changed);
        let messages = pack(header, &self.frame.pixels, &differs);
        let bytes = messages.iter().flat_map(|message| &message.tiles).map(|tile| tile.pixels.len()).sum();
        (self.totals.takes_long(bytes), Some(messages))
    }

    /// Queues `areas` as lossless tiles to send in pieces between pictures.
    fn later(&mut self, areas: &[Area], header: &Header) {
        if self.pieces.is_empty() {
            self.pieces_from = Instant::now() + SETTLE;
        }
        for area in areas {
            self.pieces = self.pieces.iter().flat_map(|piece| outside(*piece, *area)).collect();
            self.pieces.extend(cut(*area, header.width, header.height));
        }
    }

    /// Sends the next piece of what has to be exact, when few are on their way.
    /// False when the connection is gone.
    fn piece(&mut self) -> bool {
        if self.pieces.is_empty() || Instant::now() < self.pieces_from {
            return true;
        }
        // One that waits for long was dropped, as when the session locked.
        let answered = self.totals.piece.load(Ordering::Acquire);
        if self.piece.saturating_sub(answered) >= PIECES && self.piece_at.elapsed() < ACK_WAIT {
            return true;
        }
        let Some(mut last) = self.last.take() else {
            self.pieces.clear();
            return true;
        };
        if !self.current(last.round) {
            // The next picture will be captured in full.
            self.frame = Canvas::default();
            self.pieces.clear();
            return true;
        }
        let next_piece = self.piece + 1;
        let serial = std::mem::replace(&mut last.header.serial, next_piece);
        let mut packed = Vec::new();
        let mut bytes = 0;
        while bytes < PIECE
            && let Some(tile) = self.pieces.pop_front()
        {
            let Header { width, height, .. } = last.header;
            let differs = self.shown.differences(width, height, &self.frame.pixels, &[tile]);
            for mut message in pack(&last.header, &self.frame.pixels, &differs) {
                bytes += message.tiles.iter().map(|tile| tile.pixels.len()).sum::<usize>();
                if !message.tiles.is_empty() {
                    message.last = false;
                    packed.push(message);
                }
            }
        }
        if let Some(message) = packed.last_mut() {
            message.last = true;
        } else {
            packed = pack(&last.header, &self.frame.pixels, &[]);
        }
        last.header.serial = serial;
        self.piece = next_piece;
        self.piece_at = Instant::now();
        let sent = self.send_packed(last.round, packed);
        let keep = !self.pieces.is_empty() || self.video.as_ref().is_some_and(|sender| sender.playing().is_some());
        self.last = keep.then_some(last);
        sent
    }

    /// No picture came for a while: a video that stands still is sent as
    /// tiles, from the last picture. False when the connection is gone.
    fn still(&mut self) -> bool {
        // A capture from before a pause is neither sent nor kept; the next
        // picture will be captured in full.
        if self.last.as_ref().is_some_and(|last| !self.current(last.round)) {
            self.last = None;
            self.frame = Canvas::default();
            self.pieces.clear();
        }
        let Some(sender) = self.video.as_mut() else { return true };
        let exact = sender.idle(self.started.elapsed());
        let playing = sender.playing();
        self.totals.playing(playing);
        let last = self.last.take();
        let sent = match (exact, &last) {
            (Some(area), Some(last)) => {
                if self.totals.takes_long(pixels(&[area]) * 4) {
                    self.later(&[area], &last.header);
                    true
                } else {
                    self.send_tiles(last.round, &last.header, &[area])
                }
            }
            _ => true,
        };
        self.last = last.filter(|_| playing.is_some() || !self.pieces.is_empty());
        sent && self.piece()
    }

    fn next_piece_check(&self) -> Option<Duration> {
        if self.pieces.is_empty() {
            return None;
        }
        let now = Instant::now();
        if now < self.pieces_from {
            return Some(self.pieces_from.saturating_duration_since(now));
        }
        let answered = self.totals.piece.load(Ordering::Acquire);
        if self.piece.saturating_sub(answered) >= PIECES {
            let elapsed = self.piece_at.elapsed();
            if elapsed < ACK_WAIT {
                return Some(ACK_WAIT.saturating_sub(elapsed));
            }
        }
        Some(Duration::ZERO)
    }

    fn run(mut self, mailbox: Arc<Mailbox>) {
        loop {
            let elapsed = self.started.elapsed();
            let mut wait =
                self.video.as_ref().and_then(video::Sender::next_check).map(|due| due.saturating_sub(elapsed));
            if let Some(piece_wait) = self.next_piece_check() {
                wait = Some(wait.map_or(piece_wait, |due| due.min(piece_wait)));
            }
            let next = match wait {
                Some(duration) => mailbox.recv_timeout(duration),
                None => mailbox.recv(),
            };
            let connected = match next {
                Next::Job(job) => {
                    let connected = self.picture(job);
                    self.busy.store(false, Ordering::Release);
                    connected
                }
                Next::PieceAcked => self.piece(),
                Next::Timeout => self.still(),
                Next::Closed => return,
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
        let mailbox = Arc::new(Mailbox::new());
        let worker_mailbox = mailbox.clone();
        let (used, spares) = mpsc::channel();
        let round = Arc::new(AtomicU64::new(0));
        let busy = Arc::new(AtomicBool::new(false));
        let key = Arc::new(AtomicBool::new(false));
        let totals = Arc::new(Sent { piece: AtomicU64::new(FIRST_PIECE), ..Sent::default() });
        let worker = Worker {
            peer,
            outlet,
            round: round.clone(),
            busy: busy.clone(),
            key: key.clone(),
            totals: totals.clone(),
            video: codec.map(|codec| video::Sender::new(codec, window)),
            video_round: 0,
            shown: Shown::default(),
            shown_round: 0,
            frame: Canvas::default(),
            spares: used,
            last: None,
            pieces: VecDeque::new(),
            pieces_from: Instant::now(),
            piece: FIRST_PIECE,
            piece_at: Instant::now(),
            started: Instant::now(),
        };
        let started = std::thread::Builder::new()
            .name("tileception-handoff-picture".into())
            .spawn(move || worker.run(worker_mailbox));
        if let Err(error) = started {
            tracing::warn!("handoff: cannot send pictures of window {window}: {error}");
            return None;
        }
        Some(Stream {
            texture: None,
            damage: None,
            whole: true,
            spares,
            size: (0, 0),
            serial: 0,
            in_flight: InFlight::default(),
            unanswered: None,
            mailbox,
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
        if serial >= FIRST_PIECE {
            let previous = self.totals.piece.fetch_max(serial, Ordering::Release);
            if serial > previous {
                self.mailbox.notify_piece();
            }
            return;
        }
        // Any answer shows that the other side still draws; a newer picture
        // waits from now on.
        self.unanswered = self.unanswered.filter(|_| serial != self.serial).map(|_| Instant::now());
        if let Some((took, bytes)) = self.in_flight.answered(serial, self.totals.bytes()) {
            self.totals.answered(took, bytes);
        }
    }

    /// How long pictures have gone without an answer, while one waits.
    pub(crate) fn unanswered(&self) -> Option<Duration> {
        self.unanswered.map(|since| since.elapsed())
    }

    /// Pictures not sent yet are dropped, and the next one is a whole one.
    pub(crate) fn restart(&mut self) {
        self.round.fetch_add(1, Ordering::AcqRel);
        self.start_over();
        self.in_flight = InFlight::default();
        self.unanswered = None;
    }

    /// Resets the stream so the next picture is full.
    fn start_over(&mut self) {
        self.texture = None;
        self.damage = None;
        self.size = (0, 0);
        self.whole = true;
    }

    pub(crate) fn waiting(&self) -> bool {
        self.busy.load(Ordering::Acquire) || self.in_flight.full(self.totals.bytes())
    }

    /// The picture's size in pixels, as last captured.
    pub(crate) fn size(&self) -> (i32, i32) {
        self.size
    }

    /// Hands a captured picture of `window` to the thread that sends it.
    pub(crate) fn queue(&mut self, window: u64, scale: f64, grab: bool, captured: Captured) {
        let Captured { changes, body, popups } = captured;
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
        self.in_flight.add(self.serial, self.totals.bytes());
        self.busy.store(true, Ordering::Release);
        if !self.mailbox.try_send(Job { round, header, changes }) {
            // The worker is still sending an older picture. This capture
            // advanced damage tracking, so a dropped job must be followed by
            // a whole picture, never a delta. Keep any picture already in
            // flight intact. Only a pause invalidates its round; congestion
            // must not prevent a slow whole picture from ever finishing.
            self.start_over();
            self.busy.store(false, Ordering::Release);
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
    let changes = draw_changes(renderer, stream, &elements, size, [0.0, 0.0, 0.0, 0.0])?;
    Ok(changes.map(|changes| Captured { changes, body, popups }))
}

/// Draws `elements` into `stream`'s texture at `size` pixels and reads back
/// regions changed since the previous capture, returning `None` if nothing
/// changed.
fn draw_changes(
    renderer: &mut GlesRenderer,
    stream: &mut Stream,
    elements: &[OutputElement],
    size: (i32, i32),
    clear: [f32; 4],
) -> Result<Option<Changes>, String> {
    let changes = try_draw_changes(renderer, stream, elements, size, clear);
    if changes.is_err() {
        // Damage was already recorded as seen, but its pixels were not read
        // back.
        stream.start_over();
    }
    changes
}

fn try_draw_changes(
    renderer: &mut GlesRenderer,
    stream: &mut Stream,
    elements: &[OutputElement],
    size: (i32, i32),
    clear: [f32; 4],
) -> Result<Option<Changes>, String> {
    if stream.size != size || stream.texture.is_none() || stream.damage.is_none() {
        let buffer_size: Size<i32, Buffer> = size.into();
        stream.texture =
            Some(renderer.create_buffer(Fourcc::Abgr8888, buffer_size).map_err(|error| error.to_string())?);
        stream.damage = Some(OutputDamageTracker::new(size, 1.0, Transform::Normal));
        stream.size = size;
        stream.whole = true;
    }
    let (Some(texture), Some(damage)) = (stream.texture.as_mut(), stream.damage.as_mut()) else { return Ok(None) };
    let damaged = {
        let mut target = renderer.bind(texture).map_err(|error| error.to_string())?;
        let result =
            damage.render_output(renderer, &mut target, 1, elements, clear).map_err(|error| format!("{error:?}"))?;
        let Some(rectangles) = result.damage.cloned() else { return Ok(None) };
        result.sync.wait().map_err(|error| format!("{error:?}"))?;
        rectangles
    };
    let full = Rectangle::<i32, Buffer>::from_size(size.into());
    let damaged: Vec<Rectangle<i32, Buffer>> = damaged
        .iter()
        .map(|rect| Rectangle::new((rect.loc.x, rect.loc.y).into(), (rect.size.w, rect.size.h).into()))
        .filter_map(|rect: Rectangle<i32, Buffer>| rect.intersection(full))
        .filter(|rect| !rect.is_empty())
        .collect();
    if damaged.is_empty() {
        return Ok(None);
    }
    let regions = if stream.whole { vec![full] } else { regions_to_read(&damaged) };
    let mut patches = Vec::with_capacity(regions.len());
    for region in regions {
        let mut pixels = stream.spares.try_recv().unwrap_or_default();
        let Some(texture) = stream.texture.as_ref() else { return Ok(None) };
        read_region_into(renderer, texture, region, &mut pixels)?;
        patches.push(Patch { area: area(region), pixels });
    }
    let whole = std::mem::replace(&mut stream.whole, false);
    Ok(Some(Changes { patches, whole, changed: damaged.into_iter().map(area).collect() }))
}

/// Converts a picture rectangle into an `Area`.
fn area(rect: Rectangle<i32, Buffer>) -> Area {
    Area {
        left: rect.loc.x.max(0) as u32,
        top: rect.loc.y.max(0) as u32,
        width: rect.size.w.max(0) as u32,
        height: rect.size.h.max(0) as u32,
    }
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
    let shown = TextureRenderElement::from_texture_render_buffer(
        (0.0, 0.0),
        &frame.buffer,
        None,
        Some(Rectangle::from_size((f64::from(frame.size.w), f64::from(frame.size.h)).into())),
        Some(Size::from(size)),
        Kind::Unspecified,
    );
    let elements = [OutputElement::Texture(shown)];
    let changes = draw_changes(renderer, stream, &elements, size, [0.0, 0.0, 0.0, 1.0])?;
    let body = Area { left: 0, top: 0, width: size.0 as u32, height: size.1 as u32 };
    Ok(changes.map(|changes| Captured { changes, body, popups: Vec::new() }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: i32, top: i32, width: i32, height: i32) -> Rectangle<i32, Logical> {
        Rectangle::new((left, top).into(), (width, height).into())
    }

    #[test]
    fn a_few_small_pictures_may_be_on_their_way() {
        let mut flight = InFlight::default();
        assert!(!flight.full(0));
        for serial in 1..=MOST_IN_FLIGHT as u64 {
            assert!(!flight.full(serial * 100), "picture {serial} may go");
            flight.add(serial, serial * 100);
        }
        assert!(flight.full(1000));
        // An answer stands for the pictures before it as well.
        assert!(flight.answered(4, 1000).is_some_and(|(_, bytes)| bytes == 100));
        assert_eq!(flight.pictures.len(), MOST_IN_FLIGHT - 4);
        assert!(!flight.full(1000));
    }

    #[test]
    fn a_large_picture_is_waited_for() {
        let mut flight = InFlight::default();
        flight.add(1, 500);
        assert!(flight.full(500 + BYTES_IN_FLIGHT));
        assert!(flight.answered(1, 600).is_some_and(|(_, bytes)| bytes == 100));
        assert!(!flight.full(500 + BYTES_IN_FLIGHT));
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
        let changed = if step == 0 { whole() } else { VIDEO };
        Job { round, header, changes: whole_picture(moving(step), vec![changed]) }
    }

    /// Builds a full-picture `Changes` value with `changed` marked as updated.
    fn whole_picture(pixels: Vec<u8>, changed: Vec<Area>) -> Changes {
        Changes { patches: vec![Patch { area: whole(), pixels }], whole: true, changed }
    }

    /// Converts `job` to a partial readback containing only patches around
    /// `changed`.
    fn patched(job: Job) -> Job {
        let Job { round, header, changes } = job;
        let pixels = &changes.patches[0].pixels;
        let rects: Vec<Rectangle<i32, Buffer>> = changes
            .changed
            .iter()
            .map(|area| {
                Rectangle::new(
                    (area.left as i32, area.top as i32).into(),
                    (area.width as i32, area.height as i32).into(),
                )
            })
            .collect();
        let read = |region: Rectangle<i32, Buffer>| {
            let place = area(region);
            let rows = (place.top..place.top + place.height).flat_map(|line| {
                let start = ((line * header.width + place.left) * 4) as usize;
                pixels[start..start + place.width as usize * 4].iter().copied()
            });
            Patch { area: place, pixels: rows.collect() }
        };
        let patches = regions_to_read(&rects).into_iter().map(read).collect();
        Job { round, header, changes: Changes { patches, whole: false, changed: changes.changed } }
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
            shown: Shown::default(),
            shown_round: 0,
            frame: Canvas::default(),
            spares: mpsc::channel().0,
            last: None,
            pieces: VecDeque::new(),
            pieces_from: Instant::now(),
            piece: FIRST_PIECE,
            piece_at: Instant::now(),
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
    fn the_picture_kept_for_video_goes_when_video_ends() {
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
        // Once video ends, nothing remains to send.
        set_clock(&mut worker, when + video::detect::LEAVE + FRAME);
        assert!(worker.still());
        assert_eq!(worker.video.as_ref().and_then(video::Sender::playing), None);
        assert!(worker.last.is_none(), "kept for nothing");
    }

    /// Runs the stream worker through a sequence of pictures (typing in two
    /// places, an unchanged redraw, video starting and stopping, a dropped
    /// picture and a resize). When `delta` is true, only damaged regions are
    /// read back.
    fn sent_for_a_run(codec: Option<Codec>, delta: bool) -> (Vec<Message>, Vec<u8>) {
        let recorder = Recorder::default();
        let mut worker = make_worker(recorder.clone(), Arc::new(AtomicU64::new(0)), codec);
        let mut when = Duration::from_micros(500);
        let mut pixels = moving(0);
        let mut give = |worker: &mut Worker<Recorder>, pixels: &[u8], changed: Vec<Area>, first: bool| {
            set_clock(worker, when);
            when += FRAME;
            let mut next = job(0, 0);
            next.header.serial = when.as_millis() as u64;
            next.changes = whole_picture(pixels.to_vec(), changed);
            let next = if delta && !first { patched(next) } else { next };
            assert!(worker.picture(next));
            assert_eq!(worker.frame.pixels, pixels, "the frame is not what the window shows");
        };
        let paint = |pixels: &mut Vec<u8>, area: Area, value: u8| {
            for line in area.top..area.top + area.height {
                let start = ((line * WIDTH + area.left) * 4) as usize;
                pixels[start..start + area.width as usize * 4].fill(value);
            }
        };
        give(&mut worker, &pixels, vec![whole()], true);
        let (caret, clock) =
            (Area { left: 9, top: 11, width: 3, height: 17 }, Area { left: 590, top: 450, width: 41, height: 13 });
        for value in 0..6 {
            paint(&mut pixels, caret, value * 40);
            paint(&mut pixels, clock, 255 - value);
            // Every other time the program redraws everything.
            let changed = if value % 2 == 0 { vec![caret, clock] } else { vec![whole()] };
            give(&mut worker, &pixels, changed, false);
        }
        give(&mut worker, &pixels, vec![whole()], false);
        for step in 1..50 {
            pixels = moving(step);
            paint(&mut pixels, caret, step as u8);
            let mut changed = vec![VIDEO, caret];
            if step == 1 {
                changed.push(clock);
            }
            // A picture was dropped in transit, so the next is read back in
            // full.
            give(&mut worker, &pixels, changed, step == 30);
        }
        for wait in [video::detect::STILL, video::detect::LEAVE + FRAME] {
            set_clock(&mut worker, FRAME * 58 + wait);
            assert!(worker.still());
        }
        (recorder.take(), worker.frame.pixels)
    }

    #[test]
    fn reading_back_only_damage_sends_the_same() {
        let codec = tileception_handoff::video::codec::test_codec();
        for codec in [None, codec] {
            let video = codec.is_some();
            let (full, shown) = sent_for_a_run(codec.clone(), false);
            let (delta, frame) = sent_for_a_run(codec, true);
            assert_eq!(video_parts(&full).is_empty(), !video);
            assert_eq!(full.len(), delta.len());
            for (index, (one, other)) in full.iter().zip(&delta).enumerate() {
                assert!(one == other, "message {index} differs");
            }
            assert_eq!(shown, frame);
        }
    }

    #[test]
    fn another_size_starts_from_a_whole_picture() {
        let recorder = Recorder::default();
        let mut worker = make_worker(recorder.clone(), Arc::new(AtomicU64::new(0)), None);
        assert!(worker.picture(job(0, 0)));
        recorder.take();
        let resized = |whole: bool, area: Area| {
            let mut job = job(0, 1);
            (job.header.width, job.header.height) = (20, 10);
            let pixels = vec![7; area.width as usize * area.height as usize * 4];
            job.changes = Changes { patches: vec![Patch { area, pixels }], whole, changed: vec![area] };
            job
        };
        // A partial update for a picture the worker does not have is not sent.
        assert!(worker.picture(resized(false, Area { left: 1, top: 1, width: 4, height: 4 })));
        assert!(recorder.take().is_empty());
        assert!(worker.picture(resized(true, Area { left: 0, top: 0, width: 20, height: 10 })));
        assert_eq!((worker.frame.width, worker.frame.height), (20, 10));
        let mut canvas = Canvas::default();
        for message in recorder.take() {
            let Message::WindowPicture(picture) = message else { panic!("{message:?}") };
            assert!(canvas.paint(&picture));
        }
        assert_eq!(canvas.pixels, vec![7; 20 * 10 * 4]);
    }

    #[test]
    fn patches_memory_comes_back() {
        let stream = Stream::start_with(1, 5, Recorder::default(), None).expect("a stream");
        let mut job = job(0, 0);
        let length = pixels(&[VIDEO]) * 4;
        job.changes.patches.push(Patch { area: VIDEO, pixels: vec![0; length] });
        stream.busy.store(true, Ordering::Release);
        assert!(stream.mailbox.send(job), "the thread is there");
        while stream.busy.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(1));
        }
        // The first full picture became the frame; there was no prior frame to
        // return.
        let spares: Vec<usize> = stream.spares.try_iter().map(|spare| spare.capacity()).collect();
        assert_eq!(spares, [length]);
    }

    #[test]
    fn what_lies_beside_new_video_still_becomes_exact() {
        let Some(codec) = tileception_handoff::video::codec::test_codec() else { return };
        let recorder = Recorder::default();
        let mut worker = make_worker(recorder.clone(), Arc::new(AtomicU64::new(0)), Some(codec));
        // Simulate a slow link with a lossless update queued for the whole window.
        worker.totals.rate.store(1000, Ordering::Relaxed);
        worker.later(&[whole()], &job(0, 0).header);
        let mut when = Duration::ZERO;
        for step in 0..40 {
            set_clock(&mut worker, when);
            // Only `VIDEO` changes in each frame.
            let mut job = job(0, step);
            job.changes.changed = vec![VIDEO];
            assert!(worker.picture(job));
            when += FRAME;
        }
        assert!(!video_parts(&recorder.take()).is_empty());
        let waiting = |inside: bool| {
            worker.pieces.iter().filter(move |piece| {
                let column = piece.left >= VIDEO.left && piece.left < VIDEO.left + VIDEO.width;
                let line = piece.top >= VIDEO.top && piece.top < VIDEO.top + VIDEO.height;
                (column && line) == inside
            })
        };
        assert_eq!(waiting(true).count(), 0, "video covers these");
        let beside: usize = waiting(false).map(|piece| pixels(&[*piece])).sum();
        assert_eq!(beside, pixels(&[whole()]) - pixels(&[VIDEO]));
    }

    #[test]
    fn a_frame_the_other_machine_lost_is_followed_by_a_key_frame() {
        let Some(codec) = tileception_handoff::video::codec::test_codec() else { return };
        let recorder = Recorder::default();
        let stream = Stream::start_with(1, 5, recorder.clone(), Some(codec.clone())).expect("a stream");
        let mut receiver = video::Receiver::new(codec);
        let mut canvas = Canvas::default();
        let started = Instant::now();
        // As `process_streams` hands the thread one picture at a time.
        let send = |step: u32| {
            stream.busy.store(true, Ordering::Release);
            assert!(stream.mailbox.send(job(stream.round.load(Ordering::Acquire), step)), "the thread is there");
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
