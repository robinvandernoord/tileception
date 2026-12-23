//! The touchscreen. A touch that starts on a program's window goes to that
//! program as touch (wl_touch), with every finger that joins it; one that
//! starts on Tileception's own interface (launcher, bar, panels, Overview,
//! gaps and tabs) acts as the left mouse button there.
//!
//! Tileception keeps a few gestures for itself: a swipe in from a screen edge
//! (`TouchEdgeTop` and the others in `[binds]`), three or more fingers that
//! land together (`TouchSwipe3Left`, `TouchPinch3In`, taken back from the
//! program they started on), and in Overview a two-finger pinch, which zooms
//! into the tile under it or leaves Overview.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use smithay::{
    backend::input::{ButtonState, TouchSlot},
    input::{
        pointer::ButtonEvent,
        touch::{DownEvent, MotionEvent, UpEvent},
    },
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{Logical, Point, SERIAL_COUNTER, Size, Transform},
};

use crate::{
    Tileception,
    gestures::{Edge, GestureKey, Motion},
    input::BTN_LEFT,
};

/// How close to a screen edge, in points, a touch must start to be an edge swipe.
const EDGE: f64 = 12.0;
/// How far a finger travels before an edge swipe or a swipe counts.
const EDGE_TRAVEL: f64 = 48.0;
const SWIPE_TRAVEL: f64 = 80.0;
/// How much fingers spread or close before a pinch counts.
const PINCH_IN: f64 = 0.7;
const PINCH_OUT: f64 = 1.4;
/// Fingers landing within this many milliseconds of the first form one gesture.
const TOGETHER_MS: u32 = 400;

/// Explicit device-name to connector mapping; no display matching heuristics.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TouchscreenConfig {
    pub output: String,
}

pub fn validate(touchscreens: &std::collections::BTreeMap<String, TouchscreenConfig>) -> Result<(), String> {
    for (name, touchscreen) in touchscreens {
        if name.trim().is_empty() || touchscreen.output.trim().is_empty() {
            return Err("[touchscreens] device names and output names must not be empty".into());
        }
    }
    Ok(())
}

/// What the fingers on the screen are doing.
#[derive(Debug, Default)]
pub struct Touch {
    pub(crate) devices: Vec<String>,
    mode: Option<Mode>,
    fingers: HashMap<TouchSlot, Finger>,
    /// When the first finger of this touch went down.
    first_down: u32,
}

#[derive(Debug, Clone, Copy)]
struct Finger {
    start: Point<f64, Logical>,
    now: Point<f64, Logical>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Mode {
    /// Passed on to programs.
    Client,
    /// This finger is the mouse; others are ignored until all are lifted.
    Pointer(TouchSlot),
    /// One finger that started on a screen edge, not yet sure to be a swipe.
    Edge(TouchSlot, Edge),
    /// Several fingers that Tileception took for a gesture.
    Gesture { count: usize, centre: Point<f64, Logical>, spread: f64 },
    /// Ignore touches until all fingers lift after a gesture runs or the
    /// finger controlling the pointer lifts.
    Done,
}

impl Touch {
    /// Returns true while a touch holds the left mouse button on Tileception's interface.
    pub(crate) fn presses(&self) -> bool {
        matches!(self.mode, Some(Mode::Pointer(_)))
    }

    /// Ends the pointer press if `slot` matches the finger that started it.
    /// Ignore the remaining fingers and any new touches until all fingers lift,
    /// even if a new touch reuses the same slot.
    fn end_press(&mut self, slot: TouchSlot) -> bool {
        let pressed = self.mode == Some(Mode::Pointer(slot));
        if pressed {
            self.mode = Some(Mode::Done);
        }
        pressed
    }
}

/// The middle of the fingers and their mean distance from it.
fn shape<'a>(points: impl Iterator<Item = &'a Point<f64, Logical>> + Clone) -> (Point<f64, Logical>, f64) {
    let count = points.clone().count().max(1) as f64;
    let sum = points.clone().fold(Point::<f64, Logical>::default(), |acc, point| acc + *point);
    let centre: Point<f64, Logical> = (sum.x / count, sum.y / count).into();
    let spread = points.map(|point| (point.x - centre.x).hypot(point.y - centre.y)).sum::<f64>() / count;
    (centre, spread)
}

