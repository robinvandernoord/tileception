//! When the screen is drawn again. There is no idle polling: a frame is made
//! when something asks for one ([`Tileception::schedule_render`]: input,
//! a program's commit, a change of state), for a short while after a change
//! (the grace frames, which catch what follows right after it), and when
//! something that changes with time alone is due ([`Tileception::next_due`]:
//! an animation, a timeout, the clock's next minute, a blinking caret).
//!
//! Anything drawn that changes by itself must therefore say so here, or ask
//! for a frame when it changes. The backends log a frame that came out
//! changed while nothing asked for it, which is how one that does neither
//! shows up.

use std::time::{Duration, Instant, SystemTime};

use smithay::output::Output;

use crate::Tileception;

/// About one frame at 60 Hz.
pub const FRAME: Duration = Duration::from_millis(16);
/// Empty frames in a row, about a quarter of a second, before frames stop
/// being made after an animation: it may have a still frame now and then.
pub const QUIET_FRAMES: u32 = 15;
/// The same after a frame that was asked for (a commit, input): what it
/// starts mostly asks again or shows at once, so it is looked after briefly.
pub const ASKED_FRAMES: u32 = 3;
/// The shortest wait for something due, should a due time stay in the past.
pub const DUE_FLOOR: Duration = Duration::from_millis(4);
/// The longest wait before drawing again after a frame failed: the wait
/// doubles from [`FRAME`] with each failure in a row up to this.
pub const RETRY_MAX: Duration = Duration::from_secs(1);
/// The caret shows for this long of every [`BLINK`].
const CARET_ON: Duration = Duration::from_millis(600);
pub const BLINK: Duration = Duration::from_secs(1);

/// When something drawn next changes by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Due {
    /// Nothing changes until something asks.
    Never,
    /// Changing now: every frame.
    Every,
    /// Its next change.
    Then(Instant),
}

impl Due {
    /// The sooner of the two.
    #[must_use]
    pub fn min(self, other: Due) -> Due {
        match (self, other) {
            (Due::Every, _) | (_, Due::Every) => Due::Every,
            (Due::Never, due) | (due, Due::Never) => due,
            (Due::Then(one), Due::Then(other)) => Due::Then(one.min(other)),
        }
    }

    /// Every frame while `moving`.
    pub fn every(moving: bool) -> Due {
        if moving { Due::Every } else { Due::Never }
    }

    /// At `when`, if anything.
    pub fn when(when: Option<Instant>) -> Due {
        when.map_or(Due::Never, Due::Then)
    }

    /// Every frame until `end`.
    pub fn until(end: Instant, now: Instant) -> Due {
        Due::every(now < end)
    }

    /// At `when` while it is still to come: a timeout not yet reached.
    pub fn ahead(when: Instant, now: Instant) -> Due {
        if when > now { Due::Then(when) } else { Due::Never }
    }

    /// How long until it is due, from `now`; `None` for never.
    pub fn wait(self, now: Instant) -> Option<Duration> {
        match self {
            Due::Never => None,
            Due::Every => Some(FRAME),
            Due::Then(when) => Some(when.saturating_duration_since(now).max(DUE_FLOOR)),
        }
    }

    /// Whether it is due by `now`.
    pub fn reached(self, now: Instant) -> bool {
        match self {
            Due::Never => false,
            Due::Every => true,
            Due::Then(when) => when <= now,
        }
    }
}

/// The next time a caret that blinks from `since` (on for [`CARET_ON`] of
/// every [`BLINK`]) turns on or off.
pub fn caret(since: Instant, now: Instant) -> Due {
    toggle(since, now, BLINK, CARET_ON)
}

/// The next change of something that is on for `shown` of every `period` from
/// `since`, and off the rest.
pub fn toggle(since: Instant, now: Instant, period: Duration, shown: Duration) -> Due {
    let period_ns = period.as_nanos().max(1);
    let into = now.saturating_duration_since(since).as_nanos() % period_ns;
    let on_ns = shown.as_nanos();
    let left = if into < on_ns { on_ns - into } else { period_ns - into };
    Due::Then(now + Duration::from_nanos(u64::try_from(left).unwrap_or(u64::MAX)))
}

/// The next step of something that changes every `every` from `since`.
pub fn step(since: Instant, now: Instant, every: Duration) -> Due {
    toggle(since, now, every, every)
}

/// The wall clock's next whole minute, as an instant, so a clock showing
/// minutes changes then.
pub fn next_minute(now: Instant) -> Due {
    next_wall(now, wall_at(now), 60_000)
}

/// The wall clock's next whole second, for a clock showing seconds.
pub fn next_second(now: Instant) -> Due {
    next_wall(now, wall_at(now), 1000)
}

/// The wall clock as it was at `now`, which may have passed: a change
/// after it is still to be drawn.
pub fn wall_at(now: Instant) -> SystemTime {
    let since = Instant::now().saturating_duration_since(now);
    SystemTime::now().checked_sub(since).unwrap_or(SystemTime::UNIX_EPOCH)
}

/// When the wall clock at `wall` (read at `now`) next passes a whole
/// multiple of `every_ms`, a little after, so it reads the new value.
fn next_wall(now: Instant, wall: SystemTime, every_ms: u128) -> Due {
    let since_epoch = wall.duration_since(SystemTime::UNIX_EPOCH).map_or(0, |since| since.as_millis());
    let left = every_ms - since_epoch % every_ms;
    Due::Then(now + Duration::from_millis(u64::try_from(left).unwrap_or(0) + 2))
}

