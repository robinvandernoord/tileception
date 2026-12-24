//! Controls when the screen is redrawn. There is no idle polling: a frame is
//! rendered when a redraw is requested ([`Tileception::schedule_render`]:
//! input, a program's commit, a state change), during brief grace frames after
//! a change (to catch immediate follow-up updates), and when a timed update is
//! due ([`Tileception::next_due`]: an animation, a timeout, the clock's next
//! minute, a blinking caret).
//!
//! Anything drawn that updates on its own must therefore report its due time
//! here or request a redraw when it changes. Backends log any frame that
//! changed without a requested redraw, exposing elements that do neither.

use std::time::{Duration, Instant, SystemTime};

use smithay::output::Output;

use crate::Tileception;

/// About one frame at 60 Hz.
pub const FRAME: Duration = Duration::from_millis(16);
/// Consecutive unchanged frames (about a quarter of a second) before stopping
/// redraws after an animation, allowing for occasional still frames.
pub const QUIET_FRAMES: u32 = 15;
/// The same after a requested redraw (a commit or input): follow-up changes
/// usually request another redraw or appear at once, so this period is brief.
pub const ASKED_FRAMES: u32 = 3;
/// Minimum delay before a due redraw if its due time is already in the past.
pub const DUE_FLOOR: Duration = Duration::from_millis(4);
/// Maximum retry delay after a failed frame: backoff doubles from [`FRAME`] on
/// each consecutive failure up to this limit.
pub const RETRY_MAX: Duration = Duration::from_secs(1);
/// Duration the caret stays visible within each [`BLINK`] cycle.
const CARET_ON: Duration = Duration::from_millis(600);
pub const BLINK: Duration = Duration::from_secs(1);

/// When a rendered element next updates on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Due {
    /// No update until a redraw is requested.
    Never,
    /// Updating now: redraw every frame.
    Every,
    /// Next scheduled update.
    Then(Instant),
}

impl Due {
    /// Returns the earlier of two due times.
    #[must_use]
    pub fn min(self, other: Due) -> Due {
        match (self, other) {
            (Due::Every, _) | (_, Due::Every) => Due::Every,
            (Due::Never, due) | (due, Due::Never) => due,
            (Due::Then(one), Due::Then(other)) => Due::Then(one.min(other)),
        }
    }

    /// Returns `Due::Every` while `moving`, otherwise `Due::Never`.
    pub fn every(moving: bool) -> Due {
        if moving { Due::Every } else { Due::Never }
    }

    /// Returns `Due::Then` at `when`, or `Due::Never` if `None`.
    pub fn when(when: Option<Instant>) -> Due {
        when.map_or(Due::Never, Due::Then)
    }

    /// Returns `Due::Every` until `end`, then `Due::Never`.
    pub fn until(end: Instant, now: Instant) -> Due {
        Due::every(now < end)
    }

    /// Returns `Due::Then(when)` if `when` is in the future, else `Due::Never`.
    pub fn ahead(when: Instant, now: Instant) -> Due {
        if when > now { Due::Then(when) } else { Due::Never }
    }

    /// Returns the wait duration from `now`, or `None` for `Due::Never`.
    pub fn wait(self, now: Instant) -> Option<Duration> {
        match self {
            Due::Never => None,
            Due::Every => Some(FRAME),
            Due::Then(when) => Some(when.saturating_duration_since(now).max(DUE_FLOOR)),
        }
    }

    /// Returns whether a redraw is due by `now`.
    pub fn reached(self, now: Instant) -> bool {
        match self {
            Due::Never => false,
            Due::Every => true,
            Due::Then(when) => when <= now,
        }
    }
}

/// Returns when a caret blinking from `since` (visible for [`CARET_ON`] of
/// every [`BLINK`]) next toggles.
pub fn caret(since: Instant, now: Instant) -> Due {
    toggle(since, now, BLINK, CARET_ON)
}

/// Returns the next on/off transition for an element visible for `shown` of
/// every `period` from `since`.
pub fn toggle(since: Instant, now: Instant, period: Duration, shown: Duration) -> Due {
    let period_ns = period.as_nanos().max(1);
    let into = now.saturating_duration_since(since).as_nanos() % period_ns;
    let on_ns = shown.as_nanos();
    let left = if into < on_ns { on_ns - into } else { period_ns - into };
    Due::Then(now + Duration::from_nanos(u64::try_from(left).unwrap_or(u64::MAX)))
}

