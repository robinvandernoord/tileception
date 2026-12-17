//! The part of a window that plays video, sent as H.264 instead of tiles.
//!
//! Tiles are exact but a moving picture does not compress as tiles: every
//! frame is sent nearly whole. A video codec sends it for a fraction of
//! that, at the price of small errors that text would show. So a window is
//! sent as tiles, and only an area found to play video (`detect`) goes
//! through the codec (`codec`), and is sent once more as tiles as soon as
//! it stands still. Both machines need the codec's library; `Sender` and
//! `Receiver` exist only where it loaded.
//!
//! H.264 here carries colour and no alpha. A window whose video area is not
//! fully opaque is therefore sent as tiles (`colour::opaque`), however busy.

pub mod codec;
pub mod colour;
pub mod detect;

use std::time::Duration;

use self::{
    codec::{Codec, Decoder, Encoder},
    colour::Planes,
    detect::{Detector, outside},
};
use crate::{
    picture::{Area, Canvas},
    wire::{PICTURE_BUDGET, VideoPart},
};

/// Bits a second for each pixel of an area, within `SLOWEST..=FASTEST`:
/// about 3.7 Mbit/s for 1280x720 and 8.3 Mbit/s for 1920x1080, which
/// measurements found enough for film and moving screen content. It does not
/// follow the network: on a slow link the sender makes fewer pictures, as
/// with tiles.
pub const BITS_PER_PIXEL: u32 = 4;
pub const SLOWEST: u32 = 1_000_000;
pub const FASTEST: u32 = 16_000_000;

/// The most frames a second the encoder plans its bit rate for.
const FRAME_RATE: f32 = 60.0;

/// The most bytes of one frame a receiver collects before giving it up.
const LARGEST_FRAME: usize = 8 * 1024 * 1024;

/// The bit rate for a video area.
pub fn bit_rate(area: Area) -> u32 {
    area.width.saturating_mul(area.height).saturating_mul(BITS_PER_PIXEL).clamp(SLOWEST, FASTEST)
}

/// How one picture goes out.
#[derive(Debug, Default, PartialEq)]
pub struct Outgoing {
    /// A video frame for the area that plays video, to send first.
    pub video: Vec<VideoPart>,
    /// What to send as tiles.
    pub tiles: Vec<Area>,
    /// Areas that need lossless tiles because the video stopped or moved.
    /// The sender can deliver these tiles between newer pictures.
    pub exact: Vec<Area>,
}

/// Decides, picture by picture, what of a window goes as video.
pub struct Sender {
    codec: Codec,
    window: u64,
    detector: Detector,
    encoder: Option<(Area, Encoder)>,
    planes: Planes,
    key_wanted: bool,
    /// Encoders that could not be made or failed: after a few, the window
    /// stays on tiles.
    failures: u32,
    /// Previous video area that needs a lossless update after the caller moves video.
    left: Option<Area>,
}

/// The rectangle around `areas`, with even edges as 4:2:0 needs: a pixel at an
/// odd edge stays with the tiles.
fn around(areas: &[Area]) -> Option<Area> {
    let left = areas.iter().map(|area| area.left).min()?.next_multiple_of(2);
    let top = areas.iter().map(|area| area.top).min()?.next_multiple_of(2);
    let right = areas.iter().map(|area| area.left + area.width).max()? & !1;
    let bottom = areas.iter().map(|area| area.top + area.height).max()? & !1;
    (left < right && top < bottom).then(|| Area { left, top, width: right - left, height: bottom - top })
}

/// After this many failures of the encoder a window is sent as tiles only.
const FAILURES: u32 = 3;

impl Sender {
    pub fn new(codec: Codec, window: u64) -> Sender {
        Sender {
            codec,
            window,
            detector: Detector::new(0, 0),
            encoder: None,
            planes: Planes::default(),
            key_wanted: false,
            failures: 0,
            left: None,
        }
    }

    /// The area sent as video now.
    pub fn playing(&self) -> Option<Area> {
        self.detector.playing()
    }

