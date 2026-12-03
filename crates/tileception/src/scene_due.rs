//! When a still screen next has to be drawn again.
//!
//! On the hardware a frame is drawn when something asks for one: input, a
//! client's commit, or [`Tileception::schedule_render`]. What changes with
//! nothing asking, such as the clock, a blinking caret or a card fading
//! out, is worked out here as the time it is next due, so an idle screen
//! is not rebuilt ten times a second just in case.
//!
//! Long-lived screens (the desktop with its bar, the welcome screen) get
//! exact times. Short-lived ones (Settings, the Wizard, the screenshot
//! tools, notification popups, the lock screen) keep being looked at every
//! [`STILL_POLL`] while they show, as before. And whatever is still left
//! out is looked at every [`SAFETY_NET`] at least.

use std::time::{Duration, Instant, SystemTime};

use crate::Tileception;

/// About one frame at 60 Hz.
pub const FRAME: Duration = Duration::from_millis(16);
/// The shortest wait for a change that is due, should a due time stay in
/// the past.
pub const DUE_FLOOR: Duration = Duration::from_millis(4);
/// How often a screen with something short-lived on it is looked at for
/// changes nothing asked to draw.
pub const STILL_POLL: Duration = Duration::from_millis(100);
/// The longest a still screen goes without being looked at: whatever the
/// times below leave out is late by this much at most.
pub const SAFETY_NET: Duration = Duration::from_secs(1);

/// How long a text caret shows in each second of blinking.
const CARET_ON: Duration = Duration::from_millis(600);
/// One on and off of a caret.
const CARET_PERIOD: Duration = Duration::from_secs(1);

/// The earliest time something on screen changes by itself, if anything
/// does.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Due(Option<Instant>);

impl Due {
    pub fn get(self) -> Option<Instant> {
        self.0
    }

    /// Something changes at `when`.
    pub fn change_at(&mut self, when: Instant) {
        self.0 = Some(self.0.map_or(when, |due| due.min(when)));
    }

    /// Something changes from time to time: look again soon, as often as a
    /// still screen always was.
    pub fn poll(&mut self, now: Instant) {
        self.change_at(now + STILL_POLL);
    }

    /// Something moves: the next frame.
    pub fn frame(&mut self, now: Instant) {
        self.change_at(now + FRAME);
    }

    /// Something shows until `end`, and changes then.
    pub fn ending(&mut self, now: Instant, end: Instant) {
        if end >= now {
            self.change_at(end);
        }
    }

    /// An animation that began at `since` and lasts `length`: every frame
    /// while it runs.
    pub fn animating(&mut self, now: Instant, since: Instant, length: Duration) {
        if since <= now && now < since + length {
            self.frame(now);
        }
    }

    /// A caret that blinks from `since`: when it next goes on or off.
    pub fn caret(&mut self, now: Instant, since: Instant) {
        self.change_at(now + until_blink(now.saturating_duration_since(since), CARET_ON, CARET_PERIOD));
    }

    pub fn merge(&mut self, other: Due) {
        if let Some(when) = other.0 {
            self.change_at(when);
        }
    }
}

/// How long until something on for `shown` of every `period`, `elapsed`
/// into it, next goes on or off.
pub fn until_blink(elapsed: Duration, shown: Duration, period: Duration) -> Duration {
    let period_nanos = period.as_nanos().max(1);
    let phase = elapsed.as_nanos() % period_nanos;
    let shown = shown.as_nanos().min(period_nanos);
    let next = if phase < shown { shown } else { period_nanos };
    Duration::from_nanos(u64::try_from(next - phase).unwrap_or(u64::MAX))
}

/// How long until the wall clock, `since_epoch` into Unix time, next turns
/// over a whole `period` (a second, a minute). Every time zone is a whole
/// number of minutes from UTC, so local minutes turn with UTC ones.
pub fn until_tick(since_epoch: Duration, period: Duration) -> Duration {
    let period_nanos = period.as_nanos().max(1);
    let into = since_epoch.as_nanos() % period_nanos;
    Duration::from_nanos(u64::try_from(period_nanos - into).unwrap_or(u64::MAX))
}

/// How long a still screen waits before it is drawn again, for what is
/// `due` at `now`.
pub fn still_wait(now: Instant, due: Option<Instant>) -> Duration {
    due.map_or(SAFETY_NET, |due| due.saturating_duration_since(now)).clamp(DUE_FLOOR, SAFETY_NET)
}

