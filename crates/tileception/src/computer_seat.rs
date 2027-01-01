//! The agent's own seat: a pointer and keyboard of its own, so an agent can
//! work in one window while the person works in another (see `computer.rs`).
//!
//! It is a second `wl_seat`, named "agent", created on first use (or at login
//! with `[computer] seat = true`). Its input goes straight to the program
//! under its pointer without moving the person's pointer, focus or layout;
//! its focused window also counts as active.
//!
//! Tileception's own panels, bar and key bindings do not take this seat, nor
//! do X11 programs (an Xwayland serves one seat) and Chromium-based ones
//! (they bind the first seat offered). Those get the person's seat instead
//! ([`Reach::Shared`]), with the person's pointer put back after a click.
//! What would end the session is refused ([`Reach::Not`]).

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
    /// Its arrow, a picture of its own: drawn from the person's, two pointers
    /// would be one element, and what changed on screen would be miscounted,
    /// leaving stale pointers behind. With the scale it was made for.
    pub arrow: Option<(u64, smithay::backend::renderer::element::memory::MemoryRenderBuffer, Point<i32, Logical>)>,
    /// Made when an agent first acted, not at login: programs that were
    /// already running do not know it.
    pub late: bool,
    /// Its keys go the person's way: it last clicked Tileception's own
    /// panels or a program that only listens to the person's keyboard.
    keys_shared: bool,
    /// The buttons it holds, each let go on the seat it was pressed on.
    held_buttons: HeldButtons,
    /// Where the person's pointer was before the first button held their way,
    /// to go back to once the last of those is let go.
    person_at: Option<Point<f64, Logical>>,
    /// The program it works in the person's way: their keyboard focus is put
    /// back there before it types, in case they clicked elsewhere meanwhile.
    shared_window: Option<WindowId>,
    /// Keys held for a pointer action, such as Shift for Shift+click, and
    /// whether each uses the user's seat. While any held key uses that seat,
    /// pointer input uses it too so the program receives both together.
    held_keys: Vec<(String, bool)>,
}

/// The buttons an agent holds, and whether each was pressed the person's way.
#[derive(Debug, Default)]
struct HeldButtons(Vec<(u32, bool)>);

impl HeldButtons {
    fn press(&mut self, button: u32, shared: bool) {
        self.0.push((button, shared));
    }

    /// Forgets `button`, and returns whether it was pressed the person's way.
    fn release(&mut self, button: u32) -> bool {
        let index = self.0.iter().rposition(|(held, _)| *held == button);
        index.is_some_and(|index| self.0.remove(index).1)
    }

    /// Whether any button still held was pressed the person's way.
    fn shared(&self) -> bool {
        self.0.iter().any(|(_, shared)| *shared)
    }
}

/// How an input was given.
#[derive(Debug, Clone, PartialEq)]
pub enum Reach {
    /// On the agent's own seat.
    Done,
    /// On the person's: for Tileception's own panels and key bindings, and
    /// programs that only listen to one seat. The person's pointer is put
    /// back after a click.
    Shared,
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
                arrow: None,
                late: !self.config.file.computer.seat,
                keys_shared: false,
                held_buttons: HeldButtons::default(),
                person_at: None,
                shared_window: None,
                held_keys: Vec::new(),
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