/// Returns the next update for an element that steps every `every` from
/// `since`.
pub fn step(since: Instant, now: Instant, every: Duration) -> Due {
    toggle(since, now, every, every)
}

/// Returns the wall clock's next whole minute as a due instant, for clocks
/// displaying minutes.
pub fn next_minute(now: Instant) -> Due {
    next_wall(now, wall_at(now), 60_000)
}

/// Returns the wall clock's next whole second, for clocks displaying seconds.
pub fn next_second(now: Instant) -> Due {
    next_wall(now, wall_at(now), 1000)
}

/// Returns the wall-clock time at `now`, even if `now` has passed, so changes
/// after `now` are still drawn.
pub fn wall_at(now: Instant) -> SystemTime {
    let since = Instant::now().saturating_duration_since(now);
    SystemTime::now().checked_sub(since).unwrap_or(SystemTime::UNIX_EPOCH)
}

/// Returns when the wall clock at `wall` (read at `now`) next passes a multiple
/// of `every_ms`, plus a small margin so the next read sees the new value.
fn next_wall(now: Instant, wall: SystemTime, every_ms: u128) -> Due {
    let since_epoch = wall.duration_since(SystemTime::UNIX_EPOCH).map_or(0, |since| since.as_millis());
    let left = every_ms - since_epoch % every_ms;
    Due::Then(now + Duration::from_millis(u64::try_from(left).unwrap_or(0) + 2))
}

/// Tracks frame pacing for a screen: whether it has stayed still and when to
/// check for another frame.
#[derive(Debug, Default)]
pub struct Pacing {
    /// Consecutive unchanged frames.
    quiet: u32,
}

impl Pacing {
    /// Returns whether the screen has remained unchanged past the grace frames.
    pub fn still(&self) -> bool {
        self.quiet > QUIET_FRAMES
    }

    /// Records a render pass: whether output `changed`, whether a redraw was
    /// requested (`asked`), and whether it ran for a `due` update (which
    /// schedules its own next change and starts no grace frames).
    pub fn passed(&mut self, changed: bool, asked: bool, due: bool) {
        self.quiet = match (changed, asked) {
            (true, false) if due => self.quiet,
            (true, false) => 0,
            (true, true) => QUIET_FRAMES - ASKED_FRAMES,
            (false, _) => self.quiet.saturating_add(1),
        };
    }

    /// Returns the delay until the next automatic check and whether it is for a
    /// due update rather than a grace frame (a screen's [`Retry`] counts as due
    /// and starts no grace frames), or `None` if no redraw is scheduled.
    pub fn next(&self, due: Due, now: Instant) -> Option<(Duration, bool)> {
        let grace = (!self.still()).then_some(FRAME);
        match (grace, due.wait(now)) {
            (Some(grace), Some(due)) if due < grace => Some((due, true)),
            (Some(grace), _) => Some((grace, false)),
            (None, Some(due)) => Some((due, true)),
            (None, None) => None,
        }
    }
}

/// Retry state for a screen whose frames failed to draw or queue. Retries run
/// even when the screen is still, with exponential backoff, and wait until due
/// regardless of other screens drawing.
#[derive(Debug, Default)]
pub struct Retry {
    /// Consecutive failures.
    failures: u32,
    /// Earliest time for the next retry.
    due_at: Option<Instant>,
}

impl Retry {
    /// Records a failure at `now`. Returns whether it is the first in a row:
    /// only that one warrants a warning.
    pub fn failed(&mut self, now: Instant) -> bool {
        self.failures = self.failures.saturating_add(1);
        let doublings = (self.failures - 1).min(8);
        self.due_at = Some(now + (FRAME * 2u32.pow(doublings)).min(RETRY_MAX));
        self.failures == 1
    }

    /// Records a successful queue and returns whether earlier attempts failed.
    pub fn succeeded(&mut self) -> bool {
        let failed = self.failures > 0;
        self.clear();
        failed
    }

    /// Clears the retry state after an empty render pass.
    pub fn clear(&mut self) {
        *self = Retry::default();
    }

    /// Returns whether the retry backoff is still active at `now`.
    pub fn waiting(&self, now: Instant) -> bool {
        self.due_at.is_some_and(|due_at| due_at > now)
    }

    /// Returns when the next retry is due, or `Due::Never` if none.
    pub fn due(&self) -> Due {
        Due::when(self.due_at)
    }
}

