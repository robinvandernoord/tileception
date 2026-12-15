//! The agent's own seat: a pointer and keyboard of its own, so an agent can
//! work in one window while the person works in another (see `computer.rs`).
//!
//! It is a second `wl_seat`, named "agent", made the first time an agent
//! acts. Its input goes straight to the program under its pointer: never to
//! key bindings, the bar or the launcher, and it never moves the person's
//! pointer, focus or layout. Its keyboard focus follows its own clicks, and
//! the window it has counts as active, as the person's does.
//!
//! Programs that listen to one seat only do not get it: X11 programs (an
//! Xwayland serves one seat) and Chromium-based ones, which bind the first
//! seat they are offered. [`Reach::Not`] says so, and the caller decides.

use smithay::{
    backend::input::{Axis, AxisSource, ButtonState, KeyState},
    desktop::find_popup_root_surface,
    input::{
        Seat,
        keyboard::{FilterResult, Keycode},
        pointer::{AxisFrame, ButtonEvent, MotionEvent},
    },
    reexports::wayland_server::{Resource, protocol::wl_surface::WlSurface},
    utils::{Logical, Point, SERIAL_COUNTER},
    wayland::compositor::get_parent,
};
use tileception_core::WindowId;

use crate::{Tileception, inject::Inject};

/// The agent's seat and where its pointer is, in screen coordinates.
pub struct AgentSeat {
    pub seat: Seat<Tileception>,
    pub pointer: Point<f64, Logical>,
    /// The window its keyboard is in.
    pub focus: Option<WindowId>,
    /// The accent square drawn beside its pointer, the same element each frame.
    pub badge: smithay::backend::renderer::element::Id,
    /// Made when an agent first acted, not at login: programs that were
    /// already running do not know it.
    pub late: bool,
}

/// Whether an input can be given on the agent's seat.
#[derive(Debug, Clone, PartialEq)]
pub enum Reach {
    Done,
    /// Not given, and why.
    Not(String),
}

impl Tileception {
    /// The agent's seat, made on first use.
    fn computer_seat(&mut self) -> &mut AgentSeat {
        if self.computer.seat.is_none() {
            let mut seat = self.seat_state.new_wl_seat(&self.display_handle, "agent");
            let keyboard = &self.config.file.keyboard;
            let (model, layout, variant, options) = keyboard.names();
            let xkb = smithay::input::keyboard::XkbConfig {
                layout: &layout,
                variant: &variant,
                model: &model,
                options,
                ..Default::default()
            };
            if seat.add_keyboard(xkb, 400, 30).is_err() {
                let _ = seat.add_keyboard(Default::default(), 400, 30);
            }
            seat.add_pointer();
            tracing::info!("computer use: the agent's seat is ready");
            self.computer.seat = Some(AgentSeat {
                seat,
                pointer: (0.0, 0.0).into(),
                focus: None,
                badge: smithay::backend::renderer::element::Id::new(),
                late: !self.config.file.computer.seat,
            });
        }
        self.computer.seat.as_mut().expect("made above")
    }

    /// Makes the agent's seat now when `[computer] seat` asks for it, so
    /// programs started from now on take its input.
    pub(crate) fn computer_startup(&mut self) {
        if self.config.file.computer.seat {
            let _ = self.computer_seat();
        }
    }

    /// Whether `seat` is the agent's.
    pub(crate) fn is_computer_seat(&self, seat: &Seat<Self>) -> bool {
        self.computer.seat.as_ref().is_some_and(|agent| agent.seat == *seat)
    }

    /// The window the agent's keyboard is in.
    pub(crate) fn computer_focus(&self) -> Option<WindowId> {
        self.computer.seat.as_ref().and_then(|agent| agent.focus)
    }

    /// The agent's pointer, once it has a seat.
    pub(crate) fn computer_pointer(&self) -> Option<Point<f64, Logical>> {
        self.computer.seat.as_ref().map(|agent| agent.pointer)
    }

    /// The window a surface belongs to, through its subsurfaces and popups.
    pub(crate) fn window_of(&self, surface: &WlSurface) -> Option<WindowId> {
        let top = |surface: &WlSurface| {
            let mut root = surface.clone();
            while let Some(parent) = get_parent(&root) {
                root = parent;
            }
            root
        };
        let mut root = top(surface);
        if let Some(popup) = self.popups.find_popup(&root)
            && let Ok(parent) = find_popup_root_surface(&popup)
        {
            root = top(&parent);
        }
        self.window_id(&root)
    }