    /// Gives one input: on the agent's own seat where it can, otherwise the
    /// person's way, as if the person did it.
    pub(crate) fn computer_input(&mut self, input: &Inject) -> Reach {
        let time = (self.now() * 1000.0) as u32;
        match input {
            Inject::Pointer(x_pos, y_pos) if self.computer_seat().held_buttons.shared() => {
                // A drag pressed the person's way moves their pointer too.
                self.computer_seat().pointer = (*x_pos, *y_pos).into();
                self.as_person(std::slice::from_ref(input), None)
            }
            Inject::Pointer(x_pos, y_pos) => {
                self.computer_motion((*x_pos, *y_pos).into(), time);
                Reach::Done
            }
            Inject::Click { position, button } => {
                if let Some((x_pos, y_pos)) = position {
                    self.computer_motion((*x_pos, *y_pos).into(), time);
                }
                let pos = self.computer_seat().pointer;
                if self.pointer_shared(pos) {
                    self.computer_seat().keys_shared = true;
                    self.computer_seat().shared_window = self.program_window_at(pos);
                    let click = Inject::Click { position: Some((pos.x, pos.y)), button: *button };
                    return self.as_person(&[click], Some(self.pointer));
                }
                self.computer_seat().keys_shared = false;
                if let Reach::Not(why) = self.computer_button(*button, true, time) {
                    return Reach::Not(why);
                }
                self.computer_button(*button, false, time + 1)
            }
            Inject::Button { button, pressed } => {
                let pos = self.computer_seat().pointer;
                let dragging = self.computer_seat().held_buttons.shared();
                let shared = if *pressed {
                    self.pointer_shared(pos)
                } else {
                    self.computer_seat().held_buttons.release(*button)
                };
                if *pressed {
                    self.computer_seat().held_buttons.press(*button, shared);
                    self.computer_seat().keys_shared = shared;
                    if shared {
                        self.computer_seat().shared_window = self.program_window_at(pos);
                    }
                }
                if !shared {
                    return self.computer_button(*button, *pressed, time);
                }
                let press = Inject::Button { button: *button, pressed: *pressed };
                // While any is held, the person's pointer follows the drag;
                // with the last let go, it goes back to where they had it.
                let back = if *pressed {
                    if !dragging {
                        let person = self.pointer;
                        self.computer_seat().person_at = Some(person);
                    }
                    None
                } else if self.computer_seat().held_buttons.shared() {
                    None
                } else {
                    self.computer_seat().person_at.take()
                };
                self.as_person(&[Inject::Pointer(pos.x, pos.y), press], back)
            }
            Inject::Scroll { notches, horizontal } => {
                let pos = self.computer_seat().pointer;
                if self.pointer_shared(pos) {
                    return self.as_person(&[Inject::Pointer(pos.x, pos.y), input.clone()], Some(self.pointer));
                }
                let Some(pointer) = self.computer_seat().seat.get_pointer() else {
                    return Reach::Not("no pointer".into());
                };
                let axis = if *horizontal { Axis::Horizontal } else { Axis::Vertical };
                let frame = AxisFrame::new(time)
                    .source(AxisSource::Wheel)
                    .value(axis, notches * 15.0)
                    .v120(axis, (notches * 120.0) as i32);
                pointer.axis(self, frame);
                pointer.frame(self);
                Reach::Done
            }
            Inject::HoldKey { key, pressed: true } => {
                let pos = self.computer_seat().pointer;
                // Tileception handles Super+pointer bindings such as moving a window.
                let logo = crate::inject::modifier_key(key) == Some("Super_L");
                let shared = logo || self.shared_at(pos);
                let reach = if shared {
                    self.as_person(std::slice::from_ref(input), None)
                } else {
                    // Focus the window under the pointer so it receives the modifier.
                    if let Some((surface, _)) = self.surface_under(pos)
                        && self.computer_cannot_reach(&surface).is_none()
                        && let Some(window) = self.window_of(&surface)
                    {
                        self.computer_focus_window(window);
                    }
                    self.computer_hold_key(key, KeyState::Pressed, time)
                };
                if !matches!(reach, Reach::Not(_)) {
                    self.computer_seat().held_keys.push((key.clone(), shared));
                }
                reach
            }
            Inject::HoldKey { key, pressed: false } => {
                let held = &mut self.computer_seat().held_keys;
                let Some(index) = held.iter().rposition(|(name, _)| name == key) else {
                    return Reach::Not(format!("{key} is not held"));
                };
                let (_, shared) = held.remove(index);
                if shared {
                    self.as_person(std::slice::from_ref(input), None)
                } else {
                    self.computer_hold_key(key, KeyState::Released, time)
                }
            }
            Inject::Key { combo, hold } => {
                let (tileceptions, ends_session) = self.combo_meaning(combo);
                if ends_session {
                    return Reach::Not(format!("{combo} would end the person's session"));
                }
                if tileceptions {
                    return self.as_person(std::slice::from_ref(input), None);
                }
                if self.keys_shared() {
                    if !self.popover_takes(combo)
                        && let Err(why) = self.refocus_shared()
                    {
                        return Reach::Not(why);
                    }
                    return self.as_person(std::slice::from_ref(input), None);
                }
                let Some(keys) = crate::inject::Keys::new(&self.config.file.keyboard) else {
                    return Reach::Not("no keymap".into());
                };
                match keys.combo(combo) {
                    Ok(stroke) => self.computer_keys(&[stroke], *hold, time),
                    Err(error) => Reach::Not(error),
                }
            }
            Inject::Type(text) => {
                if self.keys_shared() {
                    if let Err(why) = self.refocus_shared() {
                        return Reach::Not(why);
                    }
                    return self.as_person(std::slice::from_ref(input), None);
                }
                let Some(keys) = crate::inject::Keys::new(&self.config.file.keyboard) else {
                    return Reach::Not("no keymap".into());
                };
                match keys.typing(text) {
                    Ok(strokes) => self.computer_keys(&strokes, None, time),
                    Err(error) => Reach::Not(error),
                }
            }
            _ => Reach::Not("the agent's seat does not do that".into()),
        }
    }