impl Tileception {
    /// Returns when any rendered element on any screen next updates on its own.
    /// Elements with their own redraw timers (such as an animated pointer or
    /// wallpaper folder rotation) are excluded.
    pub fn next_due(&mut self, now: Instant) -> Due {
        let mut due = self.duck_due(now).min(self.session_due(now));
        if self.is_locked() {
            // A locked screen shows only the lock screen (no bar, strip,
            // wallpaper or view). Tileception's own lock screen also draws
            // allowed notification popups on each screen.
            if self.draws_lock_screen() {
                for output in self.all_outputs() {
                    if let Some(cards) = self.with_output(&output, |state| state.notifications_due(now)) {
                        due = due.min(cards);
                    }
                }
            }
            return due;
        }
        for output in self.all_outputs() {
            if let Some(screen) = self.with_output(&output, |state| state.screen_due(now)) {
                due = due.min(screen);
            }
        }
        due
    }

    /// Returns the next automatic update not tied to a single screen.
    fn session_due(&self, now: Instant) -> Due {
        if self.is_locked() {
            // Only the lock screen is shown, with the volume and brightness
            // card and shake-to-find over it. An external locker draws itself
            // and requests frames by committing; elements left open behind the
            // lock (such as an overlay caret or a menu) are not drawn.
            let locker = match self.greeter.as_deref() {
                Some(greeter) if self.draws_lock_screen() => self.greeter_due(greeter, now),
                _ => Due::Never,
            };
            return locker.min(self.osd_due(now)).min(self.shake_due(now));
        }
        Due::every(self.fade_in != crate::render::FadeIn::Off)
            .min(self.osd_due(now))
            .min(self.game_toast_due(now))
            .min(self.launcher_due(now))
            .min(self.media_due(now))
            .min(self.panel_due(now))
            .min(self.feedback_due(now))
            .min(self.doctor_due(now))
            .min(self.power_menu_due(now))
            .min(self.desk_due(now))
            .min(self.shake_due(now))
            .min(self.shot_due(now))
            .min(self.settings_due(now))
            .min(self.client_windows_due(now))
    }

    /// Returns the next automatic update on the active screen: its bar,
    /// minimized-window strip, wallpaper, view and visible notification cards.
    fn screen_due(&mut self, now: Instant) -> Due {
        // A gesture holding the view partway requests a frame as the fingers
        // move; while they rest, nothing changes. A split screen also draws its
        // other areas, so a moving camera in any area counts regardless of
        // focus.
        let world_now = self.now();
        let moving = self.area_worlds().iter().any(|(_, world)| world.moves_by_itself(world_now));
        Due::every(moving)
            .min(self.bar_due(now))
            .min(self.strip_due(now))
            .min(self.wallpaper_due(now))
            .min(self.notifications_due(now))
    }