    /// Why the agent's seat cannot reach `surface`, if it cannot.
    fn computer_cannot_reach(&self, surface: &WlSurface) -> Option<String> {
        let agent = self.computer.seat.as_ref()?;
        let window = self.window_of(surface);
        let name = window.and_then(|window| self.windows.get(&window)).map(crate::state::app_id).unwrap_or_default();
        if window.and_then(|window| self.windows.get(&window)).is_some_and(|window| window.x11_surface().is_some()) {
            return Some(format!("{name} is an X11 program, which only listens to the person's mouse and keyboard"));
        }
        let client = self.display_handle.get_client(surface.id()).ok()?;
        let listens = agent.seat.get_pointer().is_some_and(|pointer| pointer.client_pointers(&client).next().is_some());
        (!listens).then(|| {
            let mut why = format!("{name} does not listen to the agent's pointer and keyboard");
            if agent.late {
                why.push_str(
                    ": it may have started before they existed, so restarting it may help \
                     (`[computer] seat = true` makes them at login)",
                );
            }
            why.push_str("; Chromium-based programs only listen to the person's");
            why
        })
    }

    /// Gives one input on the agent's seat.
    pub(crate) fn computer_input(&mut self, input: &Inject) -> Reach {
        let time = (self.now() * 1000.0) as u32;
        match input {
            Inject::Pointer(x_pos, y_pos) => {
                self.computer_motion((*x_pos, *y_pos).into(), time);
                Reach::Done
            }
            Inject::Click { position, button } => {
                if let Some((x_pos, y_pos)) = position {
                    self.computer_motion((*x_pos, *y_pos).into(), time);
                }
                if let Reach::Not(why) = self.computer_button(*button, true, time) {
                    return Reach::Not(why);
                }
                self.computer_button(*button, false, time + 1)
            }
            Inject::Button { button, pressed } => self.computer_button(*button, *pressed, time),
            Inject::Scroll(notches) => {
                let pos = self.computer_seat().pointer;
                if let Some((surface, _)) = self.surface_under(pos)
                    && let Some(why) = self.computer_cannot_reach(&surface)
                {
                    return Reach::Not(why);
                }
                let Some(pointer) = self.computer_seat().seat.get_pointer() else {
                    return Reach::Not("no pointer".into());
                };
                let frame = AxisFrame::new(time)
                    .source(AxisSource::Wheel)
                    .value(Axis::Vertical, notches * 15.0)
                    .v120(Axis::Vertical, (notches * 120.0) as i32);
                pointer.axis(self, frame);
                pointer.frame(self);
                Reach::Done
            }
            Inject::Key { combo, .. } => {
                let Some(keys) = crate::inject::Keys::new(&self.config.file.keyboard) else {
                    return Reach::Not("no keymap".into());
                };
                match keys.combo(combo) {
                    Ok(stroke) => self.computer_keys(&[stroke], time),
                    Err(error) => Reach::Not(error),
                }
            }
            Inject::Type(text) => {
                let Some(keys) = crate::inject::Keys::new(&self.config.file.keyboard) else {
                    return Reach::Not("no keymap".into());
                };
                match keys.typing(text) {
                    Ok(strokes) => self.computer_keys(&strokes, time),
                    Err(error) => Reach::Not(error),
                }
            }
            _ => Reach::Not("the agent's seat does not do that".into()),
        }
    }

    fn computer_motion(&mut self, pos: Point<f64, Logical>, time: u32) {
        let pointer = self.computer_seat().seat.get_pointer();
        self.computer_seat().pointer = pos;
        let Some(pointer) = pointer else { return };
        let grabbed = pointer.grab_start_data().and_then(|start| start.focus);
        let grab_scale = grabbed.map(|(surface, _)| self.pointer_scale_in_areas(&surface)).unwrap_or((1.0, 1.0));
        let motion = self.scaled_motion_of(Some(&pointer), pos, grab_scale);
        let event = MotionEvent { location: motion.location, serial: SERIAL_COUNTER.next_serial(), time };
        pointer.motion(self, motion.focus, &event);
        pointer.frame(self);
        self.schedule_render();
    }