    /// Returns whether the target at `pos` or a held key requires the user's seat.
    fn pointer_shared(&mut self, pos: Point<f64, Logical>) -> bool {
        self.shared_at(pos) || self.computer_seat().held_keys.iter().any(|(_, shared)| *shared)
    }

    /// Presses or releases a key (`shift`, `a`) on the agent's keyboard for
    /// a pointer action, using the current keyboard focus.
    fn computer_hold_key(&mut self, key: &str, state: KeyState, time: u32) -> Reach {
        let Some(keys) = crate::inject::Keys::new(&self.config.file.keyboard) else {
            return Reach::Not("no keymap".into());
        };
        let code = match keys.combo(key) {
            Ok((_, code)) => code,
            Err(error) => return Reach::Not(error),
        };
        let Some(keyboard) = self.computer_seat().seat.get_keyboard() else { return Reach::Not("no keyboard".into()) };
        keyboard.input::<(), _>(self, code, state, SERIAL_COUNTER.next_serial(), time, |_, _, _| FilterResult::Forward);
        Reach::Done
    }

    /// Whether a click at `pos` goes the person's way: onto Tileception's
    /// own panels and bar, or a program that does not take the agent's seat.
    fn shared_at(&self, pos: Point<f64, Logical>) -> bool {
        let point = tileception_core::Point::new(pos.x, pos.y);
        if self.panel_has_keys()
            || self.shell_pointer_target(point).is_some()
            || self.bar_takes(point)
            || self.notifications_contain(point)
            || self.doctor_contains(point)
        {
            return true;
        }
        match self.surface_under(pos) {
            Some((surface, _)) => self.computer_cannot_reach(&surface).is_some(),
            // The desktop, with nothing on it.
            None => true,
        }
    }

    /// Whether the agent's keys go the person's way now: a Tileception panel
    /// has the keyboard, or it last clicked where its own seat cannot go.
    fn keys_shared(&mut self) -> bool {
        self.panel_has_keys() || self.computer_seat().keys_shared
    }

