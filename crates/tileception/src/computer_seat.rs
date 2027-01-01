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
//!
//! Agents take turns on the one seat. What is each one's own, such as where
//! its pointer is and which window has its keyboard, is its [`Desk`]; the
//! seat is given another desk when another agent acts ([`Tileception::computer_sit`]).

use smithay::{
    backend::input::{Axis, AxisSource, ButtonState, KeyState},
    desktop::{PopupManager, find_popup_root_surface},
    input::{
        Seat,
        keyboard::{FilterResult, Keycode},
        pointer::{AxisFrame, ButtonEvent, MotionEvent},
    },
    reexports::{
        calloop::{
            RegistrationToken,
            timer::{TimeoutAction, Timer},
        },
        wayland_server::{Resource, protocol::wl_surface::WlSurface},
    },
    utils::{Logical, Point, SERIAL_COUNTER},
    wayland::compositor::get_parent,
};
use tileception_core::WindowId;

use crate::{Tileception, inject::Inject};

/// An agent's place on the seat, kept for it while another agent acts.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Desk {
    /// Where its pointer is, in screen coordinates, once it moved it.
    pub(crate) pointer: Option<Point<f64, Logical>>,
    /// The window its keyboard is in.
    pub(crate) focus: Option<WindowId>,
    /// Its keys go the person's way: it last clicked Tileception's own
    /// panels or a program that only listens to the person's keyboard.
    keys_shared: bool,
    /// The program it works in the person's way: their keyboard focus is put
    /// back there before it types, in case they clicked elsewhere meanwhile.
    shared_window: Option<WindowId>,
    /// The Tileception panel that was open when it last acted, and not
    /// another's: where it types when it acts again, for as long as that
    /// same panel stays open.
    panel: Option<PanelTurn>,
}

/// Counts the panels that had the keyboard, one after another: the launcher
/// closed and opened again is not the one it was.
type PanelTurn = u64;

/// The Tileception panels open now, as far as they take keys, and their turn.
#[derive(Default)]
pub(crate) struct OpenPanels {
    now: PanelsSeen,
    turn: PanelTurn,
}

/// What tells the panels open at one moment from those at another.
#[derive(Default, PartialEq)]
struct PanelsSeen {
    with_keys: [bool; 9],
    /// A popover without a field takes some keys too.
    popover: Option<crate::panel::BlockKey>,
    /// One password prompt can follow another at once.
    prompt: Option<crate::password::Purpose>,
}

impl OpenPanels {
    fn see(&mut self, now: PanelsSeen) {
        if self.now != now {
            self.now = now;
            self.turn += 1;
        }
    }

    /// The turn of what is open, if anything is.
    fn open(&self) -> Option<PanelTurn> {
        (self.now != PanelsSeen::default()).then_some(self.turn)
    }
}

/// A key held for some time.
struct TimedKey {
    modifiers: Vec<Keycode>,
    key: Keycode,
    /// Pressed on the person's keyboard, so it is let go there.
    shared: bool,
    /// Lets go of them.
    timer: RegistrationToken,
}

impl Desk {
    /// The window closed.
    pub(crate) fn forget(&mut self, window: WindowId) {
        if self.focus == Some(window) {
            self.focus = None;
        }
        if self.shared_window == Some(window) {
            self.shared_window = None;
        }
    }
}