impl Tileception {
    /// Maps normalized device coordinates into the output's displayed orientation.
    pub(crate) fn absolute_output_position(&self, position: Point<f64, Logical>) -> Point<f64, Logical> {
        let screen = self.output_rect();
        let transform = self.output.as_ref().map_or(Transform::Normal, |output| {
            if output.name() == "winit" { Transform::Normal } else { output.current_transform() }
        });
        map_absolute_position(position, (screen.w, screen.h).into(), transform) + Point::from((screen.x, screen.y))
    }

    /// Where a touch starting here goes: a program's surface, or None when
    /// Tileception's own interface takes it.
    fn touch_target(&self, pos: Point<f64, Logical>) -> Option<(WlSurface, Point<f64, Logical>)> {
        if self.draws_lock_screen() {
            return None;
        }
        if self.is_locked() {
            return self.lock_surface_under(pos);
        }
        let point = tileception_core::Point::new(pos.x, pos.y);
        let now = self.now();
        let ours = (self.launcher.open && self.launcher_takes(point))
            || self.power_menu.is_some()
            || self.doctor_contains(point)
            || self.notifications_contain(point)
            || self.bar_takes(point)
            || self.strip_takes(point)
            || self.world.in_overview()
            || self.selection.anchor.is_some()
            || self.move_drag.is_some()
            || self.gap_drag.is_some()
            || self.resize_drag.is_some()
            || self.gap_at(pos).is_some()
            || self.tab_at(point, now).is_some();
        if ours { None } else { self.surface_under(pos) }
    }

    /// The screen edge a touch starts on, if it may be an edge swipe.
    fn touch_edge(&self, pos: Point<f64, Logical>) -> Option<Edge> {
        if self.is_locked() || self.power_menu.is_some() {
            return None;
        }
        let screen = self.output_rect();
        [
            (pos.y - screen.y, Edge::Top),
            (screen.bottom() - pos.y, Edge::Bottom),
            (pos.x - screen.x, Edge::Left),
            (screen.right() - pos.x, Edge::Right),
        ]
        .into_iter()
        .filter(|(distance, _)| *distance < EDGE)
        .min_by(|first, second| first.0.total_cmp(&second.0))
        .map(|(_, edge)| edge)
    }

    pub(crate) fn touch_down(&mut self, slot: TouchSlot, pos: Point<f64, Logical>, time: u32) {
        self.tap_armed = None;
        self.touch.fingers.insert(slot, Finger { start: pos, now: pos });
        let Some(mode) = self.touch.mode else {
            self.touch.first_down = time;
            // Touching another area of a split screen activates it, as a click does.
            if !self.is_locked() && self.power_menu.is_none() && !self.launcher.open {
                self.activate_area_at(pos);
            }
            match self.touch_edge(pos) {
                Some(edge) => self.touch.mode = Some(Mode::Edge(slot, edge)),
                None => self.touch_start(slot, pos, time),
            }
            return;
        };
        let together = time.wrapping_sub(self.touch.first_down) <= TOGETHER_MS;
        let count = self.touch.fingers.len();
        match mode {
            Mode::Edge(first, _) => {
                // A second finger: not an edge swipe after all.
                self.touch_unedge(first, time);
                self.touch_down_more(slot, pos, time);
            }
            Mode::Client if together && count >= 3 && !self.is_locked() => {
                let touch = self.seat.get_touch().expect("seat has touch");
                touch.cancel(self);
                self.touch_take(count);
            }
            Mode::Pointer(_) if together && (count >= 3 || self.world.in_overview()) && !self.is_locked() => {
                self.cancel_touch_press(time);
                self.touch_take(count);
            }
            Mode::Gesture { .. } => self.touch_take(count),
            _ => self.touch_down_more(slot, pos, time),
        }
    }

    /// The first finger, as a program's touch or as the mouse.
    fn touch_start(&mut self, slot: TouchSlot, pos: Point<f64, Logical>, time: u32) {
        if self.touch_target(pos).is_some() {
            self.touch.mode = Some(Mode::Client);
            self.touch_focus(pos);
            self.touch_down_more(slot, pos, time);
        } else {
            self.touch.mode = Some(Mode::Pointer(slot));
            self.on_motion(pos, time);
            self.on_button(BTN_LEFT, ButtonState::Pressed, time);
        }
    }

    /// Another finger joining a touch that is not a gesture.
    fn touch_down_more(&mut self, slot: TouchSlot, pos: Point<f64, Logical>, time: u32) {
        if self.touch.mode == Some(Mode::Client) {
            let focus = self.touch_target(pos);
            let touch = self.seat.get_touch().expect("seat has touch");
            touch.down(self, focus, &DownEvent { slot, location: pos, serial: SERIAL_COUNTER.next_serial(), time });
        }
    }