    /// Whether a combination is Tileception's (a key binding, or with
    /// Super), and whether it would end the person's session: logging out,
    /// restarting Tileception, or switching to another console.
    fn combo_meaning(&self, combo: &str) -> (bool, bool) {
        let mut held = crate::config::Mods::default();
        let mut parts: Vec<&str> = combo.split('+').map(str::trim).collect();
        let key = parts.pop().unwrap_or_default();
        for part in parts.iter().chain(std::iter::once(&key)) {
            match part.to_ascii_lowercase().as_str() {
                "super" | "logo" | "win" | "super_l" | "super_r" => held.logo = true,
                "ctrl" | "control" => held.ctrl = true,
                "alt" => held.alt = true,
                "shift" => held.shift = true,
                _ => {}
            }
        }
        let sym = crate::inject::keysym(key).raw();
        let bound = self.config.lookup(held, sym).map(<[_]>::to_vec).unwrap_or_default();
        let builtin = crate::input::builtin(held, sym, sym, self.world.in_overview());
        let ends = bound.iter().chain(builtin.iter()).any(|command| {
            matches!(
                command,
                crate::commands::Command::Action(
                    crate::input::Action::Quit | crate::input::Action::Restart | crate::input::Action::Vt(_)
                )
            )
        });
        (held.logo || !bound.is_empty() || builtin.is_some(), ends)
    }

    /// The program window at `pos`, not Tileception's own panels over it.
    fn program_window_at(&self, pos: Point<f64, Logical>) -> Option<WindowId> {
        let point = tileception_core::Point::new(pos.x, pos.y);
        let panel = self.panel_has_keys()
            || self.shell_pointer_target(point).is_some()
            || self.bar_takes(point)
            || self.notifications_contain(point)
            || self.doctor_contains(point);
        if panel {
            return None;
        }
        self.surface_under(pos).and_then(|(surface, _)| self.window_of(&surface))
    }

    /// Puts the person's keyboard focus back on the program the agent works
    /// in the person's way, unless a Tileception panel has the keyboard.
    /// Fails when that program's window or the panel it clicked is gone:
    /// the keys would go to whatever the person is working in.
    fn refocus_shared(&mut self) -> Result<(), String> {
        if self.panel_has_keys() {
            return Ok(());
        }
        let Some(window) = self.computer_seat().shared_window else {
            return Err("the agent's keyboard is in no window: click the window to type in first".into());
        };
        if !self.windows.contains_key(&window) {
            return Err("the target window is closed: click a window first".into());
        }
        if self.world.focus() != Some(window) {
            let now = self.now();
            self.world.focus_window(window, now);
            self.force_keyboard_focus_sync();
            self.apply_layout();
        }
        Ok(())
    }

    /// Whether an open popover without a field takes this key itself, as it
    /// chooses among its controls; others would go on to a window.
    fn popover_takes(&self, combo: &str) -> bool {
        self.chip_popover_open()
            && matches!(
                combo.strip_prefix("shift+").unwrap_or(combo).to_ascii_lowercase().as_str(),
                "return" | "space" | "tab" | "escape" | "left" | "right" | "up" | "down"
            )
    }

