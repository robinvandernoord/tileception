//! The touchscreen. A touch that starts on a program's window goes to that
//! program as touch (wl_touch), with every finger that joins it; one that
//! starts on Tileception's own interface (launcher, bar, panels, Overview,
//! gaps and tabs) acts as the left mouse button there.
//!
//! Some programs, mostly terminals, turn the first touch into a mouse press
//! and cannot scroll by touch. For these programs (see [`TOUCH_SCROLL_APPS`]
//! and `touch_scroll` in `[[rules]]`), pass through one finger and use two
//! fingers to scroll as on a touchpad.
//!
//! Tileception keeps a few gestures for itself: a swipe in from a screen edge
//! (`TouchEdgeTop` and the others in `[binds]`), three or more fingers that
//! land together (`TouchSwipe3Left`, `TouchPinch3In`, taken back from the
//! program they started on), and in Overview a two-finger pinch, which zooms
//! into the tile under it or leaves Overview.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use smithay::{
    backend::input::{AxisSource, ButtonState, TouchSlot},
    input::{
        pointer::ButtonEvent,
        touch::{DownEvent, MotionEvent, UpEvent},
    },
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{Logical, Point, SERIAL_COUNTER, Size, Transform},
};

use tileception_core::WindowId;

use crate::{
    Tileception,
    gestures::{Edge, GestureKey, Motion},
    input::{AxisInput, BTN_LEFT},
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
/// Minimum travel of the midpoint between two fingers to start scrolling.
/// Shorter movements count as taps.
const SCROLL_TRAVEL: f64 = 8.0;

/// Converts finger travel to the scroll units each program uses so the content
/// follows the fingers.
#[derive(Debug, Clone, Copy, PartialEq)]
enum ScrollSpeed {
    /// VTE for GTK 3 moves a tenth of its rows for every 10 units, so a unit
    /// is a hundredth of the window's height.
    Rows,
    /// GTK 4's scrolled window moves 2.5 pixels a unit
    /// (`MAGIC_SCROLL_FACTOR`), whatever its height.
    Pixels,
}

/// App IDs and X11 classes of VTE terminals that select text on touch and need
/// Tileception to scroll. Ghostty, foot and Alacritty scroll by touch on their
/// own. A `touch_scroll` window rule overrides this list.
const TOUCH_SCROLL_APPS: [(&str, ScrollSpeed); 10] = [
    // GNOME Terminal: on Wayland, as X11 class, and its application's name.
    ("gnome-terminal-server", ScrollSpeed::Rows),
    ("gnome-terminal", ScrollSpeed::Rows),
    ("org.gnome.Terminal", ScrollSpeed::Rows),
    ("org.gnome.Ptyxis", ScrollSpeed::Pixels),
    ("org.gnome.Console", ScrollSpeed::Pixels),
    // Tilix, whose releases differ in the name they give.
    ("tilix", ScrollSpeed::Rows),
    ("com.gexperts.Tilix", ScrollSpeed::Rows),
    ("xfce4-terminal", ScrollSpeed::Rows),
    ("terminator", ScrollSpeed::Rows),
    ("lxterminal", ScrollSpeed::Rows),
];

/// Returns the scroll speed for a listed program.
fn known_scroll_speed(app_id: &str) -> Option<ScrollSpeed> {
    TOUCH_SCROLL_APPS.iter().find(|(known, _)| known.eq_ignore_ascii_case(app_id)).map(|(_, speed)| *speed)
}

/// Returns the scroll units per point of finger travel for a window of `height`.
fn scroll_factor(speed: ScrollSpeed, height: f64) -> f64 {
    match speed {
        ScrollSpeed::Rows => (100.0 / height.max(1.0)).min(1.0),
        ScrollSpeed::Pixels => 0.4,
    }
}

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
    /// Two fingers on a window that Tileception scrolls.
    Scroll(Scroll),
    /// A gesture ran; ignore the fingers until all are lifted.
    Done,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Scroll {
    window: WindowId,
    speed: ScrollSpeed,
    /// First finger, passed to the program until scrolling starts.
    first: TouchSlot,
    /// Second finger, which Tileception handles internally.
    second: TouchSlot,
    /// Last recorded midpoint between the fingers.
    centre: Point<f64, Logical>,
    /// Last position sent to the program for the first finger. Delay sending
    /// further motion while the gesture could still become a scroll.
    seen: Point<f64, Logical>,
    /// Where the pointer is while they scroll; `None` before they do.
    aim: Option<Point<f64, Logical>>,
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
                self.touch_join(slot, pos, time);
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
            Mode::Scroll(scroll) => {
                if together && count >= 3 && !self.is_locked() {
                    self.touch_scroll_cancel(scroll, time);
                    self.touch_take(count);
                }
            }
            Mode::Gesture { .. } => self.touch_take(count),
            _ => self.touch_join(slot, pos, time),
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

    /// Starts two-finger scrolling in windows that need it. Otherwise forwards
    /// the touch to the program.
    fn touch_join(&mut self, slot: TouchSlot, pos: Point<f64, Logical>, time: u32) {
        let scroll = if self.touch.mode == Some(Mode::Client) { self.touch_scroll_joined(slot, pos) } else { None };
        match scroll {
            Some(scroll) => self.touch.mode = Some(Mode::Scroll(scroll)),
            None => self.touch_down_more(slot, pos, time),
        }
    }

    /// Passes a finger on to the program.
    fn touch_down_more(&mut self, slot: TouchSlot, pos: Point<f64, Logical>, time: u32) {
        if self.touch.mode == Some(Mode::Client) {
            let focus = self.touch_target(pos);
            let touch = self.seat.get_touch().expect("seat has touch");
            let serial = SERIAL_COUNTER.next_serial();
            self.user_touched(slot, serial, focus.as_ref().map(|(surface, _)| surface));
            touch.down(self, focus, &DownEvent { slot, location: pos, serial, time });
        }
    }

    /// Returns the application window that receives a touch at `pos`.
    fn touch_window(&self, pos: Point<f64, Logical>) -> Option<WindowId> {
        self.window_of_surface(&self.touch_target(pos)?.0)
    }

    /// Returns the scroll speed from the window rule or the list of programs
    /// that need two-finger scrolling.
    fn touch_scroll_speed(&self, window_id: WindowId) -> Option<ScrollSpeed> {
        let window = self.windows.get(&window_id)?;
        let app_id = crate::state::app_id(window);
        let title = crate::state::window_title(window);
        let known = known_scroll_speed(&app_id);
        match crate::rules::decide(&self.config.file.rules, &app_id, &title).touch_scroll {
            Some(false) => None,
            // Use a speed between the known values for an unlisted program.
            Some(true) => Some(known.unwrap_or(ScrollSpeed::Pixels)),
            None => known,
        }
    }

    /// Returns the initial scroll state if a touch at `pos` is the second
    /// finger on a window that needs two-finger scrolling.
    fn touch_scroll_joined(&self, second: TouchSlot, pos: Point<f64, Logical>) -> Option<Scroll> {
        let mut others = self.touch.fingers.iter().filter(|(slot, _)| **slot != second);
        let (Some((first, finger)), None) = (others.next(), others.next()) else { return None };
        // Use the window that received the first touch even if another window
        // is now under that finger.
        let start = self.seat.get_touch()?.grab_start_data()?;
        let window = self.window_of_surface(&start.focus?.0)?;
        if self.touch_window(pos) != Some(window) {
            return None;
        }
        let speed = self.touch_scroll_speed(window)?;
        let (centre, _) = shape([finger.now, pos].iter());
        Some(Scroll { window, speed, first: *first, second, centre, seen: finger.now, aim: None })
    }

    /// Scrolls the window by how far the middle of the two fingers moved.
    fn touch_scroll_motion(&mut self, mut scroll: Scroll, time: u32) {
        let fingers = &self.touch.fingers;
        let (Some(first), Some(second)) = (fingers.get(&scroll.first), fingers.get(&scroll.second)) else { return };
        let (centre, _) = shape([first.now, second.now].iter());
        let first_start = first.start;
        let delta = centre - scroll.centre;
        let starting = scroll.aim.is_none();
        if starting && delta.x.hypot(delta.y) < SCROLL_TRAVEL {
            return;
        }
        if starting {
            // Send a release to end the emulated mouse press. Cancelling leaves the
            // button pressed in some programs.
            self.touch_send_up(scroll.first, time);
            // The middle may be over something else, such as a floating window.
            let aim = Some(scroll.centre).filter(|middle| self.touch_window(*middle) == Some(scroll.window));
            let aim = aim.unwrap_or(first_start);
            scroll.aim = Some(aim);
            self.touch_scroll_aim(aim, time);
        }
        scroll.centre = centre;
        if !self.touch_scroll_reaches(&scroll) {
            // Something opened over the window, or the mouse is in use elsewhere.
            self.touch.mode = Some(Mode::Done);
            return;
        }
        self.touch.mode = Some(Mode::Scroll(scroll));
        let height = self.windows.get(&scroll.window).map_or(1.0, |window| f64::from(window.geometry().size.h));
        let factor = scroll_factor(scroll.speed, height);
        // The content follows the fingers, so it scrolls the other way.
        let amount = |moved: f64| (moved != 0.0).then_some(-moved * factor);
        self.touch_scroll_send(amount(delta.x), amount(delta.y), time);
    }

    /// Moves the pointer to the scroll target unless a mouse button is held.
    /// Moving it then would move an application or Tileception drag.
    fn touch_scroll_aim(&mut self, aim: Point<f64, Logical>, time: u32) {
        if !self.buttons_held.is_empty() {
            return;
        }
        let pointer = self.seat.get_pointer().expect("seat has a pointer");
        if let Some(start) = pointer.grab_start_data() {
            if start.focus.is_some() {
                return;
            }
            // Pressed on no program, such as by a tap on the empty desktop
            // that opened the launcher: the pointer would stay on nothing.
            let (state, serial) = (ButtonState::Released, SERIAL_COUNTER.next_serial());
            pointer.button(self, &ButtonEvent { button: start.button, state, serial, time });
            pointer.frame(self);
        }
        self.on_motion(aim, time);
    }

    /// Returns whether scrolling still reaches the original window.
    fn touch_scroll_reaches(&self, scroll: &Scroll) -> bool {
        let covered = self.shot.is_some()
            || self.colour_pick.is_some()
            || self.password_prompt.is_some()
            || self.feedback.is_some();
        let pointer = self.seat.get_pointer().expect("seat has a pointer");
        !covered
            && self.buttons_held.is_empty()
            && !pointer.is_grabbed()
            && scroll.aim.is_some_and(|aim| self.touch_window(aim) == Some(scroll.window))
            && pointer.current_focus().and_then(|focus| self.window_of_surface(&focus)) == Some(scroll.window)
    }

    /// Withdraws the touches when Tileception takes over, such as when a third
    /// finger starts a gesture. Cancel any touch the client still has because
    /// releasing it could click the control under the finger.
    fn touch_scroll_cancel(&mut self, scroll: Scroll, time: u32) {
        if scroll.aim.is_none() {
            let touch = self.seat.get_touch().expect("seat has touch");
            // Resend the current position. Smithay only cancels a touch with an
            // event since the previous frame.
            touch.motion(self, None, &MotionEvent { slot: scroll.first, location: scroll.seen, time });
            touch.cancel(self);
        } else {
            self.touch_scroll_end(scroll, time);
        }
    }

    /// Sends the delayed first-finger movement after ruling out scrolling.
    fn touch_scroll_catch_up(&mut self, scroll: &Scroll, time: u32) {
        let Some(finger) = self.touch.fingers.get(&scroll.first).copied() else { return };
        if finger.now != scroll.seen {
            let touch = self.seat.get_touch().expect("seat has touch");
            touch.motion(self, None, &MotionEvent { slot: scroll.first, location: finger.now, time });
            touch.frame(self);
        }
    }

    /// Ends the scroll when either finger lifts. The program can continue
    /// scrolling if it supports kinetic scrolling.
    fn touch_scroll_end(&mut self, scroll: Scroll, time: u32) {
        if scroll.aim.is_none() {
            self.touch_scroll_catch_up(&scroll, time);
            self.touch_send_up(scroll.first, time);
        } else if self.touch_scroll_reaches(&scroll) {
            self.touch_scroll_send(Some(0.0), Some(0.0), time);
        }
    }

    fn touch_scroll_send(&mut self, horizontal: Option<f64>, vertical: Option<f64>, time: u32) {
        self.deliver_axis(&AxisInput {
            source: AxisSource::Finger,
            time,
            horizontal,
            vertical,
            horizontal_v120: None,
            vertical_v120: None,
        });
    }

    /// Sends a release for a touch the program received.
    fn touch_send_up(&mut self, slot: TouchSlot, time: u32) {
        let touch = self.seat.get_touch().expect("seat has touch");
        let serial = SERIAL_COUNTER.next_serial();
        self.user_lifted(slot, serial);
        touch.up(self, &UpEvent { slot, serial, time });
        touch.frame(self);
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
        self.buttons_held.remove(&BTN_LEFT);
        if self.selection.anchor.take().is_some() {
            self.selection.windows = std::mem::take(&mut self.selection.additive);
        }
        self.outputs.boundary_drag = None;
        self.gap_drag = None;
        self.resize_drag = None;
        self.move_drag = None;
        // A slider stays where it was dragged to; a held block goes back.
        self.panel.reorder = None;
        self.controls_release();
        self.panel_release();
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
            Some(Mode::Scroll(scroll)) if [scroll.first, scroll.second].contains(&slot) => {
                self.touch_scroll_motion(scroll, time);
            }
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
            // The second finger lifted before scrolling. Resume the first touch.
            Some(Mode::Scroll(scroll)) if scroll.aim.is_none() && scroll.second == slot => {
                self.touch_scroll_catch_up(&scroll, time);
                self.touch.mode = Some(Mode::Client);
            }
            Some(Mode::Scroll(scroll)) if [scroll.first, scroll.second].contains(&slot) => {
                self.touch_scroll_end(scroll, time);
                self.touch.mode = Some(Mode::Done);
            }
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
                let serial = SERIAL_COUNTER.next_serial();
                self.user_lifted(slot, serial);
                touch.up(self, &UpEvent { slot, serial, time });
            }
            Some(Mode::Pointer(first)) if first == slot => self.on_button(BTN_LEFT, ButtonState::Released, time),
            _ => {}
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
            Some(Mode::Scroll(scroll)) => self.touch_scroll_cancel(scroll, time),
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

    /// One of several fingers, in a frame of its own as a browser sends them.
    pub(crate) fn inject_finger(&mut self, finger: u32, down: bool, position: Option<(f64, f64)>, time: u32) {
        let slot = TouchSlot::from(Some(finger));
        match position {
            Some(position) if down => self.touch_down(slot, position.into(), time),
            Some(position) => self.touch_motion(slot, position.into(), time),
            None => self.touch_up(slot, time),
        }
        self.touch_frame();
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

    #[test]
    fn listed_terminals_are_known_by_any_case() {
        assert_eq!(known_scroll_speed("org.gnome.Console"), Some(ScrollSpeed::Pixels));
        assert_eq!(known_scroll_speed("Xfce4-terminal"), Some(ScrollSpeed::Rows));
        for unlisted in ["", "foot", "com.mitchellh.ghostty", "firefox", "org.gnome.Console.Devel"] {
            assert_eq!(known_scroll_speed(unlisted), None, "{unlisted}");
        }
    }

    #[test]
    fn rows_scroll_less_in_taller_windows() {
        // What a program makes of one point of travel is one point again.
        assert_eq!(scroll_factor(ScrollSpeed::Rows, 800.0) * 800.0 / 100.0, 1.0);
        assert_eq!(scroll_factor(ScrollSpeed::Rows, 0.0), 1.0);
        assert_eq!(scroll_factor(ScrollSpeed::Pixels, 800.0) * 2.5, 1.0);
    }
}

/// Checks touch events received by a real client over the compositor socket.
#[cfg(test)]
#[path = "touch_client_tests.rs"]
#[allow(clippy::unwrap_used, reason = "test setup and assertions should fail immediately on unexpected errors")]
pub(crate) mod client_tests;