    /// Starts sending the area around `changed` as video with the next picture,
    /// even without steady motion. On slow links, this shows large changes
    /// sooner. The sender sends lossless tiles once the area stops moving.
    /// Existing video expands to include the new area or moves there if little
    /// else is moving. Returns `false` if no change is needed, the area is too
    /// small or has transparency, or video cannot be sent.
    pub fn begin(&mut self, when: Duration, width: u32, height: u32, pixels: &[u8], changed: &[Area]) -> bool {
        if self.detector.size() != (width, height) {
            self.detector = Detector::new(width, height);
            self.encoder = None;
        }
        let playing = self.detector.carries(when, changed);
        let parts: Vec<Area> = changed.iter().copied().chain(playing).collect();
        let Some(area) = around(&parts) else { return false };
        let fits = area.width >= detect::SMALLEST.0
            && area.height >= detect::SMALLEST.1
            && codec::encodable(area.width, area.height);
        if !fits || playing == Some(area) || self.failures >= FAILURES || !colour::opaque(pixels, width, area) {
            return false;
        }
        // Keep the old video area for a lossless update if video moves.
        self.left = self.detector.inexact();
        self.detector.begin(area, when);
        true
    }

    /// Returns the portions of `changed` outside the area that would remain video.
    pub fn beside(&self, when: Duration, width: u32, height: u32, changed: &[Area]) -> Vec<Area> {
        let carries = self.detector.carries(when, changed).filter(|_| self.detector.size() == (width, height));
        match carries {
            Some(playing) => changed.iter().flat_map(|area| outside(*area, playing)).collect(),
            None => changed.to_vec(),
        }
    }

    /// Forgets everything: the next pictures are tiles until video is found
    /// again. For when pictures were lost or the other machine starts over.
    pub fn reset(&mut self) {
        let (width, height) = self.detector.size();
        self.detector = Detector::new(width, height);
        self.encoder = None;
        self.key_wanted = false;
        self.left = None;
    }

    /// The receiver could not show a frame: the next is a key frame.
    pub fn want_key(&mut self) {
        self.key_wanted = true;
    }

    /// A new picture at `when` (a clock that only goes forward): `pixels` are
    /// its RGBA rows, `changed` what differs from the picture before.
    pub fn picture(&mut self, when: Duration, width: u32, height: u32, pixels: &[u8], changed: &[Area]) -> Outgoing {
        if self.detector.size() != (width, height) {
            self.detector = Detector::new(width, height);
            self.encoder = None;
        }
        if self.failures >= FAILURES {
            return Outgoing { tiles: changed.to_vec(), ..Outgoing::default() };
        }
        let step = self.detector.step(when, changed);
        if step.ended {
            self.encoder = None;
        }
        let mut outgoing = Outgoing::default();
        let hole = match step.video {
            // Video carries colours only: an area with any see-through pixel
            // stays on tiles, which carry alpha. The receiver keeps what it
            // painted, so when an area stops being opaque (an overlay fades
            // over it) the area is sent as tiles once, and the detector
            // watches for it to be opaque again.
            Some((area, _)) if !colour::opaque(pixels, width, area) => {
                self.detector.abandon();
                if self.encoder.take().is_some() {
                    outgoing.tiles.push(area);
                }
                None
            }
            Some((area, start)) => match self.encode(when, width, height, pixels, area, start) {
                Ok(parts) => {
                    outgoing.video = parts;
                    Some(area)
                }
                Err(error) => {
                    tracing::warn!("handoff: video of window {} goes back to tiles: {error}", self.window);
                    self.failures += 1;
                    self.detector.abandon();
                    self.encoder = None;
                    // What the receiver shows there may be a video frame.
                    outgoing.tiles.push(area);
                    None
                }
            },
            None => None,
        };
        let exact: Vec<Area> = step.exact.into_iter().chain(self.left.take()).collect();
        match hole {
            Some(hole) => {
                outgoing.tiles.extend(changed.iter().flat_map(|area| outside(*area, hole)));
                outgoing.exact.extend(exact.into_iter().flat_map(|area| outside(area, hole)));
            }
            None => {
                outgoing.tiles.extend_from_slice(changed);
                outgoing.exact.extend(exact);
            }
        }
        outgoing
    }

