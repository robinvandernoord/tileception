//! Finding the part of a window that plays video, from what changed in
//! each of its pictures.
//!
//! The picture is divided into cells. A cell that changed in most of the
//! pictures of the last second is busy; the largest patch of busy cells,
//! when it is big enough and nearly a full rectangle, is the video area.
//! Its exact edges are the ones the changes had most often, as a program
//! playing video damages the same rectangle every frame.
//!
//! Entering and leaving are deliberately uneven. Video starts only after
//! most of a second of steady change, so typing, scrolling a little or a
//! spinner never start it. Once it runs, a pause is answered quickly: after
//! `STILL` the area is sent once more as exact tiles, and after `LEAVE`
//! without video the encoder is given up.

use std::{collections::VecDeque, time::Duration};

use super::codec::encodable;
use crate::picture::Area;

/// The side of a cell, in pixels.
pub const CELL: u32 = 32;
/// How far back pictures count.
pub const WINDOW: Duration = Duration::from_millis(1000);
/// The pictures in the window must span at least this long,
pub const SPAN: Duration = Duration::from_millis(800);
/// and be at least this many: slower change than this is not video.
pub const PICTURES: usize = 12;
/// A cell is busy when it changed in this share of the window's pictures.
pub const BUSY: f64 = 0.75;
/// The busy patch must fill this share of the rectangle around it.
pub const FILL: f64 = 0.8;
/// The smallest video area, in pixels: below it tiles are cheap enough.
pub const SMALLEST: (u32, u32) = (256, 144);
/// The same area must come out this many pictures in a row before video
/// starts or moves there.
pub const SETTLED: usize = 3;
/// A picture carries on the video when it changed this share of the area.
pub const COVER: f64 = 0.5;
/// Without such a picture for this long, the area is sent as exact tiles.
pub const STILL: Duration = Duration::from_millis(300);
/// Without one for this long, video ends.
pub const LEAVE: Duration = Duration::from_millis(2000);

/// What to do with one picture, besides sending what changed outside the
/// video area as tiles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Step {
    /// Encode this area as a video frame; true when a stream starts with it
    /// (video began, or moved to another area).
    pub video: Option<(Area, bool)>,
    /// Send all of this area as tiles too: it was video and must end exact.
    pub exact: Option<Area>,
    /// Video ended: the encoder can go.
    pub ended: bool,
}

#[derive(Default)]
struct Seen {
    when: Duration,
    /// One bit per cell that changed.
    cells: Vec<u64>,
    changed: Vec<Area>,
}

#[derive(Clone, Copy)]
struct Playing {
    area: Area,
    /// When a picture last changed most of the area.
    covered: Duration,
    /// The area was sent as exact tiles since.
    exact: bool,
}

pub struct Detector {
    width: u32,
    height: u32,
    columns: usize,
    rows: usize,
    history: VecDeque<Seen>,
    /// In how many of the history's pictures each cell changed.
    hits: Vec<u32>,
    /// The area the last pictures agreed on, and for how many in a row.
    proposed: Option<(Area, usize)>,
    playing: Option<Playing>,
    /// The last picture evicted from `history`, kept to reuse its buffers.
    spare: Option<Seen>,
    patches: Patches,
}

/// Scratch buffers for `busiest_patch`, reused across pictures.
#[derive(Default)]
struct Patches {
    busy: Vec<bool>,
    visited: Vec<bool>,
    pending: Vec<usize>,
}

/// Returns the indices of all set bits in `cells`.
fn set_bits(cells: &[u64]) -> impl Iterator<Item = usize> {
    cells.iter().enumerate().flat_map(|(index, word)| {
        let mut rest = *word;
        std::iter::from_fn(move || {
            let bit = (rest != 0).then(|| rest.trailing_zeros() as usize)?;
            rest &= rest - 1;
            Some(index * 64 + bit)
        })
    })
}

fn overlap(one: Area, other: Area) -> Option<Area> {
    let left = one.left.max(other.left);
    let top = one.top.max(other.top);
    let right = one.left.saturating_add(one.width).min(other.left.saturating_add(other.width));
    let bottom = one.top.saturating_add(one.height).min(other.top.saturating_add(other.height));
    (left < right && top < bottom).then(|| Area { left, top, width: right - left, height: bottom - top })
}