    fn computer_button(&mut self, button: u32, pressed: bool, time: u32) -> Reach {
        let pos = self.computer_seat().pointer;
        let under = self.surface_under(pos);
        if pressed {
            let Some((surface, _)) = &under else {
                return Reach::Not(format!(
                    "nothing at {:.0},{:.0} takes the agent's clicks: Tileception's bar, launcher and panels are the person's",
                    pos.x, pos.y
                ));
            };
            if let Some(why) = self.computer_cannot_reach(surface) {
                return Reach::Not(why);
            }
            // Its keyboard goes to the window it clicks, as a person's does.
            if let Some(window) = self.window_of(surface) {
                self.computer_focus_window(window);
            }
        }
        let Some(pointer) = self.computer_seat().seat.get_pointer() else { return Reach::Not("no pointer".into()) };
        let state = if pressed { ButtonState::Pressed } else { ButtonState::Released };
        pointer.button(self, &ButtonEvent { button, state, serial: SERIAL_COUNTER.next_serial(), time });
        pointer.frame(self);
        Reach::Done
    }

    /// Gives the agent's keyboard to `window`.
    fn computer_focus_window(&mut self, window: WindowId) {
        if self.computer_focus() == Some(window) {
            return;
        }
        let Some(surface) =
            self.windows.get(&window).and_then(|placed| placed.toplevel().map(|top| top.wl_surface().clone()))
        else {
            return;
        };
        let Some(keyboard) = self.computer_seat().seat.get_keyboard() else { return };
        self.computer_seat().focus = Some(window);
        keyboard.set_focus(self, Some(crate::focus::KeyboardFocus::Wayland(surface)), SERIAL_COUNTER.next_serial());
        // The window it has counts as active.
        self.apply_layout();
    }

    /// Presses the keys of each stroke (held ones first) on the agent's
    /// keyboard, in the window it clicked last, or the one under its pointer.
    fn computer_keys(&mut self, strokes: &[(Vec<Keycode>, Keycode)], time: u32) -> Reach {
        if self.computer_seat().focus.is_none() {
            let pos = self.computer_seat().pointer;
            match self
                .surface_under(pos)
                .and_then(|(surface, _)| self.window_of(&surface).map(|window| (surface, window)))
            {
                Some((surface, window)) if self.computer_cannot_reach(&surface).is_none() => {
                    self.computer_focus_window(window)
                }
                _ => return Reach::Not("the agent's keyboard is in no window yet: click one first".into()),
            }
        }
        let focused = self.computer_focus().filter(|window| self.windows.contains_key(window));
        let Some(window) = focused else {
            self.computer_seat().focus = None;
            return Reach::Not("the window the agent was typing in is gone: click one first".into());
        };
        if let Some(surface) =
            self.windows.get(&window).and_then(|placed| placed.toplevel().map(|top| top.wl_surface().clone()))
            && let Some(why) = self.computer_cannot_reach(&surface)
        {
            return Reach::Not(why);
        }
        let Some(keyboard) = self.computer_seat().seat.get_keyboard() else { return Reach::Not("no keyboard".into()) };
        let mut time = time;
        for (held, key) in strokes {
            let mut press = |state: &mut Self, code: Keycode, key_state: KeyState| {
                time += 1;
                keyboard.input::<(), _>(state, code, key_state, SERIAL_COUNTER.next_serial(), time, |_, _, _| {
                    FilterResult::Forward
                });
            };
            for modifier in held {
                press(self, *modifier, KeyState::Pressed);
            }
            press(self, *key, KeyState::Pressed);
            press(self, *key, KeyState::Released);
            for modifier in held.iter().rev() {
                press(self, *modifier, KeyState::Released);
            }
        }
        Reach::Done
    }

    /// Lets go of the agent's keyboard focus when its window closes.
    pub(crate) fn computer_window_gone(&mut self, window: WindowId) {
        if self.computer_focus() != Some(window) {
            return;
        }
        let Some(agent) = self.computer.seat.as_mut() else { return };
        agent.focus = None;
        if let Some(keyboard) = agent.seat.get_keyboard() {
            keyboard.set_focus(self, None, SERIAL_COUNTER.next_serial());
        }
    }
}