    /// Gives inputs on the person's seat, putting their pointer `back` after.
    fn as_person(&mut self, inputs: &[Inject], back: Option<Point<f64, Logical>>) -> Reach {
        for input in inputs {
            if let Err(error) = self.pretend(input.clone()) {
                return Reach::Not(error);
            }
        }
        if let Some(back) = back.filter(|back| *back != self.pointer) {
            let _ = self.pretend(Inject::Pointer(back.x, back.y));
        }
        Reach::Shared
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
                return Reach::Not(format!("no window surface at {:.0},{:.0} takes the agent's clicks", pos.x, pos.y));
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

    /// Points the agent's keys at a window it waited for: its own seat's
    /// keyboard when the program takes it, the person's way otherwise.
    pub(crate) fn computer_take(&mut self, window: WindowId) {
        use smithay::wayland::seat::WaylandFocus as _;
        let surface =
            self.windows.get(&window).and_then(|placed| placed.wl_surface().map(|surface| surface.into_owned()));
        let reachable = surface.is_some_and(|surface| self.computer_cannot_reach(&surface).is_none());
        self.computer_seat().keys_shared = !reachable;
        if reachable {
            self.computer_focus_window(window);
        } else {
            self.computer_seat().shared_window = Some(window);
        }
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

    /// Sends each keystroke to the agent's focused window, pressing modifiers
    /// first. With `hold`, keeps the last keystroke's keys down for that many
    /// milliseconds.
    fn computer_keys(&mut self, strokes: &[(Vec<Keycode>, Keycode)], hold: Option<u32>, time: u32) -> Reach {
        // Never a guess, such as the window under its pointer: typing into
        // the wrong window can do harm.
        if self.computer_seat().focus.is_none() {
            return Reach::Not("the agent's keyboard is in no window yet: click the window to type in first".into());
        }
        let focused = self.computer_focus().filter(|window| self.windows.contains_key(window));
        let Some(window) = focused else {
            self.computer_seat().focus = None;
            return Reach::Not("the target window is closed: click a window first".into());
        };
        if let Some(surface) =
            self.windows.get(&window).and_then(|placed| placed.toplevel().map(|top| top.wl_surface().clone()))
            && let Some(why) = self.computer_cannot_reach(&surface)
        {
            return Reach::Not(why);
        }
        let Some(keyboard) = self.computer_seat().seat.get_keyboard() else { return Reach::Not("no keyboard".into()) };
        let mut time = time;
        let press = |state: &mut Self, code: Keycode, key_state: KeyState, time: &mut u32| {
            *time += 1;
            keyboard.input::<(), _>(state, code, key_state, SERIAL_COUNTER.next_serial(), *time, |_, _, _| {
                FilterResult::Forward
            });
        };
        for (index, (held, key)) in strokes.iter().enumerate() {
            for modifier in held {
                press(self, *modifier, KeyState::Pressed, &mut time);
            }
            press(self, *key, KeyState::Pressed, &mut time);
            if let Some(millis) = hold.filter(|_| index + 1 == strokes.len()) {
                self.let_go_later(held.clone(), *key, millis, true);
                continue;
            }
            press(self, *key, KeyState::Released, &mut time);
            for modifier in held.iter().rev() {
                press(self, *modifier, KeyState::Released, &mut time);
            }
        }
        Reach::Done
    }

    /// Releases `key`, then the modifiers in `held`, on the agent's keyboard.
    pub(crate) fn computer_let_go(&mut self, held: &[Keycode], key: Keycode) {
        let Some(keyboard) = self.computer.seat.as_ref().and_then(|agent| agent.seat.get_keyboard()) else { return };
        let mut time = (self.now() * 1000.0) as u32;
        for code in std::iter::once(key).chain(held.iter().rev().copied()) {
            time += 1;
            keyboard.input::<(), _>(self, code, KeyState::Released, SERIAL_COUNTER.next_serial(), time, |_, _, _| {
                FilterResult::Forward
            });
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inject::{BTN_LEFT, BTN_MIDDLE};

    #[test]
    fn each_button_is_let_go_on_the_seat_it_was_pressed_on() {
        // In either order, and whichever seat the other button is on.
        for (left, middle) in [(true, true), (true, false), (false, true), (false, false)] {
            for left_first in [true, false] {
                let mut held = HeldButtons::default();
                held.press(BTN_LEFT, left);
                held.press(BTN_MIDDLE, middle);
                let mut order = [(BTN_LEFT, left), (BTN_MIDDLE, middle)];
                if !left_first {
                    order.reverse();
                }
                let [(first, first_shared), (last, last_shared)] = order;
                assert_eq!(held.release(first), first_shared);
                assert_eq!(held.shared(), last_shared, "the other button is still held");
                assert_eq!(held.release(last), last_shared);
                assert!(!held.shared());
            }
        }
    }

    #[test]
    fn a_button_not_held_is_not_the_persons() {
        let mut held = HeldButtons::default();
        held.press(BTN_LEFT, true);
        assert!(!held.release(BTN_MIDDLE));
        assert!(held.shared());
    }
}