/// What is left of `area` outside `hole`, as up to four rectangles.
pub fn outside(area: Area, hole: Area) -> Vec<Area> {
    let Some(cut) = overlap(area, hole) else { return vec![area] };
    let (right, bottom) = (area.left + area.width, area.top + area.height);
    let (cut_right, cut_bottom) = (cut.left + cut.width, cut.top + cut.height);
    let mut rest = Vec::new();
    if cut.top > area.top {
        rest.push(Area { left: area.left, top: area.top, width: area.width, height: cut.top - area.top });
    }
    if cut_bottom < bottom {
        rest.push(Area { left: area.left, top: cut_bottom, width: area.width, height: bottom - cut_bottom });
    }
    if cut.left > area.left {
        rest.push(Area { left: area.left, top: cut.top, width: cut.left - area.left, height: cut.height });
    }
    if cut_right < right {
        rest.push(Area { left: cut_right, top: cut.top, width: right - cut_right, height: cut.height });
    }
    rest
}

/// The value most of `values` have; the first of them when several tie.
fn most_common(values: &[u32]) -> Option<u32> {
    let mut best: Option<(u32, usize)> = None;
    for value in values {
        let count = values.iter().filter(|other| *other == value).count();
        if best.is_none_or(|(_, most)| count > most) {
            best = Some((*value, count));
        }
    }
    best.map(|(value, _)| value)
}