/// The agents' seat.
pub struct AgentSeat {
    pub seat: Seat<Tileception>,
    /// That of the agent that acted last.
    pub(crate) desk: Desk,
    /// The accent square drawn beside its pointer, the same element each frame.
    pub badge: smithay::backend::renderer::element::Id,
    /// Its arrow, a picture of its own: drawn from the person's, two pointers
    /// would be one element, and what changed on screen would be miscounted,
    /// leaving stale pointers behind. With the scale it was made for.
    pub arrow: Option<(u64, smithay::backend::renderer::element::memory::MemoryRenderBuffer, Point<i32, Logical>)>,
    /// Made when an agent first acted, not at login: programs that were
    /// already running do not know it.
    pub late: bool,
    /// The panel that takes keys was not this agent's when it took the
    /// seat: another opened it, so it must click there before it types.
    others_panel: bool,
    /// A button it holds was pressed the person's way, so it is let go there.
    held_shared: bool,
    /// Where the person's pointer was before that press, to go back to.
    person_at: Option<Point<f64, Logical>>,
    /// Keys held for a pointer action, such as Shift for Shift+click, and
    /// whether each uses the user's seat. While any held key uses that seat,
    /// pointer input uses it too so the program receives both together.
    held_keys: Vec<(String, bool)>,
    timed_key: Option<TimedKey>,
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
                desk: Desk::default(),
                badge: smithay::backend::renderer::element::Id::new(),
                arrow: None,
                late: !self.config.file.computer.seat,
                others_panel: false,
                held_shared: false,
                person_at: None,
                held_keys: Vec::new(),
                timed_key: None,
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
        self.computer.seat.as_ref().and_then(|agent| agent.desk.focus)
    }

    /// The agent's pointer, once it moved it.
    pub(crate) fn computer_pointer(&self) -> Option<Point<f64, Logical>> {
        self.computer.seat.as_ref().and_then(|agent| agent.desk.pointer)
    }

    /// Where the agent's buttons go: at its pointer, or the person's while
    /// it has not moved its own.
    fn computer_place(&self) -> Point<f64, Logical> {
        self.computer_pointer().unwrap_or(self.pointer)
    }

    /// Gives the seat to another agent: its pointer and keyboard go where
    /// `desk` says, and the one before gets its own back to keep. Nothing of
    /// the one before stays behind for the next agent's keys to reach.
    pub(crate) fn computer_sit(&mut self, desk: Desk) -> Desk {
        self.computer_let_go();
        self.computer_note_panels();
        let panel = self.computer.panels.open();
        let Some(agent) = self.computer.seat.as_mut() else { return Desk::default() };
        let (keyboard, pointer) = (agent.seat.get_keyboard(), agent.seat.get_pointer());
        let mut left = std::mem::replace(&mut agent.desk, desk.clone());
        left.panel = panel.filter(|_| !agent.others_panel);
        agent.others_panel = panel.is_some() && panel != desk.panel;
        let time = (self.now() * 1000.0) as u32;
        if let Some(keyboard) = keyboard {
            // An open menu holds the keyboard, which would then take the next
            // agent's typing.
            let seat = self.computer_seat().seat.clone();
            self.close_menu(&seat);
            let surface = desk.focus.and_then(|window| self.computer_toplevel(window));
            keyboard.set_focus(self, surface.map(crate::focus::KeyboardFocus::Wayland), SERIAL_COUNTER.next_serial());
        }
        match (desk.pointer, pointer) {
            (Some(pos), _) => self.computer_motion(pos, time),
            (None, Some(pointer)) => {
                let event = MotionEvent { location: self.pointer, serial: SERIAL_COUNTER.next_serial(), time };
                pointer.motion(self, None, &event);
                pointer.frame(self);
            }
            (None, None) => {}
        }
        // The window the keyboard is in counts as active.
        self.apply_layout();
        self.schedule_render();
        left
    }

    /// Notes which panels are open, so that one that closes or makes place
    /// for another is known to have ended. Runs after every event.
    pub(crate) fn computer_note_panels(&mut self) {
        if !self.computer.seat_taken() {
            return;
        }
        let now = PanelsSeen {
            with_keys: self.panels_with_keys(),
            popover: self.open_popover_key().cloned(),
            prompt: self.password_prompt.as_ref().map(|prompt| prompt.purpose().clone()),
        };
        self.computer.panels.see(now);
    }

    /// Closes the menu that holds a seat's keyboard and pointer, if any.
    fn close_menu(&mut self, seat: &Seat<Self>) {
        use smithay::wayland::seat::WaylandFocus as _;
        let Some(keyboard) = seat.get_keyboard().filter(|keyboard| keyboard.is_grabbed()) else { return };
        let focus = keyboard.current_focus().and_then(|focus| focus.wl_surface().map(|surface| surface.into_owned()));
        let time = (self.now() * 1000.0) as u32;
        keyboard.unset_grab(self);
        if let Some(pointer) = seat.get_pointer() {
            pointer.unset_grab(self, SERIAL_COUNTER.next_serial(), time);
        }
        let window = focus.and_then(|surface| self.window_of(&surface));
        if let Some(surface) = window.and_then(|window| self.computer_toplevel(window)) {
            let popups: Vec<_> = PopupManager::popups_for_surface(&surface).map(|(popup, _)| popup).collect();
            for popup in popups.iter().rev() {
                let _ = PopupManager::dismiss_popup(&surface, popup);
            }
        }
    }

    /// The surface of a program's own window; none for an X11 program's.
    fn computer_toplevel(&self, window: WindowId) -> Option<WlSurface> {
        self.windows.get(&window).and_then(|placed| placed.toplevel().map(|top| top.wl_surface().clone()))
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
            Inject::Pointer(x_pos, y_pos) if self.computer_seat().held_shared => {
                // A drag pressed the person's way moves their pointer too.
                self.computer_seat().desk.pointer = Some((*x_pos, *y_pos).into());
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
                let pos = self.computer_place();
                if self.pointer_shared(pos) {
                    self.computer_seat().others_panel = false;
                    self.computer_seat().desk.keys_shared = true;
                    self.computer_seat().desk.shared_window = self.program_window_at(pos);
                    let click = Inject::Click { position: Some((pos.x, pos.y)), button: *button };
                    return self.as_person(&[click], Some(self.pointer));
                }
                self.computer_seat().desk.keys_shared = false;
                if let Reach::Not(why) = self.computer_button(*button, true, time) {
                    return Reach::Not(why);
                }
                self.computer_button(*button, false, time + 1)
            }
            Inject::Button { button, pressed } => {
                let pos = self.computer_place();
                let shared = if *pressed {
                    self.pointer_shared(pos)
                } else {
                    std::mem::take(&mut self.computer_seat().held_shared)
                };
                if *pressed {
                    self.computer_seat().held_shared = shared;
                    self.computer_seat().desk.keys_shared = shared;
                    if shared {
                        self.computer_seat().others_panel = false;
                        self.computer_seat().desk.shared_window = self.program_window_at(pos);
                    }
                }
                if !shared {
                    return self.computer_button(*button, *pressed, time);
                }
                let press = Inject::Button { button: *button, pressed: *pressed };
                // Held, the person's pointer follows the drag; let go, it
                // goes back to where they had it.
                let back = if *pressed {
                    let person = self.pointer;
                    self.computer_seat().person_at = Some(person);
                    None
                } else {
                    self.computer_seat().person_at.take()
                };
                self.as_person(&[Inject::Pointer(pos.x, pos.y), press], back)
            }
            Inject::Scroll { notches, horizontal } => {
                let pos = self.computer_place();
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
                let pos = self.computer_place();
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
                    // What it opens this way is its own.
                    self.computer_seat().others_panel = false;
                    return self.computer_key_as_person(combo, *hold);
                }
                let popover = self.computer_seat().desk.keys_shared && self.popover_takes(combo);
                if let Err(why) = self.panel_is_ours(popover) {
                    return Reach::Not(why);
                }
                if self.keys_shared() {
                    if !self.popover_takes(combo)
                        && let Err(why) = self.refocus_shared()
                    {
                        return Reach::Not(why);
                    }
                    return self.computer_key_as_person(combo, *hold);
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
                if let Err(why) = self.panel_is_ours(false) {
                    return Reach::Not(why);
                }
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
        self.panel_has_keys() || self.computer_seat().desk.keys_shared
    }

    /// Fails while a panel has the keyboard, or an open popover takes this
    /// key (`popover`), that this agent did not open or click, such as the
    /// launcher another agent opened: its keys would go there and not to its
    /// own window.
    fn panel_is_ours(&mut self, popover: bool) -> Result<(), String> {
        let takes = self.panel_has_keys() || popover;
        let open = takes || self.chip_popover_open();
        let agent = self.computer_seat();
        agent.others_panel &= open;
        if agent.others_panel && takes {
            return Err("a Tileception panel opened by someone else has the keyboard: click where to type first".into());
        }
        Ok(())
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
    /// Fails when that program's window or the panel it clicked is gone, or
    /// the window cannot have the keyboard, such as one that is minimized:
    /// the keys would go to whatever the person is working in.
    fn refocus_shared(&mut self) -> Result<(), String> {
        if self.panel_has_keys() {
            return Ok(());
        }
        let Some(window) = self.computer_seat().desk.shared_window else {
            return Err("the agent's keyboard is in no window: click the window to type in first".into());
        };
        if !self.windows.contains_key(&window) {
            return Err("the target window is closed: click a window first".into());
        }
        // A menu open in another window holds the person's keyboard: another
        // agent's, whose turn it was before.
        let keyboard = self.seat.get_keyboard().filter(|keyboard| keyboard.is_grabbed());
        let holder = keyboard.and_then(|keyboard| keyboard.current_focus()).and_then(|focus| {
            use smithay::wayland::seat::WaylandFocus as _;
            focus.wl_surface().and_then(|surface| self.window_of(&surface))
        });
        if holder.is_some_and(|holder| holder != window) {
            let seat = self.seat.clone();
            self.close_menu(&seat);
            self.force_keyboard_focus_sync();
        }
        if self.world.focus() != Some(window) {
            // It may be on another screen than the one in use.
            if let Some(area) = self.area_for_window(window) {
                self.activate_area(&area);
            }
            let now = self.now();
            self.world.focus_window(window, now);
            self.force_keyboard_focus_sync();
            self.apply_layout();
        }
        if !self.person_types_in(window) {
            return Err("the target window cannot have the keyboard now, for example because it is minimized: \
                 click the window to type in first"
                .into());
        }
        Ok(())
    }

    /// Whether the person's keyboard is in `window`.
    fn person_types_in(&self, window: WindowId) -> bool {
        use smithay::wayland::seat::WaylandFocus as _;
        if self.world.focus() != Some(window) {
            return false;
        }
        // Another machine's window gets its keys through its owner.
        if self.handoff.windows.is_remote(window) {
            return true;
        }
        let focus = self.seat.get_keyboard().and_then(|keyboard| keyboard.current_focus());
        focus.and_then(|focus| focus.wl_surface().and_then(|surface| self.window_of(&surface))) == Some(window)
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
        self.computer.pretending = true;
        let given = inputs.iter().try_for_each(|input| {
            let given = self.pretend(input.clone());
            self.computer_note_panels();
            given
        });
        self.computer.pretending = false;
        if let Err(error) = given {
            return Reach::Not(error);
        }
        if let Some(back) = back.filter(|back| *back != self.pointer) {
            let _ = self.pretend(Inject::Pointer(back.x, back.y));
        }
        Reach::Shared
    }

    /// Presses a combination on the person's keyboard. Held for `hold`
    /// milliseconds, it is let go sooner when the actions end.
    pub(crate) fn computer_key_as_person(&mut self, combo: &str, hold: Option<u32>) -> Reach {
        let Some(millis) = hold else {
            return self.as_person(&[Inject::Key { combo: combo.into(), hold: None }], None);
        };
        let keys = crate::inject::Keys::new(&self.config.file.keyboard).ok_or_else(|| "no keymap".to_string());
        let (modifiers, key) = match keys.and_then(|keys| keys.combo(combo)) {
            Ok(stroke) => stroke,
            Err(error) => return Reach::Not(error),
        };
        self.computer_let_go();
        let time = (self.now() * 1000.0) as u32;
        self.computer.pretending = true;
        self.key_down(&modifiers, key, time);
        self.computer.pretending = false;
        self.computer_let_go_later(modifiers, key, true, millis);
        Reach::Shared
    }

    fn computer_motion(&mut self, pos: Point<f64, Logical>, time: u32) {
        let pointer = self.computer_seat().seat.get_pointer();
        self.computer_seat().desk.pointer = Some(pos);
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
        let pos = self.computer_place();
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
        self.computer_seat().desk.keys_shared = !reachable;
        if reachable {
            self.computer_focus_window(window);
        } else {
            self.computer_seat().desk.shared_window = Some(window);
        }
    }

    /// Gives the agent's keyboard to `window`.
    fn computer_focus_window(&mut self, window: WindowId) {
        if self.computer_focus() == Some(window) {
            return;
        }
        let Some(surface) = self.computer_toplevel(window) else { return };
        let Some(keyboard) = self.computer_seat().seat.get_keyboard() else { return };
        self.computer_seat().desk.focus = Some(window);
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
        if self.computer_seat().desk.focus.is_none() {
            return Reach::Not("the agent's keyboard is in no window yet: click the window to type in first".into());
        }
        let focused = self.computer_focus().filter(|window| self.windows.contains_key(window));
        let Some(window) = focused else {
            self.computer_seat().desk.focus = None;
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
                self.computer_let_go_later(held.clone(), *key, false, millis);
                continue;
            }
            press(self, *key, KeyState::Released, &mut time);
            for modifier in held.iter().rev() {
                press(self, *modifier, KeyState::Released, &mut time);
            }
        }
        Reach::Done
    }

    /// Schedules the release of `key`, then `modifiers`, after `millis`
    /// milliseconds without blocking the compositor: on the person's keyboard
    /// when `shared`, else the agent's.
    fn computer_let_go_later(&mut self, modifiers: Vec<Keycode>, key: Keycode, shared: bool, millis: u32) {
        let timer = Timer::from_duration(std::time::Duration::from_millis(u64::from(millis)));
        let inserted = self.loop_handle.insert_source(timer, |_, _, state| {
            state.computer_let_go();
            TimeoutAction::Drop
        });
        match inserted {
            Ok(timer) => self.computer_seat().timed_key = Some(TimedKey { modifiers, key, shared, timer }),
            Err(error) => tracing::warn!("computer use: could not time the held key: {error}"),
        }
    }

    /// Lets go of a key held for some time: when that is over, or sooner when
    /// the actions end.
    pub(crate) fn computer_let_go(&mut self) {
        let Some(agent) = self.computer.seat.as_mut() else { return };
        let Some(TimedKey { modifiers, key, shared, timer }) = agent.timed_key.take() else { return };
        let keyboard = agent.seat.get_keyboard();
        self.loop_handle.remove(timer);
        let mut time = (self.now() * 1000.0) as u32;
        if shared {
            self.computer.pretending = true;
            self.key_up(&modifiers, key, time);
            self.computer.pretending = false;
            return;
        }
        let Some(keyboard) = keyboard else { return };
        for code in std::iter::once(key).chain(modifiers.into_iter().rev()) {
            time += 1;
            keyboard.input::<(), _>(self, code, KeyState::Released, SERIAL_COUNTER.next_serial(), time, |_, _, _| {
                FilterResult::Forward
            });
        }
    }

    /// Lets go of the agents' keyboard focus when its window closes.
    pub(crate) fn computer_window_gone(&mut self, window: WindowId) {
        self.computer_desks_forget(window);
        if self.computer_focus() != Some(window) {
            return;
        }
        let Some(agent) = self.computer.seat.as_mut() else { return };
        agent.desk.focus = None;
        if let Some(keyboard) = agent.seat.get_keyboard() {
            keyboard.set_focus(self, None, SERIAL_COUNTER.next_serial());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panel_that_makes_place_for_another_ends() {
        let launcher = || PanelsSeen { with_keys: std::array::from_fn(|index| index == 0), ..Default::default() };
        let power_menu = || PanelsSeen { with_keys: std::array::from_fn(|index| index == 1), ..Default::default() };
        let mut panels = OpenPanels::default();
        assert_eq!(panels.open(), None);
        panels.see(launcher());
        let first = panels.open();
        panels.see(launcher());
        assert!(first.is_some() && panels.open() == first);
        panels.see(power_menu());
        assert!(panels.open().is_some() && panels.open() != first);
        // The same kind of panel, opened again.
        panels.see(PanelsSeen::default());
        assert_eq!(panels.open(), None);
        panels.see(launcher());
        assert!(panels.open().is_some() && panels.open() != first);
    }
}