    /// Sends frame callbacks for everything shown on `output`: visible windows
    /// (across all areas of a split screen, excluding hidden minimized
    /// windows), layer surfaces and anything else waiting on them. Call in the
    /// output's context.
    pub fn send_frame_callbacks(&self, output: &Output) {
        let elapsed = self.start.elapsed();
        for (_, window) in self.windows.iter().filter(|(window_id, _)| self.screen_shows(**window_id)) {
            window.send_frame(output, elapsed, Some(Duration::ZERO), |_, _| Some(output.clone()));
        }
        self.send_layer_frames(elapsed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sooner_wins() {
        let now = Instant::now();
        let later = now + Duration::from_secs(1);
        assert_eq!(Due::Never.min(Due::Never), Due::Never);
        assert_eq!(Due::Never.min(Due::Then(now)), Due::Then(now));
        assert_eq!(Due::Then(later).min(Due::Then(now)), Due::Then(now));
        assert_eq!(Due::Then(now).min(Due::Every), Due::Every);
        assert_eq!(Due::Every.min(Due::Never), Due::Every);
    }

    #[test]
    fn waits_for_what_is_due() {
        let now = Instant::now();
        assert_eq!(Due::Never.wait(now), None);
        assert_eq!(Due::Every.wait(now), Some(FRAME));
        assert_eq!(Due::Then(now + Duration::from_secs(2)).wait(now), Some(Duration::from_secs(2)));
        // Wait time never drops below `DUE_FLOOR`, even when overdue.
        assert_eq!(Due::Then(now).wait(now + Duration::from_secs(1)), Some(DUE_FLOOR));
        assert!(Due::until(now + Duration::from_millis(5), now) == Due::Every);
        assert_eq!(Due::until(now, now), Due::Never);
        assert_eq!(Due::ahead(now, now + Duration::from_millis(1)), Due::Never);
    }

    #[test]
    fn the_clock_is_due_at_its_next_minute() {
        let now = Instant::now();
        let wall = |millis: u64| SystemTime::UNIX_EPOCH + Duration::from_millis(millis);
        // At 12:00:20.500, the next update is due just after 12:01:00.
        assert_eq!(
            next_wall(now, wall(12 * 3_600_000 + 20_500), 60_000),
            Due::Then(now + Duration::from_millis(39_500 + 2))
        );
        // On a minute boundary, schedules the next minute.
        assert_eq!(next_wall(now, wall(60_000), 60_000), Due::Then(now + Duration::from_millis(60_002)));
        // Seconds: waits for the rest of the current second.
        assert_eq!(next_wall(now, wall(20_250), 1000), Due::Then(now + Duration::from_millis(752)));
        let Due::Then(minute) = next_minute(now) else { panic!("the clock is always due") };
        assert!(minute > now && minute <= now + Duration::from_millis(60_002));
    }

    #[test]
    fn a_caret_is_due_when_it_turns_on_or_off() {
        let since = Instant::now();
        let millis = Duration::from_millis;
        assert_eq!(caret(since, since), Due::Then(since + millis(600)));
        assert_eq!(caret(since, since + millis(599)), Due::Then(since + millis(600)));
        assert_eq!(caret(since, since + millis(600)), Due::Then(since + millis(1000)));
        assert_eq!(caret(since, since + millis(2100)), Due::Then(since + millis(2600)));
        assert_eq!(step(since, since + millis(450), millis(400)), Due::Then(since + millis(800)));
    }

    #[test]
    fn a_still_screen_is_looked_at_only_when_something_is_due() {
        let now = Instant::now();
        let mut pacing = Pacing::default();
        // Grace frames after a change.
        pacing.passed(true, false, false);
        assert_eq!(pacing.next(Due::Never, now), Some((FRAME, false)));
        for _ in 0..=QUIET_FRAMES {
            assert!(!pacing.still());
            pacing.passed(false, false, false);
        }
        assert!(pacing.still());
        // Once still, no frames are scheduled unless an update is due.
        assert_eq!(pacing.next(Due::Never, now), None);
        assert_eq!(pacing.next(Due::Every, now), Some((FRAME, true)));
        let minute = now + Duration::from_secs(60);
        assert_eq!(pacing.next(Due::Then(minute), now), Some((Duration::from_secs(60), true)));
        // A frame drawn for a due update starts no grace frames.
        pacing.passed(true, false, true);
        assert!(pacing.still());
        // A requested frame starts a brief grace period.
        pacing.passed(true, true, false);
        assert!(!pacing.still());
        // Something due sooner than a grace frame comes first.
        let soon = now + Duration::from_millis(5);
        assert_eq!(pacing.next(Due::Then(soon), now), Some((Duration::from_millis(5), true)));
    }

    #[test]
    fn a_failed_screen_is_tried_again_ever_later() {
        let now = Instant::now();
        let mut retry = Retry::default();
        assert_eq!(retry.due(), Due::Never);
        assert!(!retry.waiting(now));
        // Only the first failure in a row is worth a warning.
        assert!(retry.failed(now));
        assert_eq!(retry.due(), Due::Then(now + FRAME));
        assert!(retry.waiting(now));
        assert!(!retry.waiting(now + FRAME));
        assert!(!retry.failed(now));
        assert_eq!(retry.due(), Due::Then(now + FRAME * 2));
        for _ in 0..8 {
            retry.failed(now);
        }
        // After repeated failures, retries happen within a second and no
        // sooner, regardless of other draws.
        assert_eq!(retry.due(), Due::Then(now + RETRY_MAX));
        assert!(retry.waiting(now + RETRY_MAX / 2));
        // A retry counts as due: it starts no grace frames.
        let mut pacing = Pacing::default();
        for _ in 0..=QUIET_FRAMES {
            pacing.passed(false, false, false);
        }
        assert_eq!(pacing.next(Due::Never.min(retry.due()), now), Some((RETRY_MAX, true)));
        // Queueing a frame clears the retry and reports recovery once.
        assert!(retry.succeeded());
        assert_eq!(retry.due(), Due::Never);
        assert!(!retry.succeeded());
        // An empty pass clears the retry and failure count without reporting
        // recovery. The next failure starts a new streak.
        retry.failed(now);
        retry.clear();
        assert_eq!(retry.due(), Due::Never);
        assert!(!retry.succeeded());
        assert!(retry.failed(now));
    }
}