    /// An edge touch that turned out not to be a swipe: starts it where it
    /// went down and catches up with where it is now.
    fn touch_unedge(&mut self, slot: TouchSlot, time: u32) {
        let Some(finger) = self.touch.fingers.get(&slot).copied() else { return };
        self.touch_start(slot, finger.start, time);
        if finger.now != finger.start {
            self.touch_motion_to(slot, finger.now, time);
        }
    }

    /// Takes the fingers on the screen for a gesture, from where they are.
    fn touch_take(&mut self, count: usize) {
        let (centre, spread) = shape(self.touch.fingers.values().map(|touching| &touching.now));
        self.touch.mode = Some(Mode::Gesture { count, centre, spread });
    }

    /// Undoes what a pressed mouse button started, without the click.
    fn cancel_touch_press(&mut self, time: u32) {
        self.pending_press = None;
        if self.selection.anchor.take().is_some() {
            self.selection.windows = std::mem::take(&mut self.selection.additive);
        }
        self.gap_drag = None;
        self.resize_drag = None;
        self.move_drag = None;
        let pointer = self.seat.get_pointer().expect("seat has a pointer");
        if pointer.is_grabbed() {
            let event = ButtonEvent {
                button: BTN_LEFT,
                state: ButtonState::Released,
                serial: SERIAL_COUNTER.next_serial(),
                time,
            };
            pointer.button(self, &event);
            pointer.frame(self);
        }
        self.apply_layout();
    }

    /// Focuses the window a touch lands on, as a click would.
    fn touch_focus(&mut self, pos: Point<f64, Logical>) {
        if self.is_locked() {
            return;
        }
        let now = self.now();
        let point = tileception_core::Point::new(pos.x, pos.y);
        self.selection.windows.clear();
        if self.world.is_animating(now) {
            self.world.finish_animation();
        }
        let under = self
            .drawn_windows(now)
            .into_iter()
            .find(|drawn| drawn.content.contains(point))
            .map(|drawn| drawn.window_id);
        if let Some(window_id) = under.filter(|window_id| self.world.focus() != Some(*window_id)) {
            self.world.focus_window(window_id, now);
            self.apply_layout();
        }
    }

    pub(crate) fn touch_motion(&mut self, slot: TouchSlot, pos: Point<f64, Logical>, time: u32) {
        let Some(finger) = self.touch.fingers.get_mut(&slot) else { return };
        finger.now = pos;
        let finger = *finger;
        match self.touch.mode {
            Some(Mode::Edge(first, edge)) if first == slot => {
                let delta = finger.now - finger.start;
                let (inward, along) = match edge {
                    Edge::Top => (delta.y, delta.x),
                    Edge::Bottom => (-delta.y, delta.x),
                    Edge::Left => (delta.x, delta.y),
                    Edge::Right => (-delta.x, delta.y),
                };
                if inward >= EDGE_TRAVEL && inward > along.abs() {
                    self.touch.mode = Some(Mode::Done);
                    let mods = self.gesture_mods();
                    self.run_gesture_key(GestureKey::Edge(edge), mods);
                } else if along.abs() >= EDGE_TRAVEL || inward < -EDGE {
                    self.touch_unedge(slot, time);
                }
            }
            Some(Mode::Gesture { count, centre, spread }) => {
                let (now, spread_now) = shape(self.touch.fingers.values().map(|touching| &touching.now));
                let ratio = if spread > 1.0 { spread_now / spread } else { 1.0 };
                let travel = now - centre;
                let motion = if ratio <= PINCH_IN {
                    Some(Motion::In)
                } else if ratio >= PINCH_OUT {
                    Some(Motion::Out)
                } else if travel.x.hypot(travel.y) >= SWIPE_TRAVEL {
                    Some(match (travel.x.abs() > travel.y.abs(), travel.x > 0.0, travel.y > 0.0) {
                        (true, true, _) => Motion::Right,
                        (true, false, _) => Motion::Left,
                        (false, _, true) => Motion::Down,
                        (false, _, false) => Motion::Up,
                    })
                } else {
                    None
                };
                if let Some(motion) = motion {
                    self.touch.mode = Some(Mode::Done);
                    self.run_touch_gesture(count, motion, now);
                }
            }
            _ => self.touch_motion_to(slot, pos, time),
        }
    }