/// How frames are paced on a backend that draws for a screen: whether the
/// screen has been still for a while, and when to look at it again.
#[derive(Debug, Default)]
pub struct Pacing {
    /// Frames in a row that changed nothing.
    quiet: u32,
}

impl Pacing {
    /// Whether the screen has been still since the grace frames ran out.
    pub fn still(&self) -> bool {
        self.quiet > QUIET_FRAMES
    }

    /// Counts a pass: whether it `changed` the screen, whether something
    /// `asked` for it, and whether it was made for something `due` (which
    /// says when it changes next itself, so it starts no grace frames).
    pub fn passed(&mut self, changed: bool, asked: bool, due: bool) {
        self.quiet = match (changed, asked) {
            (true, false) if due => self.quiet,
            (true, false) => 0,
            (true, true) => QUIET_FRAMES - ASKED_FRAMES,
            (false, _) => self.quiet.saturating_add(1),
        };
    }

    /// How long until the screen is looked at again without being asked,
    /// and whether that is for something due rather than a grace frame
    /// (a screen's [`Retry`] counts as due: it starts no grace frames);
    /// `None` when nothing is to come.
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

/// One screen whose frames could not be drawn or queued: it is tried again
/// however still the screen is, sooner after the first failure and later
/// after more, and not before then, whatever other screens draw.
#[derive(Debug, Default)]
pub struct Retry {
    /// Failures in a row.
    failures: u32,
    /// When it may be tried again.
    due_at: Option<Instant>,
}

impl Retry {
    /// Counts a failure at `now`. Returns whether it is the first in a
    /// row, which is worth a warning: the ones after it are not.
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

    /// Whether it still waits to be tried again at `now`.
    pub fn waiting(&self, now: Instant) -> bool {
        self.due_at.is_some_and(|due_at| due_at > now)
    }

    /// When it is tried again, if it failed.
    pub fn due(&self) -> Due {
        Due::when(self.due_at)
    }
}

impl Tileception {
    /// When anything drawn on any screen next changes by itself. Things that
    /// keep a timer of their own that asks for a frame (an animated pointer,
    /// the wallpaper folder's rotation) are not counted here.
    pub fn next_due(&mut self, now: Instant) -> Due {
        let mut due = self.duck_due(now).min(self.session_due(now));
        if self.is_locked() {
            // A locked screen shows only the lock screen: no bar, strip,
            // wallpaper or view. Tileception's own lock screen draws the
            // notification popups it allows over it, each screen its own.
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

    /// What changes by itself apart from any one screen.
    fn session_due(&self, now: Instant) -> Due {
        if self.is_locked() {
            // Only the lock screen shows, with the volume and brightness card
            // and shake-to-find over it. An external locker draws itself and
            // asks for frames by committing; what stays open behind any lock
            // (an overlay's caret, a menu) is not drawn.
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

    /// What changes by itself on the screen in use: its bar, its strip of
    /// minimized windows, its wallpaper, its view and the notification cards
    /// it shows.
    fn screen_due(&mut self, now: Instant) -> Due {
        // A gesture holding the view partway asks for a frame as the fingers
        // move; while they rest nothing changes.
        // A split screen draws its other areas too: a camera still moving
        // there counts, whichever area has focus.
        let world_now = self.now();
        let moving = self.area_worlds().iter().any(|(_, world)| world.moves_by_itself(world_now));
        Due::every(moving)
            .min(self.bar_due(now))
            .min(self.strip_due(now))
            .min(self.wallpaper_due(now))
            .min(self.notifications_due(now))
    }

    /// Sends the frame callbacks of what `output` shows: its windows (also
    /// those of every area of a split screen; minimized windows are hidden
    /// and need not draw), its layer surfaces and the rest that waits on
    /// them. Call in the output's context.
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
        // Never sooner than the floor, also when it is overdue.
        assert_eq!(Due::Then(now).wait(now + Duration::from_secs(1)), Some(DUE_FLOOR));
        assert!(Due::until(now + Duration::from_millis(5), now) == Due::Every);
        assert_eq!(Due::until(now, now), Due::Never);
        assert_eq!(Due::ahead(now, now + Duration::from_millis(1)), Due::Never);
    }

    #[test]
    fn the_clock_is_due_at_its_next_minute() {
        let now = Instant::now();
        let wall = |millis: u64| SystemTime::UNIX_EPOCH + Duration::from_millis(millis);
        // 12:00:20.500 is followed by 12:01:00, just after.
        assert_eq!(
            next_wall(now, wall(12 * 3_600_000 + 20_500), 60_000),
            Due::Then(now + Duration::from_millis(39_500 + 2))
        );
        // On the minute, the next one.
        assert_eq!(next_wall(now, wall(60_000), 60_000), Due::Then(now + Duration::from_millis(60_002)));
        // Seconds: the rest of this one.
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
        // Still: nothing more unless something is due.
        assert_eq!(pacing.next(Due::Never, now), None);
        assert_eq!(pacing.next(Due::Every, now), Some((FRAME, true)));
        let minute = now + Duration::from_secs(60);
        assert_eq!(pacing.next(Due::Then(minute), now), Some((Duration::from_secs(60), true)));
        // A frame drawn for something due starts no grace frames.
        pacing.passed(true, false, true);
        assert!(pacing.still());
        // One that was asked for starts a few.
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
        // However long it keeps failing, it is tried again within a
        // second, and not sooner, whatever else draws.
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