impl Tileception {
    /// When the current screen next changes with nothing asking for a
    /// frame. Per-screen state (bar, strip, wallpaper) is the current
    /// output's, so this is asked once for every screen drawn.
    pub fn scene_due(&self, now: Instant) -> Due {
        let mut due = Due::default();
        // The clock in the bar, on the welcome screen and in the calendar
        // chip shows minutes.
        if let Ok(since_epoch) = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH) {
            due.change_at(now + until_tick(since_epoch, Duration::from_secs(60)));
        }
        if self.short_lived_shown() {
            due.poll(now);
        }
        match self.duck_due(now) {
            crate::duck::DuckDue::Never => {}
            crate::duck::DuckDue::Every => due.frame(now),
            crate::duck::DuckDue::Due(when) => due.change_at(when),
        }
        if self.world.is_animating(self.now()) {
            due.frame(now);
        }
        if !matches!(self.fade_in, crate::render::FadeIn::Off) {
            due.frame(now);
        }
        if self.config.file.pointer.shake_to_find && self.shake.active(now) {
            due.frame(now);
        }
        self.bar_due(now, &mut due);
        self.strip_due(now, &mut due);
        self.desk_due(now, &mut due);
        // A new wallpaper fading in over the old one, until the frame
        // that finds it done lets the old one go.
        if self.wallpaper.picture.as_ref().is_some_and(|picture| picture.previous.is_some()) {
            due.frame(now);
        }
        self.launcher_due(now, &mut due);
        self.notifications_due(now, &mut due);
        due
    }

    /// Something that changes often by itself, or that has not been given
    /// times of its own, is on screen: it is looked at as often as before.
    fn short_lived_shown(&self) -> bool {
        // The greeter and the lock screen it draws: rain, a caret, a clock.
        self.greeter.is_some()
            || self.draws_lock_screen()
            || self.settings.open
            || self.doctor.open
            || self.updates.window.open
            || self.feedback.is_some()
            || self.shot.is_some()
            || self.recording.is_some()
            || self.colour_pick.is_some()
            || self.power_menu.is_some()
            || self.outputs.previewing()
            || self.osd_visible()
            || self.game_toast_shown()
            // Captures waiting for a change, and windows sent to other
            // machines, go out with frames.
            || !self.pending_captures.is_empty()
            || self.image_copy.copying_windows()
            || !self.handoff.windows.away.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn millis(count: u64) -> Duration {
        Duration::from_millis(count)
    }

    #[test]
    fn a_caret_is_due_when_it_next_goes_on_or_off() {
        assert_eq!(until_blink(millis(0), CARET_ON, CARET_PERIOD), millis(600));
        assert_eq!(until_blink(millis(599), CARET_ON, CARET_PERIOD), millis(1));
        assert_eq!(until_blink(millis(600), CARET_ON, CARET_PERIOD), millis(400));
        assert_eq!(until_blink(millis(999), CARET_ON, CARET_PERIOD), millis(1));
        assert_eq!(until_blink(millis(1000), CARET_ON, CARET_PERIOD), millis(600));
        assert_eq!(until_blink(millis(4250), CARET_ON, CARET_PERIOD), millis(350));
    }

    #[test]
    fn a_caret_changes_at_the_time_given() {
        // Drawn as `elapsed % 1000 < 600`, the way every field does.
        let visible = |elapsed: Duration| elapsed.as_millis() % 1000 < 600;
        for start in [0, 1, 250, 599, 600, 601, 999, 12_345] {
            let elapsed = millis(start);
            let wait = until_blink(elapsed, CARET_ON, CARET_PERIOD);
            assert_eq!(visible(elapsed + wait - millis(1)), visible(elapsed), "{start} ms: no change before");
            assert_ne!(visible(elapsed + wait), visible(elapsed), "{start} ms: a change then");
        }
    }

    #[test]
    fn the_clock_is_due_when_the_minute_turns() {
        let minute = Duration::from_secs(60);
        assert_eq!(until_tick(Duration::from_secs(1_700_000_040), minute), Duration::from_secs(60));
        assert_eq!(until_tick(Duration::from_millis(1_700_000_099_250), minute), millis(750));
        assert_eq!(until_tick(Duration::from_millis(1_700_000_041_000), minute), Duration::from_secs(59));
        assert_eq!(until_tick(Duration::from_millis(5_500), Duration::from_secs(1)), millis(500));
    }

    #[test]
    fn the_earliest_change_wins() {
        let now = Instant::now();
        let mut due = Due::default();
        assert_eq!(due.get(), None);
        due.change_at(now + millis(500));
        due.change_at(now + millis(800));
        assert_eq!(due.get(), Some(now + millis(500)));
        due.poll(now);
        assert_eq!(due.get(), Some(now + STILL_POLL));
        let mut other = Due::default();
        other.frame(now);
        due.merge(other);
        assert_eq!(due.get(), Some(now + FRAME));
    }

    #[test]
    fn an_animation_asks_for_frames_only_while_it_runs() {
        let now = Instant::now();
        let length = millis(160);
        let mut due = Due::default();
        due.animating(now, now - millis(200), length);
        assert_eq!(due.get(), None, "over");
        due.animating(now, now + millis(50), length);
        assert_eq!(due.get(), None, "not begun");
        due.animating(now, now - millis(100), length);
        assert_eq!(due.get(), Some(now + FRAME));
    }

    #[test]
    fn what_ends_is_due_then_and_not_after() {
        let now = Instant::now();
        let mut due = Due::default();
        due.ending(now, now - millis(1));
        assert_eq!(due.get(), None);
        due.ending(now, now + millis(1500));
        assert_eq!(due.get(), Some(now + millis(1500)));
    }

    #[test]
    fn a_still_screen_waits_between_the_floor_and_the_safety_net() {
        let now = Instant::now();
        assert_eq!(still_wait(now, None), SAFETY_NET);
        assert_eq!(still_wait(now, Some(now + Duration::from_secs(40))), SAFETY_NET);
        assert_eq!(still_wait(now, Some(now + millis(250))), millis(250));
        assert_eq!(still_wait(now, Some(now)), DUE_FLOOR);
        assert_eq!(still_wait(now + millis(10), Some(now)), DUE_FLOOR);
    }
}