impl Detector {
    pub fn new(width: u32, height: u32) -> Detector {
        let columns = width.div_ceil(CELL) as usize;
        let rows = height.div_ceil(CELL) as usize;
        Detector {
            width,
            height,
            columns,
            rows,
            history: VecDeque::new(),
            hits: vec![0; columns * rows],
            proposed: None,
            playing: None,
            spare: None,
            patches: Patches::default(),
        }
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// The area video is playing in.
    pub fn playing(&self) -> Option<Area> {
        self.playing.map(|playing| playing.area)
    }

    /// Returns the current video area if it still counts as moving at `when`,
    /// taking `changed` into account. Returns `None` otherwise.
    pub fn carries(&self, when: Duration, changed: &[Area]) -> Option<Area> {
        let playing = self.playing?;
        let moves = when.saturating_sub(playing.covered) < STILL || Self::covered(playing.area, changed) >= COVER;
        moves.then_some(playing.area)
    }

    /// Returns the video area if it still needs a lossless update.
    pub fn inexact(&self) -> Option<Area> {
        self.playing.filter(|playing| !playing.exact).map(|playing| playing.area)
    }

    /// Starts video in `area` without waiting for it to look like video. What
    /// changed before is forgotten, or it would move video back to where it was.
    pub fn begin(&mut self, area: Area, when: Duration) {
        self.history.clear();
        self.hits.fill(0);
        self.playing = Some(Playing { area, covered: when, exact: false });
        self.proposed = None;
    }

    /// Video cannot be sent after all: back to watching, as if it never
    /// started. The caller sends the area as tiles.
    pub fn abandon(&mut self) {
        self.playing = None;
        self.proposed = None;
    }

    /// The cells an area touches: columns and rows, the ends not included.
    fn cells_of(&self, area: Area) -> (std::ops::Range<usize>, std::ops::Range<usize>) {
        let right = area.left.saturating_add(area.width).min(self.width);
        let bottom = area.top.saturating_add(area.height).min(self.height);
        if area.left >= right || area.top >= bottom {
            return (0..0, 0..0);
        }
        (
            (area.left / CELL) as usize..right.div_ceil(CELL) as usize,
            (area.top / CELL) as usize..bottom.div_ceil(CELL) as usize,
        )
    }

    fn record(&mut self, when: Duration, changed: &[Area]) {
        while self.history.front().is_some_and(|seen| seen.when + WINDOW <= when) {
            if let Some(old) = self.history.pop_front() {
                for index in set_bits(&old.cells) {
                    self.hits[index] -= 1;
                }
                self.spare = Some(old);
            }
        }
        let mut seen = self.spare.take().unwrap_or_default();
        seen.when = when;
        seen.cells.clear();
        seen.cells.resize((self.columns * self.rows).div_ceil(64), 0);
        seen.changed.clear();
        seen.changed.extend_from_slice(changed);
        for area in changed {
            let (columns, rows) = self.cells_of(*area);
            for row in rows {
                for column in columns.clone() {
                    let index = row * self.columns + column;
                    seen.cells[index / 64] |= 1 << (index % 64);
                }
            }
        }
        for index in set_bits(&seen.cells) {
            self.hits[index] += 1;
        }
        self.history.push_back(seen);
    }

    /// The largest patch of busy cells that touch each other, as the cells
    /// around it (columns and rows, the ends not included) and how many of
    /// them are busy.
    fn busiest_patch(&mut self) -> Option<((usize, usize, usize, usize), usize)> {
        let needed = (self.history.len() as f64 * BUSY).ceil() as u32;
        let Patches { busy, visited, pending } = &mut self.patches;
        busy.clear();
        busy.extend(self.hits.iter().map(|hits| *hits >= needed.max(1)));
        visited.clear();
        visited.resize(busy.len(), false);
        pending.clear();
        let mut best: Option<((usize, usize, usize, usize), usize)> = None;
        for start in 0..busy.len() {
            if !busy[start] || visited[start] {
                continue;
            }
            visited[start] = true;
            pending.push(start);
            let (mut left, mut top, mut right, mut bottom, mut count) = (usize::MAX, usize::MAX, 0, 0, 0);
            while let Some(index) = pending.pop() {
                let (column, row) = (index % self.columns, index / self.columns);
                left = left.min(column);
                top = top.min(row);
                right = right.max(column + 1);
                bottom = bottom.max(row + 1);
                count += 1;
                let neighbours = [
                    (column > 0).then(|| index - 1),
                    (column + 1 < self.columns).then(|| index + 1),
                    (row > 0).then(|| index - self.columns),
                    (row + 1 < self.rows).then(|| index + self.columns),
                ];
                for neighbour in neighbours.into_iter().flatten() {
                    if busy[neighbour] && !visited[neighbour] {
                        visited[neighbour] = true;
                        pending.push(neighbour);
                    }
                }
            }
            if best.is_none_or(|(_, most)| count > most) {
                best = Some(((left, top, right, bottom), count));
            }
        }
        best
    }

    /// The area that looks like video in the pictures of the last second.
    fn candidate(&mut self) -> Option<Area> {
        let (first, last) = (self.history.front()?, self.history.back()?);
        if self.history.len() < PICTURES || last.when.saturating_sub(first.when) < SPAN {
            return None;
        }
        let ((left, top, right, bottom), count) = self.busiest_patch()?;
        if (count as f64) < ((right - left) * (bottom - top)) as f64 * FILL {
            return None;
        }
        let around = Area {
            left: left as u32 * CELL,
            top: top as u32 * CELL,
            width: ((right - left) as u32 * CELL).min(self.width - left as u32 * CELL),
            height: ((bottom - top) as u32 * CELL).min(self.height - top as u32 * CELL),
        };
        // The edges each picture's changes had there. A picture that also
        // changed beyond those cells says nothing about them: while a video
        // grows, its new edges count once its new cells are busy.
        let mut edges: [Vec<u32>; 4] = Default::default();
        let (far, low) = (around.left + around.width, around.top + around.height);
        for seen in &self.history {
            let mut bounds: Option<(u32, u32, u32, u32)> = None;
            for part in seen.changed.iter().filter(|changed| overlap(**changed, around).is_some()) {
                let right = part.left.saturating_add(part.width).min(self.width);
                let bottom = part.top.saturating_add(part.height).min(self.height);
                bounds = Some(bounds.map_or((part.left, part.top, right, bottom), |(left, top, far, low)| {
                    (left.min(part.left), top.min(part.top), far.max(right), low.max(bottom))
                }));
            }
            if let Some((left, top, right, bottom)) = bounds
                && left >= around.left
                && top >= around.top
                && right <= far
                && bottom <= low
            {
                edges[0].push(left);
                edges[1].push(top);
                edges[2].push(right);
                edges[3].push(bottom);
            }
        }
        let [left, top, right, bottom] = edges.map(|values| most_common(&values));
        // Even on every side, as 4:2:0 needs, and always shrinking: a pixel
        // at an odd edge belongs to what is beside the video (a border, a
        // button), which must stay exact, so it is left to the tiles.
        let (left, top) = ((left? + 1) & !1, (top? + 1) & !1);
        let (right, bottom) = (right? & !1, bottom? & !1);
        if right <= left || bottom <= top {
            return None;
        }
        let area = Area { left, top, width: right - left, height: bottom - top };
        (area.width >= SMALLEST.0 && area.height >= SMALLEST.1 && encodable(area.width, area.height)).then_some(area)
    }

    /// The share of `area` that `changed` covers; rectangles that overlap
    /// each other count twice, so at most one.
    fn covered(area: Area, changed: &[Area]) -> f64 {
        let pixels: u64 = changed
            .iter()
            .filter_map(|changed| overlap(*changed, area))
            .map(|part| u64::from(part.width) * u64::from(part.height))
            .sum();
        (pixels as f64 / (f64::from(area.width) * f64::from(area.height))).min(1.0)
    }

    /// Checks whether playing video has gone still (`STILL`) or ended (`LEAVE`).
    fn quiet(&mut self, when: Duration) -> Option<Step> {
        let playing = self.playing.as_mut()?;
        let quiet = when.saturating_sub(playing.covered);
        if quiet >= LEAVE {
            let exact = (!playing.exact).then_some(playing.area);
            self.playing = None;
            self.proposed = None;
            return Some(Step { video: None, exact, ended: true });
        }
        if quiet >= STILL {
            let exact = (!playing.exact).then_some(playing.area);
            playing.exact = true;
            return Some(Step { video: None, exact, ended: false });
        }
        None
    }

    /// A new picture at `when` (any clock that only goes forward) with these
    /// areas changed.
    pub fn step(&mut self, when: Duration, changed: &[Area]) -> Step {
        self.record(when, changed);
        let candidate = self.candidate();
        let settled = match (candidate, self.proposed) {
            (Some(area), Some((proposed, count))) if area == proposed => {
                self.proposed = Some((area, count + 1));
                (count + 1 >= SETTLED).then_some(area)
            }
            (Some(area), _) => {
                self.proposed = Some((area, 1));
                None
            }
            (None, _) => {
                self.proposed = None;
                None
            }
        };
        let Some(playing) = self.playing.as_mut() else {
            let Some(area) = settled else { return Step::default() };
            self.playing = Some(Playing { area, covered: when, exact: false });
            return Step { video: Some((area, true)), exact: None, ended: false };
        };
        if Self::covered(playing.area, changed) >= COVER {
            playing.covered = when;
            playing.exact = false;
        }
        // The video moved or changed size: a new stream there, and what
        // the old one showed ends exact.
        if let Some(area) = settled
            && area != playing.area
        {
            let old = playing.area;
            *playing = Playing { area, covered: when, exact: false };
            return Step { video: Some((area, true)), exact: Some(old), ended: false };
        }
        let area = playing.area;
        if let Some(step) = self.quiet(when) {
            return step;
        }
        let touched = changed.iter().any(|changed| overlap(*changed, area).is_some());
        Step { video: touched.then_some((area, false)), exact: None, ended: false }
    }

    /// No picture came; `when` is now. Says when the video area has to be
    /// sent as exact tiles, or video ended.
    pub fn idle(&mut self, when: Duration) -> Step {
        self.quiet(when).unwrap_or_default()
    }

    /// When `idle` next has something to say, if no picture comes first.
    pub fn next_check(&self) -> Option<Duration> {
        let playing = self.playing?;
        Some(playing.covered + if playing.exact { LEAVE } else { STILL })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: (u32, u32) = (1280, 720);
    const FRAME: Duration = Duration::from_millis(33);

    fn area(left: u32, top: u32, width: u32, height: u32) -> Area {
        Area { left, top, width, height }
    }

    /// Feeds `count` pictures a frame apart from `when`, each with `changed`.
    fn play(detector: &mut Detector, when: &mut Duration, count: usize, changed: &[Area]) -> Vec<Step> {
        (0..count)
            .map(|_| {
                *when += FRAME;
                detector.step(*when, changed)
            })
            .collect()
    }

    #[test]
    fn a_steadily_changing_rectangle_becomes_video_after_most_of_a_second() {
        let mut detector = Detector::new(SIZE.0, SIZE.1);
        let mut when = Duration::ZERO;
        let video = area(101, 51, 641, 361);
        let steps = play(&mut detector, &mut when, 40, &[video]);
        let started = steps.iter().position(|step| step.video.is_some()).expect("video starts");
        // Not before the pictures span `SPAN` and agreed `SETTLED` times.
        assert!(FRAME * started as u32 >= SPAN, "started after {started} pictures");
        assert!(started <= 30);
        // The exact rectangle, made even: shrunk by a pixel on each odd
        // side, so no pixel beside the video becomes lossy.
        let even = area(102, 52, 640, 360);
        assert_eq!(steps[started], Step { video: Some((even, true)), exact: None, ended: false });
        assert_eq!(detector.playing(), Some(even));
        // Then every picture is a frame of the same stream.
        assert!(
            steps[started + 1..]
                .iter()
                .all(|step| *step == Step { video: Some((even, false)), exact: None, ended: false })
        );
    }

    #[test]
    fn ordinary_windows_never_become_video() {
        let mut when = Duration::ZERO;
        // A caret blinking and a line being typed: small, and slow.
        let mut detector = Detector::new(SIZE.0, SIZE.1);
        for _ in 0..40 {
            when += Duration::from_millis(250);
            assert_eq!(detector.step(when, &[area(300, 200, 400, 20)]), Step::default());
        }
        // A spinner: steady, but smaller than `SMALLEST`.
        let mut detector = Detector::new(SIZE.0, SIZE.1);
        assert!(
            play(&mut detector, &mut when, 120, &[area(600, 300, 160, 96)]).iter().all(|step| *step == Step::default())
        );
        // A whole page changing now and then (scrolling in steps).
        let mut detector = Detector::new(SIZE.0, SIZE.1);
        for _ in 0..40 {
            when += Duration::from_millis(120);
            assert_eq!(detector.step(when, &[area(0, 0, 1280, 720)]), Step::default());
        }
        // A burst of change shorter than `SPAN`, as a window resizing.
        let mut detector = Detector::new(SIZE.0, SIZE.1);
        assert!(
            play(&mut detector, &mut when, 15, &[area(0, 0, 1280, 720)]).iter().all(|step| *step == Step::default())
        );
        // Two separate busy places with still cells between and around
        // them, as a list with two progress bars: neither is big enough.
        let mut detector = Detector::new(SIZE.0, SIZE.1);
        let bars = [area(100, 100, 600, 24), area(100, 400, 600, 24)];
        assert!(play(&mut detector, &mut when, 120, &bars).iter().all(|step| *step == Step::default()));
    }

    #[test]
    fn a_pause_ends_exact_and_playing_on_needs_no_new_stream() {
        let mut detector = Detector::new(SIZE.0, SIZE.1);
        let mut when = Duration::ZERO;
        let video = area(0, 0, 640, 360);
        play(&mut detector, &mut when, 40, &[video]);
        assert_eq!(detector.playing(), Some(video));
        let paused = when;
        // Nothing comes: after `STILL` the area is wanted exact, once.
        assert_eq!(detector.next_check(), Some(paused + STILL));
        assert_eq!(detector.idle(paused + STILL - Duration::from_millis(1)), Step::default());
        assert_eq!(detector.idle(paused + STILL), Step { video: None, exact: Some(video), ended: false });
        assert_eq!(detector.idle(paused + STILL + FRAME), Step::default());
        assert_eq!(detector.next_check(), Some(paused + LEAVE));
        // Something small changes inside it meanwhile (a pause symbol):
        // tiles, not video.
        assert_eq!(detector.step(paused + STILL * 2, &[area(300, 160, 40, 40)]), Step::default());
        // Playing on within `LEAVE` carries on the same stream.
        when = paused + Duration::from_millis(1500);
        assert_eq!(detector.step(when, &[video]), Step { video: Some((video, false)), exact: None, ended: false });
        // A long pause ends video; the area is exact already when it was
        // sent so, and sent now when not.
        let paused = when;
        assert_eq!(detector.idle(paused + LEAVE), Step { video: None, exact: Some(video), ended: true });
        assert_eq!(detector.playing(), None);
        assert_eq!(detector.next_check(), None);
    }

    #[test]
    fn small_changes_inside_a_stopped_video_do_not_keep_it_going() {
        let mut detector = Detector::new(SIZE.0, SIZE.1);
        let mut when = Duration::ZERO;
        let video = area(0, 0, 640, 360);
        play(&mut detector, &mut when, 40, &[video]);
        // Only a progress bar inside the area goes on changing.
        let steps = play(&mut detector, &mut when, 80, &[area(0, 340, 640, 8)]);
        // Frames while it may still be video, then exact tiles once, then
        // plain tiles, then the end.
        let exact = steps.iter().position(|step| step.exact.is_some()).expect("sent exact");
        assert!(steps[..exact].iter().all(|step| step.video == Some((video, false))));
        assert!((FRAME * exact as u32) >= STILL - FRAME && (FRAME * exact as u32) <= STILL + FRAME * 2);
        let ended = steps.iter().position(|step| step.ended).expect("ends");
        assert!(steps[exact + 1..ended].iter().all(|step| *step == Step::default()));
        assert_eq!(steps[ended], Step { video: None, exact: None, ended: true });
    }

    #[test]
    fn video_that_moves_starts_a_new_stream_and_leaves_the_old_place_exact() {
        let mut detector = Detector::new(SIZE.0, SIZE.1);
        let mut when = Duration::ZERO;
        let small = area(0, 0, 640, 360);
        play(&mut detector, &mut when, 40, &[small]);
        // The player goes full window.
        let large = area(0, 0, 1280, 720);
        let steps = play(&mut detector, &mut when, 60, &[large]);
        let moved = steps.iter().position(|step| step.video == Some((large, true))).expect("moves");
        assert_eq!(steps[moved].exact, Some(small));
        assert!(steps[..moved].iter().all(|step| step.video == Some((small, false))));
        assert!(steps[moved + 1..].iter().all(|step| step.video == Some((large, false))));
    }

    #[test]
    fn something_else_changing_does_not_widen_the_video() {
        let mut detector = Detector::new(SIZE.0, SIZE.1);
        let mut when = Duration::ZERO;
        let video = area(64, 64, 640, 360);
        // A clock far from the video ticks in every fourth picture, and
        // once the whole window is damaged.
        let mut started = None;
        for picture in 0..60 {
            when += FRAME;
            let mut changed = vec![video];
            if picture % 4 == 0 {
                changed.push(area(1100, 680, 120, 20));
            }
            if picture == 20 {
                changed = vec![area(0, 0, 1280, 720)];
            }
            if let Some((area, true)) = detector.step(when, &changed).video {
                started = Some(area);
            }
        }
        assert_eq!(started, Some(video));
    }

    #[test]
    fn what_is_left_outside_a_hole() {
        let whole = area(0, 0, 100, 100);
        assert_eq!(outside(whole, area(200, 200, 10, 10)), vec![whole]);
        assert!(outside(area(10, 10, 20, 20), whole).is_empty());
        let rest = outside(whole, area(20, 30, 40, 50));
        assert_eq!(rest, vec![area(0, 0, 100, 30), area(0, 80, 100, 20), area(0, 30, 20, 50), area(60, 30, 40, 50)]);
        let pixels: u32 = rest.iter().map(|part| part.width * part.height).sum();
        assert_eq!(pixels, 100 * 100 - 40 * 50);
        // A hole over one corner.
        assert_eq!(outside(whole, area(50, 50, 100, 100)), vec![area(0, 0, 100, 50), area(0, 50, 50, 50)]);
    }

    #[test]
    fn odd_pictures_keep_the_area_inside() {
        let mut detector = Detector::new(641, 361);
        let mut when = Duration::ZERO;
        let steps = play(&mut detector, &mut when, 40, &[area(0, 0, 641, 361)]);
        let started = steps.iter().find_map(|step| step.video).expect("video starts");
        assert_eq!(started, (area(0, 0, 640, 360), true));
    }

    #[test]
    fn an_odd_edge_is_left_to_the_tiles_not_taken_into_the_video() {
        // Every parity of every side: the area lies inside what changed.
        for (left, top, width, height) in
            [(100, 50, 640, 360), (101, 50, 640, 360), (100, 51, 641, 361), (101, 51, 642, 362)]
        {
            let mut detector = Detector::new(SIZE.0, SIZE.1);
            let mut when = Duration::ZERO;
            let changing = area(left, top, width, height);
            let steps = play(&mut detector, &mut when, 40, &[changing]);
            let (video, _) = steps.iter().find_map(|step| step.video).expect("video starts");
            assert!(video.left >= left && video.top >= top, "{video:?} inside {changing:?}");
            assert!(video.left + video.width <= left + width, "{video:?} inside {changing:?}");
            assert!(video.top + video.height <= top + height, "{video:?} inside {changing:?}");
            assert!([video.left, video.top, video.width, video.height].iter().all(|side| side % 2 == 0));
            // At most one pixel is given back on each side.
            assert!(video.left - left <= 1 && video.top - top <= 1);
            assert!(left + width - (video.left + video.width) <= 1);
            assert!(top + height - (video.top + video.height) <= 1);
        }
    }
}