    /// No picture came; `when` is now. The area to send as tiles from the
    /// last picture, when video stood still long enough.
    pub fn idle(&mut self, when: Duration) -> Option<Area> {
        let step = self.detector.idle(when);
        if step.ended {
            self.encoder = None;
        }
        step.exact
    }

    /// When `idle` should be asked, if no picture comes first.
    pub fn next_check(&self) -> Option<Duration> {
        self.detector.next_check()
    }

    fn encode(
        &mut self,
        when: Duration,
        width: u32,
        height: u32,
        pixels: &[u8],
        area: Area,
        start: bool,
    ) -> Result<Vec<VideoPart>, String> {
        if start || self.encoder.as_ref().is_none_or(|(encoding, _)| *encoding != area) {
            self.encoder = None;
            let encoder = Encoder::new(&self.codec, area.width, area.height, bit_rate(area), FRAME_RATE)
                .map_err(|error| error.to_string())?;
            self.encoder = Some((area, encoder));
        }
        let Some((_, encoder)) = self.encoder.as_mut() else { return Ok(Vec::new()) };
        if !colour::to_planes(pixels, width, area, &mut self.planes) {
            return Err("the video area does not lie within the picture".into());
        }
        // Asked again with every frame until one comes out as a key frame:
        // the library may refuse, or skip the frame to hold its bit rate.
        if self.key_wanted && !encoder.force_key() {
            tracing::debug!("handoff: OpenH264 would not force a key frame for window {}", self.window);
        }
        let when = u64::try_from(when.as_millis()).unwrap_or(u64::MAX);
        let encoded = encoder
            .encode(&self.planes.luma, &self.planes.blue, &self.planes.red, when)
            .map_err(|error| error.to_string())?;
        // A frame the encoder skipped to hold its bit rate: the area keeps
        // its last frame until the next, or until it is sent as tiles.
        let Some(encoded) = encoded else { return Ok(Vec::new()) };
        if encoded.key {
            self.key_wanted = false;
        }
        let pieces = encoded.bytes.chunks(PICTURE_BUDGET);
        let count = pieces.len();
        Ok(pieces
            .enumerate()
            .map(|(index, data)| VideoPart {
                window: self.window,
                width,
                height,
                area,
                start: encoded.key,
                index: index as u32,
                last: index + 1 == count,
                data: data.to_vec(),
            })
            .collect())
    }
}

/// What became of a received part.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Received {
    /// More parts of the frame are to come.
    Waiting,
    /// The frame is in the picture.
    Painted,
    /// The frame cannot be shown and neither can those after it: ask the
    /// sender for a key frame.
    Lost,
    /// Nothing to do: a frame before the key frame already asked for.
    Ignored,
}

/// Puts received video frames into a window's picture.
pub struct Receiver {
    codec: Codec,
    decoder: Option<Decoder>,
    /// The parts of the frame received so far, and how many.
    pending: Vec<u8>,
    parts: u32,
    /// Frames are of no use until a key frame comes.
    lost: bool,
}

impl Receiver {
    pub fn new(codec: Codec) -> Receiver {
        Receiver { codec, decoder: None, pending: Vec::new(), parts: 0, lost: false }
    }

    fn lose(&mut self) -> Received {
        self.pending.clear();
        self.parts = 0;
        self.decoder = None;
        if std::mem::replace(&mut self.lost, true) { Received::Ignored } else { Received::Lost }
    }