    fn touch_motion_to(&mut self, slot: TouchSlot, pos: Point<f64, Logical>, time: u32) {
        match self.touch.mode {
            Some(Mode::Client) => {
                let touch = self.seat.get_touch().expect("seat has touch");
                // The grab keeps each finger on the surface it went down on.
                touch.motion(self, None, &MotionEvent { slot, location: pos, time });
            }
            Some(Mode::Pointer(first)) if first == slot => self.on_motion(pos, time),
            _ => {}
        }
    }

    /// A gesture of several fingers, around `centre`.
    fn run_touch_gesture(&mut self, count: usize, motion: Motion, centre: Point<f64, Logical>) {
        // Commands such as `step-in pointer` aim where the fingers are.
        self.pointer = centre;
        if self.world.in_overview() && count == 2 {
            let now = self.now();
            match motion {
                Motion::Out => self.world.click_in_overview(tileception_core::Point::new(centre.x, centre.y), now),
                Motion::In => self.world.exit_overview(now),
                _ => return,
            }
            self.apply_layout();
            return;
        }
        let mods = self.gesture_mods();
        self.run_gesture_key(GestureKey::Touch(count.min(5) as u32, motion), mods);
    }

    pub(crate) fn touch_up(&mut self, slot: TouchSlot, time: u32) {
        match self.touch.mode {
            Some(Mode::Edge(first, _)) if first == slot => {
                // A tap on the edge, such as on the bar.
                self.touch_unedge(slot, time);
                self.touch_frame();
                self.touch_lift(slot, time);
            }
            // A finger lifted before the gesture counted: the rest would
            // move its middle, so it ends here.
            Some(Mode::Gesture { .. }) => self.touch.mode = Some(Mode::Done),
            _ => self.touch_lift(slot, time),
        }
        self.touch.fingers.remove(&slot);
        if self.touch.fingers.is_empty() {
            self.touch.mode = None;
        }
    }

    fn touch_lift(&mut self, slot: TouchSlot, time: u32) {
        match self.touch.mode {
            Some(Mode::Client) => {
                let touch = self.seat.get_touch().expect("seat has touch");
                touch.up(self, &UpEvent { slot, serial: SERIAL_COUNTER.next_serial(), time });
            }
            _ => {
                if self.touch.end_press(slot) {
                    self.on_button(BTN_LEFT, ButtonState::Released, time);
                }
            }
        }
    }

    pub(crate) fn touch_frame(&mut self) {
        if self.touch.mode == Some(Mode::Client) {
            let touch = self.seat.get_touch().expect("seat has touch");
            touch.frame(self);
        }
    }

    pub(crate) fn touch_cancel(&mut self, time: u32) {
        match self.touch.mode.take() {
            Some(Mode::Client) => {
                let touch = self.seat.get_touch().expect("seat has touch");
                touch.cancel(self);
            }
            Some(Mode::Pointer(_)) => self.cancel_touch_press(time),
            _ => {}
        }
        self.touch.fingers.clear();
    }

    /// Fingers that go down at `from`, move in steps to `destination` and lift, all in
    /// one frame per step. For scripted tests.
    fn inject_fingers(&mut self, from: &[(f64, f64)], destination: &[(f64, f64)], time: u32) {
        const STEPS: u32 = 8;
        let screen = self.output_rect();
        let clamp = |(x_pos, y_pos): (f64, f64)| -> Point<f64, Logical> {
            (x_pos.clamp(screen.x, screen.right() - 1.0), y_pos.clamp(screen.y, screen.bottom() - 1.0)).into()
        };
        let slot = |index: usize| TouchSlot::from(Some(index as u32));
        for (index, point) in from.iter().enumerate() {
            self.touch_down(slot(index), clamp(*point), time + index as u32);
        }
        self.touch_frame();
        if from != destination {
            for step in 1..=STEPS {
                let progress = f64::from(step) / f64::from(STEPS);
                for (index, (start, end)) in from.iter().zip(destination).enumerate() {
                    let position = (start.0 + (end.0 - start.0) * progress, start.1 + (end.1 - start.1) * progress);
                    self.touch_motion(slot(index), clamp(position), time + 10 + step);
                }
                self.touch_frame();
            }
        }
        for index in 0..from.len() {
            self.touch_up(slot(index), time + 20 + STEPS);
        }
        self.touch_frame();
    }