    /// Takes one part; with a frame's last part the frame is painted over
    /// its area of `canvas`, which keeps its alpha.
    pub fn part(&mut self, part: &VideoPart, canvas: &mut Canvas) -> Received {
        if part.index == 0 {
            self.pending.clear();
            self.parts = 0;
        }
        if part.index != self.parts || self.pending.len() + part.data.len() > LARGEST_FRAME {
            return self.lose();
        }
        self.pending.extend_from_slice(&part.data);
        self.parts += 1;
        if !part.last {
            return Received::Waiting;
        }
        self.parts = 0;
        if part.start {
            // A key frame starts afresh, whatever the size before it was.
            self.decoder = Decoder::new(&self.codec).ok();
            self.lost = self.decoder.is_none();
        }
        if self.lost {
            self.pending.clear();
            return Received::Ignored;
        }
        let Some(decoder) = self.decoder.as_mut() else { return self.lose() };
        let painted = match decoder.decode(&self.pending) {
            Ok(Some(decoded)) => {
                canvas.fit(part.width, part.height)
                    && colour::paint(&decoded, &mut canvas.pixels, canvas.width, part.area)
            }
            // The decoder took the bytes and has no picture yet.
            Ok(None) => {
                self.pending.clear();
                return Received::Waiting;
            }
            Err(_) => false,
        };
        self.pending.clear();
        if painted { Received::Painted } else { self.lose() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIDTH: u32 = 640;
    const HEIGHT: u32 = 480;
    const VIDEO: Area = Area { left: 64, top: 64, width: 384, height: 288 };
    const FRAME: Duration = Duration::from_millis(33);

    /// The system's OpenH264. None, and the test passes without testing
    /// anything, only where it cannot be loaded and is not required (see
    /// `codec::test_codec`).
    fn codec() -> Option<Codec> {
        codec::test_codec()
    }

    /// A grey window with a moving pattern in `VIDEO` at step `step`.
    fn picture(step: u32) -> Vec<u8> {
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

    fn whole() -> Area {
        Area { left: 0, top: 0, width: WIDTH, height: HEIGHT }
    }

    /// Paints the areas of `pixels` that tiles would carry.
    fn paint_tiles(canvas: &mut Canvas, pixels: &[u8], tiles: &[Area]) {
        assert!(canvas.fit(WIDTH, HEIGHT));
        for area in tiles {
            for line in area.top..area.top + area.height {
                let start = ((line * WIDTH + area.left) * 4) as usize;
                let end = start + area.width as usize * 4;
                canvas.pixels[start..end].copy_from_slice(&pixels[start..end]);
            }
        }
    }

    /// The largest difference of any colour between two pictures in `area`.
    fn difference(one: &[u8], other: &[u8], area: Area) -> u8 {
        let mut most = 0;
        for line in area.top..area.top + area.height {
            let start = ((line * WIDTH + area.left) * 4) as usize;
            let end = start + area.width as usize * 4;
            for (ours, theirs) in one[start..end].iter().zip(&other[start..end]) {
                most = most.max(ours.abs_diff(*theirs));
            }
        }
        most
    }

    /// Mean difference of the colours between two pictures in `area`.
    fn mean_difference(one: &[u8], other: &[u8], area: Area) -> f64 {
        let mut sum = 0u64;
        for line in area.top..area.top + area.height {
            let start = ((line * WIDTH + area.left) * 4) as usize;
            let end = start + area.width as usize * 4;
            sum += one[start..end]
                .iter()
                .zip(&other[start..end])
                .map(|(ours, theirs)| u64::from(ours.abs_diff(*theirs)))
                .sum::<u64>();
        }
        sum as f64 / f64::from(area.width * area.height * 4)
    }

    #[test]
    fn the_bit_rate_follows_the_area_within_limits() {
        assert_eq!(bit_rate(Area { left: 0, top: 0, width: 1920, height: 1080 }), 8_294_400);
        assert_eq!(bit_rate(Area { left: 0, top: 0, width: 256, height: 144 }), SLOWEST);
        assert_eq!(bit_rate(Area { left: 0, top: 0, width: 4096, height: 2304 }), FASTEST);
    }

    #[test]
    fn video_goes_through_the_codec_and_ends_as_exact_tiles() {
        let Some(codec) = codec() else { return };
        let mut sender = Sender::new(codec.clone(), 5);
        let mut receiver = Receiver::new(codec);
        let mut canvas = Canvas::default();
        let mut when = Duration::ZERO;
        let mut video_bytes = 0usize;
        let mut video_frames = 0usize;
        let mut last = Vec::new();
        for step in 0..90 {
            let pixels = picture(step);
            let changed = if step == 0 { vec![whole()] } else { vec![VIDEO] };
            let outgoing = sender.picture(when, WIDTH, HEIGHT, &pixels, &changed);
            if step == 0 {
                assert!(outgoing.video.is_empty());
                assert_eq!(outgoing.tiles, vec![whole()]);
            }
            if let Some(first) = outgoing.video.first() {
                assert_eq!(first.area, VIDEO);
                assert_eq!((first.width, first.height, first.window), (WIDTH, HEIGHT, 5));
                // Video replaces the tiles of its area.
                assert!(outgoing.tiles.is_empty(), "{:?}", outgoing.tiles);
                video_frames += 1;
            }
            for part in &outgoing.video {
                video_bytes += part.data.len();
                let received = receiver.part(part, &mut canvas);
                assert_eq!(received, if part.last { Received::Painted } else { Received::Waiting });
            }
            paint_tiles(&mut canvas, &pixels, &outgoing.tiles);
            if !outgoing.video.is_empty() {
                // Close to the picture, and nothing outside the area touched.
                assert!(mean_difference(&canvas.pixels, &pixels, VIDEO) < 12.0);
                let beside = Area { left: 0, top: 0, width: WIDTH, height: VIDEO.top };
                assert_eq!(difference(&canvas.pixels, &pixels, beside), 0);
            }
            last = pixels;
            when += FRAME;
        }
        assert_eq!(sender.playing(), Some(VIDEO));
        assert!(video_frames > 50, "{video_frames} video frames");
        // Far less than the same frames as raw pixels.
        let raw = video_frames * (VIDEO.width * VIDEO.height * 4) as usize;
        assert!(video_bytes * 20 < raw, "{video_bytes} bytes of video for {raw} of pixels");
        assert!(canvas.pixels.as_chunks::<4>().0.iter().all(|pixel| pixel[3] == 255), "alpha is kept");

        // The video stops: nothing is due at once, then its area as tiles.
        assert_eq!(sender.idle(when), None);
        let due = sender.next_check().expect("a check is due while video plays");
        assert_eq!(sender.idle(due), Some(VIDEO));
        paint_tiles(&mut canvas, &last, &[VIDEO]);
        assert_eq!(difference(&canvas.pixels, &last, whole()), 0);
        assert_eq!(sender.idle(due), None);
    }

    #[test]
    fn video_begins_at_once_and_grows_when_asked() {
        let Some(codec) = codec() else { return };
        let mut sender = Sender::new(codec, 5);
        let pixels = picture(1);
        assert_eq!(sender.beside(Duration::ZERO, WIDTH, HEIGHT, &[whole()]), vec![whole()]);
        assert!(sender.begin(Duration::ZERO, WIDTH, HEIGHT, &pixels, &[VIDEO]));
        assert!(!sender.picture(Duration::ZERO, WIDTH, HEIGHT, &pixels, &[VIDEO]).video.is_empty());
        assert!(sender.beside(FRAME, WIDTH, HEIGHT, &[VIDEO]).is_empty());
        // All of it plays already.
        assert!(!sender.begin(FRAME, WIDTH, HEIGHT, &pixels, &[VIDEO]));

        assert!(!sender.beside(FRAME, WIDTH, HEIGHT, &[whole()]).is_empty());
        assert!(sender.begin(FRAME, WIDTH, HEIGHT, &pixels, &[whole()]));
        let grown = sender.picture(FRAME, WIDTH, HEIGHT, &pixels, &[whole()]);
        assert_eq!(grown.video.first().map(|part| (part.area, part.start)), Some((whole(), true)));
        assert!(grown.tiles.is_empty());

        // Only the smaller area keeps moving. It gets video, and the rest of
        // the original area gets lossless tiles.
        let small = Area { left: 64, top: 64, width: 320, height: 160 };
        let later = FRAME + detect::STILL;
        assert_eq!(sender.beside(later, WIDTH, HEIGHT, &[small]), vec![small]);
        assert!(sender.begin(later, WIDTH, HEIGHT, &pixels, &[small]));
        let moved = sender.picture(later, WIDTH, HEIGHT, &pixels, &[small]);
        assert_eq!(moved.video.first().map(|part| (part.area, part.start)), Some((small, true)));
        assert!(moved.tiles.is_empty());
        assert_eq!(moved.exact, outside(whole(), small));

        // Never over something see-through: video has no alpha.
        sender.reset();
        let clear = vec![0; pixels.len()];
        assert!(!sender.begin(FRAME * 2, WIDTH, HEIGHT, &clear, &[whole()]));
    }

    #[test]
    fn a_lost_frame_asks_for_a_key_frame_once_and_recovers_with_it() {
        let Some(codec) = codec() else { return };
        let mut sender = Sender::new(codec.clone(), 5);
        let mut receiver = Receiver::new(codec);
        let mut canvas = Canvas::default();
        let mut when = Duration::ZERO;
        let mut step = 0;
        let mut next = |sender: &mut Sender| {
            let changed = if step == 0 { vec![whole()] } else { vec![VIDEO] };
            let outgoing = sender.picture(when, WIDTH, HEIGHT, &picture(step), &changed);
            step += 1;
            when += FRAME;
            outgoing
        };
        // Until video plays and a few frames arrived.
        let mut started = false;
        for _ in 0..60 {
            let outgoing = next(&mut sender);
            started |= outgoing.video.first().is_some_and(|part| part.start);
            for part in &outgoing.video {
                receiver.part(part, &mut canvas);
            }
        }
        assert!(started);
        // A frame goes missing: its parts never arrive. The next one's
        // first part arrives as if it were a later part.
        let outgoing = next(&mut sender);
        let mut broken = outgoing.video.first().expect("a frame").clone();
        broken.index = 1;
        assert_eq!(receiver.part(&broken, &mut canvas), Received::Lost);
        // Frames that depend on it are no use, and are not asked about again.
        let outgoing = next(&mut sender);
        assert!(!outgoing.video.is_empty());
        for part in &outgoing.video {
            assert!(!part.start);
            assert_eq!(receiver.part(part, &mut canvas), if part.last { Received::Ignored } else { Received::Waiting });
        }
        // The sender is told, and its next frame is a key frame that shows.
        sender.want_key();
        let outgoing = next(&mut sender);
        assert!(outgoing.video.iter().all(|part| part.start));
        let last = outgoing.video.iter().map(|part| receiver.part(part, &mut canvas)).last();
        assert_eq!(last, Some(Received::Painted));
        // And the frames after it again.
        let outgoing = next(&mut sender);
        assert!(outgoing.video.iter().all(|part| !part.start));
        let last = outgoing.video.iter().map(|part| receiver.part(part, &mut canvas)).last();
        assert_eq!(last, Some(Received::Painted));
    }

    #[test]
    fn a_frame_that_makes_no_sense_is_lost_not_painted() {
        let Some(codec) = codec() else { return };
        let mut receiver = Receiver::new(codec);
        let mut canvas = Canvas::default();
        let part = VideoPart {
            window: 1,
            width: WIDTH,
            height: HEIGHT,
            area: VIDEO,
            start: true,
            index: 0,
            last: true,
            data: vec![0x5a; 4000],
        };
        assert_eq!(receiver.part(&part, &mut canvas), Received::Lost);
        assert_eq!(receiver.part(&part, &mut canvas), Received::Lost, "a key frame is always tried");
        let later = VideoPart { start: false, ..part };
        assert_eq!(receiver.part(&later, &mut canvas), Received::Ignored);
    }

    #[test]
    fn a_window_that_only_changes_here_and_there_stays_on_tiles() {
        let Some(codec) = codec() else { return };
        let mut sender = Sender::new(codec, 5);
        let mut when = Duration::ZERO;
        for step in 0..200u32 {
            let pixels = picture(0);
            // A caret blinking and a line of text now and then.
            let changed = vec![Area { left: 100 + step % 7 * 8, top: 300, width: 2, height: 16 }];
            let outgoing = sender.picture(when, WIDTH, HEIGHT, &pixels, &changed);
            assert!(outgoing.video.is_empty());
            assert_eq!(outgoing.tiles, changed);
            when += FRAME;
        }
        assert_eq!(sender.playing(), None);
        assert_eq!(sender.next_check(), None);
    }

    /// Plays video for a while through `sender` into `receiver`; returns the
    /// next step and time.
    fn play_video(sender: &mut Sender, receiver: &mut Receiver, canvas: &mut Canvas, steps: u32) -> (u32, Duration) {
        let mut when = Duration::ZERO;
        for step in 0..steps {
            let changed = if step == 0 { vec![whole()] } else { vec![VIDEO] };
            let outgoing = sender.picture(when, WIDTH, HEIGHT, &picture(step), &changed);
            for part in &outgoing.video {
                receiver.part(part, canvas);
            }
            when += FRAME;
        }
        (steps, when)
    }

    #[test]
    fn a_video_area_that_is_not_opaque_stays_on_tiles() {
        let Some(codec) = codec() else { return };
        let mut sender = Sender::new(codec.clone(), 5);
        let receiver = Receiver::new(codec);
        let canvas = Canvas::default();
        // A window that is see-through at one pixel inside what moves: video
        // would leave the receiver with the alpha it had.
        let mut when = Duration::ZERO;
        for step in 0..90 {
            let mut pixels = picture(step);
            let index = ((VIDEO.top + 10) * WIDTH + VIDEO.left + 10) as usize * 4;
            pixels[index + 3] = 128;
            let changed = if step == 0 { vec![whole()] } else { vec![VIDEO] };
            let outgoing = sender.picture(when, WIDTH, HEIGHT, &pixels, &changed);
            assert!(outgoing.video.is_empty(), "step {step}: video of a see-through area");
            assert_eq!(outgoing.tiles, changed, "step {step}");
            assert_eq!(sender.playing(), None);
            when += FRAME;
        }
        assert!(receiver.decoder.is_none());
        assert!(canvas.pixels.is_empty());
    }

    #[test]
    fn an_overlay_that_fades_in_over_video_ends_it_as_tiles_and_alpha_follows() {
        let Some(codec) = codec() else { return };
        let mut sender = Sender::new(codec.clone(), 5);
        let mut receiver = Receiver::new(codec);
        let mut canvas = Canvas::default();
        let (mut step, mut when) = play_video(&mut sender, &mut receiver, &mut canvas, 60);
        assert_eq!(sender.playing(), Some(VIDEO));
        // An overlay lowers the alpha of a patch of the video: the video
        // area goes out as tiles in this very picture.
        let mut pixels = picture(step);
        let patch = Area { left: VIDEO.left + 40, top: VIDEO.top + 40, width: 20, height: 20 };
        for line in patch.top..patch.top + patch.height {
            for column in patch.left..patch.left + patch.width {
                pixels[((line * WIDTH + column) * 4 + 3) as usize] = 90;
            }
        }
        let outgoing = sender.picture(when, WIDTH, HEIGHT, &pixels, &[VIDEO]);
        assert!(outgoing.video.is_empty());
        assert_eq!(sender.playing(), None);
        assert!(outgoing.tiles.contains(&VIDEO), "the whole area goes as tiles: {:?}", outgoing.tiles);
        paint_tiles(&mut canvas, &pixels, &outgoing.tiles);
        assert_eq!(difference(&canvas.pixels, &pixels, VIDEO), 0, "colours and alpha both arrived");
        // It fades out again: the area is opaque, and video may start again
        // after it has been steady, with a key frame.
        step += 1;
        when += FRAME;
        let mut restarted = None;
        for _ in 0..60 {
            let outgoing = sender.picture(when, WIDTH, HEIGHT, &picture(step), &[VIDEO]);
            if let Some(first) = outgoing.video.first() {
                restarted = Some(first.start);
                break;
            }
            paint_tiles(&mut canvas, &picture(step), &outgoing.tiles);
            step += 1;
            when += FRAME;
        }
        assert_eq!(restarted, Some(true));
    }

    #[test]
    fn a_reconnected_receiver_gets_video_again_from_a_key_frame() {
        let Some(codec) = codec() else { return };
        let mut sender = Sender::new(codec.clone(), 5);
        let mut receiver = Receiver::new(codec.clone());
        let mut canvas = Canvas::default();
        let (mut step, mut when) = play_video(&mut sender, &mut receiver, &mut canvas, 60);
        assert_eq!(sender.playing(), Some(VIDEO));

        // The link drops and the other machine's window starts over with a
        // receiver and a picture of its own, while this sender, not yet told
        // (or the window kept on a link that came back), sends on with frames
        // that depend on ones the new receiver never got.
        let mut receiver = Receiver::new(codec.clone());
        let mut canvas = Canvas::default();
        let mut next = |sender: &mut Sender| {
            let outgoing = sender.picture(when, WIDTH, HEIGHT, &picture(step), &[VIDEO]);
            step += 1;
            when += FRAME;
            outgoing
        };
        let outgoing = next(&mut sender);
        let results: Vec<Received> = outgoing.video.iter().map(|part| receiver.part(part, &mut canvas)).collect();
        assert!(outgoing.video.iter().all(|part| !part.start));
        assert_eq!(results.last(), Some(&Received::Lost), "no decoder to take it: a key frame is asked for");
        // The request travels back, and the next frame is the key frame.
        sender.want_key();
        let outgoing = next(&mut sender);
        assert!(outgoing.video.iter().all(|part| part.start));
        let last = outgoing.video.iter().map(|part| receiver.part(part, &mut canvas)).last();
        assert_eq!(last, Some(Received::Painted));

        // A sender that starts over (a new stream after the link came back)
        // starts with a key frame the receiver takes at once, whatever it
        // held before, the size included.
        let mut sender = Sender::new(codec, 5);
        let mut when = Duration::ZERO;
        let mut first = None;
        for step in 0..60 {
            let changed = if step == 0 { vec![whole()] } else { vec![VIDEO] };
            let outgoing = sender.picture(when, WIDTH, HEIGHT, &picture(step), &changed);
            if first.is_none() && !outgoing.video.is_empty() {
                first = Some(outgoing.video[0].start);
            }
            for part in &outgoing.video {
                assert_ne!(receiver.part(part, &mut canvas), Received::Lost);
            }
            when += FRAME;
        }
        assert_eq!(first, Some(true));
    }

    #[test]
    fn a_key_frame_is_asked_for_until_one_comes() {
        let Some(codec) = codec() else { return };
        let mut sender = Sender::new(codec.clone(), 5);
        let mut receiver = Receiver::new(codec);
        let mut canvas = Canvas::default();
        let (step, when) = play_video(&mut sender, &mut receiver, &mut canvas, 60);
        sender.want_key();
        let outgoing = sender.picture(when, WIDTH, HEIGHT, &picture(step), &[VIDEO]);
        assert!(!outgoing.video.is_empty());
        assert!(outgoing.video.iter().all(|part| part.start));
        // Once, not for ever.
        let outgoing = sender.picture(when + FRAME, WIDTH, HEIGHT, &picture(step + 1), &[VIDEO]);
        assert!(outgoing.video.iter().all(|part| !part.start));
    }
}