    /// One finger: a tap, or a drag to a second point.
    pub(crate) fn inject_touch(&mut self, from: (f64, f64), destination: (f64, f64), time: u32) {
        self.inject_fingers(&[from], &[destination], time);
    }

    /// A touchscreen gesture around the pointer, or in from an edge.
    pub(crate) fn inject_touch_gesture(&mut self, gesture: GestureKey, time: u32) {
        let screen = self.output_rect();
        let centre = (self.pointer.x, self.pointer.y);
        match gesture {
            GestureKey::Edge(edge) => {
                let (from, destination) = match edge {
                    Edge::Top => ((centre.0, screen.y + 2.0), (centre.0, screen.y + 150.0)),
                    Edge::Bottom => ((centre.0, screen.bottom() - 2.0), (centre.0, screen.bottom() - 150.0)),
                    Edge::Left => ((screen.x + 2.0, centre.1), (screen.x + 150.0, centre.1)),
                    Edge::Right => ((screen.right() - 2.0, centre.1), (screen.right() - 150.0, centre.1)),
                };
                self.inject_fingers(&[from], &[destination], time);
            }
            GestureKey::Touch(count, motion) | GestureKey::Pad(count, motion) => {
                let around = |radius: f64, (offset_x, offset_y): (f64, f64)| -> Vec<(f64, f64)> {
                    (0..count)
                        .map(|index| {
                            let angle = std::f64::consts::TAU * f64::from(index) / f64::from(count);
                            (centre.0 + offset_x + radius * angle.cos(), centre.1 + offset_y + radius * angle.sin())
                        })
                        .collect()
                };
                let (from, destination) = match motion {
                    Motion::In => (around(150.0, (0.0, 0.0)), around(60.0, (0.0, 0.0))),
                    Motion::Out => (around(60.0, (0.0, 0.0)), around(150.0, (0.0, 0.0))),
                    Motion::Left => (around(60.0, (0.0, 0.0)), around(60.0, (-160.0, 0.0))),
                    Motion::Right => (around(60.0, (0.0, 0.0)), around(60.0, (160.0, 0.0))),
                    Motion::Up => (around(60.0, (0.0, 0.0)), around(60.0, (0.0, -160.0))),
                    Motion::Down => (around(60.0, (0.0, 0.0)), around(60.0, (0.0, 160.0))),
                };
                self.inject_fingers(&from, &destination, time);
            }
        }
    }
}

/// Device coordinates describe the untransformed panel; the result is output-local.
pub(crate) fn map_absolute_position(
    position: Point<f64, Logical>,
    displayed_size: Size<f64, Logical>,
    transform: Transform,
) -> Point<f64, Logical> {
    let panel_size = transform.transform_size(displayed_size);
    transform.transform_point_in((position.x * panel_size.w, position.y * panel_size.h).into(), &panel_size)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_press_ends_with_its_own_finger() {
        let [first, second] = [0, 1].map(|slot| TouchSlot::from(Some(slot)));
        let mut touch = Touch { mode: Some(Mode::Pointer(first)), ..Touch::default() };
        assert!(!touch.end_press(second));
        assert!(touch.presses());
        // The second finger is still down.
        assert!(touch.end_press(first));
        assert!(!touch.presses());
        // A new touch in the first slot stays ignored.
        assert!(!touch.end_press(first));
        assert_eq!(touch.mode, Some(Mode::Done));
    }

    #[test]
    fn absolute_position_follows_all_output_transforms() {
        for (transform, expected) in [
            (Transform::Normal, (50.0, 60.0)),
            (Transform::_90, (80.0, 25.0)),
            (Transform::_180, (150.0, 40.0)),
            (Transform::_270, (120.0, 75.0)),
            (Transform::Flipped, (150.0, 60.0)),
            (Transform::Flipped90, (120.0, 25.0)),
            (Transform::Flipped180, (50.0, 40.0)),
            (Transform::Flipped270, (80.0, 75.0)),
        ] {
            let actual = map_absolute_position((0.25, 0.6).into(), (200.0, 100.0).into(), transform);
            assert_eq!(actual, expected.into(), "{transform:?}");
            for corner in [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)] {
                let mapped = map_absolute_position(corner.into(), (200.0, 100.0).into(), transform);
                assert!((0.0..=200.0).contains(&mapped.x), "{transform:?}: {mapped:?}");
                assert!((0.0..=100.0).contains(&mapped.y), "{transform:?}: {mapped:?}");
            }
        }
    }
}
