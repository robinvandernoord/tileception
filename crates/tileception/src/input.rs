//! Keyboard shortcuts and pointer handling.

use smithay::{
    backend::input::{
        AbsolutePositionEvent, Axis, AxisSource, ButtonState, Device as _, Event, GestureBeginEvent, GestureEndEvent,
        GesturePinchUpdateEvent, GestureSwipeUpdateEvent, InputBackend, InputEvent, KeyState, KeyboardKeyEvent,
        PointerAxisEvent, PointerButtonEvent, PointerMotionEvent, TouchEvent,
    },
    input::{
        keyboard::{FilterResult, keysyms},
        pointer::{AxisFrame, ButtonEvent, MotionEvent},
    },
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{Logical, Point, SERIAL_COUNTER},
};
use tileception_core::{Axis as LayoutAxis, ChangeKind, Dir, Node, Side, WindowId};
use tileception_handoff::Source;

use crate::{
    commands::Command,
    config::{Mods, TAP, WHEEL_DOWN, WHEEL_LEFT, WHEEL_RIGHT, WHEEL_UP},
    gestures::Gesture,
    key_repeat::Repeat,
    state::{GapDrag, MoveDrag, PendingPress, ResizeDrag, Tileception},
};

pub(crate) const BTN_LEFT: u32 = 0x110;
/// Escape, as xkb numbers it.
const ESCAPE: u32 = 9;
pub(crate) const BTN_RIGHT: u32 = 0x111;
pub(crate) const BTN_MIDDLE: u32 = 0x112;
/// Pixels the pointer must travel before a press becomes a drag.
pub(crate) const DRAG_THRESHOLD: f64 = 6.0;
/// Largest share of the screen a dragged window's picture takes.
const DRAG_PICTURE: f64 = 0.3;

/// A compositor command bound to a key.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Action {
    Quit,
    /// Starts the compositor again, as installed now, in the same session.
    Restart,
    Spawn,
    Close,
    Overview,
    ExitOverview,
    StepIn,
    StepOut,
    Neighbour(Dir),
    Move(Dir),
    Back,
    Forward,
    Maximize,
    ToggleDesk,
    ToggleFloat,
    /// Pin the focused window to its place in the layout, or unpin it.
    TogglePin,
    /// Show the focused window at desktop size, or at the size of its tile.
    DesktopSize,
    NextTab,
    PrevTab,
    SaveView(usize),
    RecallView(usize),
    /// Switch to virtual terminal n.
    #[allow(clippy::min_ident_chars, reason = "preserve the existing enum variant")]
    Vt(i32),
    /// Toggle fullscreen for the focused window.
    Fullscreen,
    /// Step in toward the window under the pointer.
    StepInPointer,
    /// Focus the next (true) or previous window.
    Cycle(bool),
    /// Stack the focused tile's row, or lay its column side by side.
    ToggleSplit,
    /// Grow the focused window by pixels (negative shrinks).
    Resize(f64, f64),
    /// Lock the screen with the lock command.
    Lock,
    /// Open the power menu.
    PowerMenu,
    Launcher,
    Notifications,
    /// Clear the notification history and dismiss every popup, like the
    /// panel's Clear all.
    ClearNotifications,
    /// Toggle Do not disturb (None), or switch it on or off.
    DoNotDisturb(Option<bool>),
    /// Switch to a notification mode (the next one for None) until then.
    NotificationMode(Option<crate::notification_mode::Mode>, crate::notification_mode::Until),
    /// Open or close the bar's minimap of the whole tree.
    Minimap,
    Group,
    /// Take the focused window out of the layout without closing it.
    Minimize,
    /// Put a minimized window back where it was: this one, or the last.
    Restore(Option<WindowId>),
    /// Take back the last change to the layout.
    Undo,
    /// Make the last undone change again.
    Redo,
}

impl Tileception {
    pub fn process_input_event<I: InputBackend>(&mut self, event: InputEvent<I>) {
        if let InputEvent::DeviceAdded { device } = &event
            && device.has_capability(smithay::backend::input::DeviceCapability::Touch)
            && !self.touch.devices.contains(&device.name())
        {
            self.touch.devices.push(device.name());
        }
        if let InputEvent::DeviceRemoved { device } = &event {
            self.touch.devices.retain(|name| name != &device.name());
        }
        let touchscreen = match &event {
            InputEvent::TouchDown { event } => Some(event.device().name()),
            InputEvent::TouchMotion { event } => Some(event.device().name()),
            InputEvent::TouchUp { event } => Some(event.device().name()),
            InputEvent::TouchCancel { event } => Some(event.device().name()),
            InputEvent::TouchFrame { event } => Some(event.device().name()),
            _ => None,
        };
        if let Some(name) = &touchscreen
            && !self.touch.devices.contains(name)
        {
            self.touch.devices.push(name.clone());
        }
        // A touchscreen on a mirror touches what the mirror shows.
        let mut via_mirror = None;
        if let Some(mapping) = touchscreen.as_ref().and_then(|name| self.config.file.touchscreens.get(name)) {
            // An explicitly mapped touchscreen never falls through to another
            // screen when its display is disconnected.
            // The display may be named by connector or monitor identity.
            let Some(mapped) = self.connected_referred(&mapping.output) else { return };
            let output = match self.output_named(&mapped.name()) {
                Some(output) => output,
                None => {
                    let mirror = mapped;
                    let Some(source) = self.mirror_source(&mirror).cloned() else { return };
                    via_mirror = Some(mirror);
                    source
                }
            };
            self.activate_output(&output);
        }
        let touch_position = |state: &Self, position| match &via_mirror {
            Some(mirror) => state.mirror_touch_position(mirror, position),
            None => state.absolute_output_position(position),
        };
        // The pointer, hover states and whatever the input changes.
        self.schedule_render();
        if matches!(
            &event,
            InputEvent::Keyboard { .. }
                | InputEvent::PointerMotionAbsolute { .. }
                | InputEvent::PointerMotion { .. }
                | InputEvent::PointerButton { .. }
                | InputEvent::PointerAxis { .. }
                | InputEvent::GestureSwipeBegin { .. }
                | InputEvent::GesturePinchBegin { .. }
                | InputEvent::GestureHoldBegin { .. }
                | InputEvent::TouchDown { .. }
        ) && self.idle_activity()
        {
            return;
        }
        if self.forward_input(&event) {
            return;
        }
        if matches!(
            event,
            InputEvent::Keyboard { .. }
                | InputEvent::PointerMotionAbsolute { .. }
                | InputEvent::PointerMotion { .. }
                | InputEvent::PointerButton { .. }
        ) {
            self.used_here();
        }
        if matches!(
            event,
            InputEvent::PointerMotionAbsolute { .. }
                | InputEvent::PointerMotion { .. }
                | InputEvent::PointerButton { .. }
                | InputEvent::PointerAxis { .. }
        ) {
            self.mouse_used();
        }
        if self.handoff.away
            && matches!(
                event,
                InputEvent::PointerMotionAbsolute { .. }
                    | InputEvent::PointerMotion { .. }
                    | InputEvent::PointerButton { .. }
                    | InputEvent::PointerAxis { .. }
                    | InputEvent::TouchDown { .. }
            )
        {
            // This machine's own pointer is used here again.
            self.handoff.away = false;
            self.schedule_render();
        }
        match event {
            InputEvent::Keyboard { event } => self.on_key::<I>(event),
            InputEvent::PointerMotionAbsolute { event } => {
                if self.output.is_none() {
                    return;
                }
                let screen = self.desktop_bounds();
                let pos = event.position_transformed((screen.w as i32, screen.h as i32).into());
                let origin = self.output.as_ref().map(|output| output.current_location().to_f64()).unwrap_or_default();
                self.handoff.absolute = Some(pos);
                let pos = if event.device().has_capability(smithay::backend::input::DeviceCapability::TabletTool) {
                    self.absolute_output_position(event.position_transformed((1, 1).into()))
                } else {
                    pos + Point::from((screen.x, screen.y)) - origin
                };
                let pos = self.zoom_absolute(pos);
                if self.handoff_cross(Source::Local, pos) {
                    return;
                }
                let pos = self.desktop_motion(pos);
                self.shake_motion(pos);
                self.on_motion(pos, event.time_msec());
                self.activate_constraint_under();
            }
            InputEvent::PointerMotion { event } => {
                let pos = self.zoom_relative(event.delta());
                // A locked or confined pointer may not move; raw motion is reported either way.
                if let Some(pos) = self.constrained_motion(event.delta(), event.delta_unaccel(), event.time(), pos) {
                    if self.handoff_cross(Source::Local, pos) {
                        return;
                    }
                    let pos = self.desktop_motion(pos);
                    self.shake_motion(pos);
                    self.on_motion(pos, event.time_msec());
                    self.activate_constraint_under();
                }
            }
            InputEvent::PointerButton { event } => {
                // Only the first press and the last release when another
                // machine holds the same button.
                if self.handoff.held.button(Source::Local, event.button_code(), event.state() == ButtonState::Pressed) {
                    self.on_button(event.button_code(), event.state(), event.time_msec())
                }
            }
            InputEvent::PointerAxis { event } => self.on_axis(&AxisInput::from_event::<I>(&event)),
            InputEvent::GestureSwipeBegin { event } => {
                self.gesture_begin(false, event.fingers(), None, event.time_msec())
            }
            InputEvent::GestureSwipeUpdate { event } => self.gesture_update(event.delta(), 1.0, 0.0, event.time_msec()),
            InputEvent::GestureSwipeEnd { event } => self.gesture_end(event.cancelled(), event.time_msec()),
            InputEvent::GesturePinchBegin { event } => {
                self.gesture_begin(true, event.fingers(), None, event.time_msec())
            }
            InputEvent::GesturePinchUpdate { event } => {
                self.gesture_update(event.delta(), event.scale(), event.rotation(), event.time_msec())
            }
            InputEvent::GesturePinchEnd { event } => self.gesture_end(event.cancelled(), event.time_msec()),
            InputEvent::GestureHoldBegin { event } => {
                self.gesture_hold(Some(event.fingers()), false, event.time_msec())
            }
            InputEvent::GestureHoldEnd { event } => self.gesture_hold(None, event.cancelled(), event.time_msec()),
            InputEvent::TouchDown { event } => {
                if self.output.is_none() {
                    return;
                }
                let pos = self.zoom_absolute(touch_position(self, event.position_transformed((1, 1).into())));
                self.touch_down(event.slot(), pos, event.time_msec());
            }
            InputEvent::TouchMotion { event } => {
                if self.output.is_none() {
                    return;
                }
                let pos = self.zoom_absolute(touch_position(self, event.position_transformed((1, 1).into())));
                self.touch_motion(event.slot(), pos, event.time_msec());
            }
            InputEvent::TouchUp { event } => self.touch_up(event.slot(), event.time_msec()),
            InputEvent::TouchCancel { event } => self.touch_cancel(event.time_msec()),
            InputEvent::TouchFrame { .. } => self.touch_frame(),
            InputEvent::TabletToolAxis { event } if self.output.is_some() => {
                let pos = self.zoom_absolute(self.absolute_output_position(event.position_transformed((1, 1).into())));
                self.on_motion(pos, event.time_msec());
                self.activate_constraint_under();
            }
            InputEvent::TabletToolProximity { event } if self.output.is_some() => {
                let pos = self.zoom_absolute(self.absolute_output_position(event.position_transformed((1, 1).into())));
                self.on_motion(pos, event.time_msec());
                self.activate_constraint_under();
            }
            _ => {}
        }
    }

    fn on_key<I: InputBackend>(&mut self, event: I::KeyboardKeyEvent) {
        self.handle_key(event.key_code(), event.state(), Event::time_msec(&event));
    }

    /// A key, from a keyboard or from `tileception msg key` in tests.
    pub(crate) fn handle_key(&mut self, code: smithay::input::keyboard::Keycode, key_state: KeyState, time: u32) {
        self.ui_pressed = None;
        // This machine's own keys are typed with its own layout.
        self.type_with(Source::Local);
        let visible =
            self.handoff.held.key(Source::Local, code.raw().saturating_sub(8), key_state == KeyState::Pressed);
        if let Some(peer) = self.handoff.forwarding {
            // A desk key held as the keyboard moved away ends here.
            if key_state == KeyState::Released {
                self.desk_key_lost(code.raw());
            }
            self.forward_key(peer, code, key_state, time);
        } else if visible {
            // The way home from another machine works from a browser too.
            if code.raw() == ESCAPE && key_state == KeyState::Pressed {
                let mods = self.seat.get_keyboard().map(|keyboard| keyboard.modifier_state()).unwrap_or_default();
                if mods.logo && mods.ctrl && !mods.alt && !mods.shift && self.mouse_comes_home() {
                    self.tap_armed = None;
                    return;
                }
            }
            self.deliver_key(code, key_state, time);
        }
    }

    /// A key for this machine, from here or from another machine.
    pub(crate) fn deliver_key(&mut self, code: smithay::input::keyboard::Keycode, key_state: KeyState, time: u32) {
        // Focus may have moved to a game in this same batch of events.
        self.game_mode_refresh();
        self.refresh_x11_grab();
        // Super+Caps Lock for game mode, before the keyboard state sees it.
        if self.game_mode_chord(code, key_state == KeyState::Pressed) {
            return;
        }
        // The owner of another machine's window with the keyboard here learns
        // what the keys it may get are typed with, before this one changes it.
        if let Some(owner) = self.remote_keyboard_owner() {
            self.tell_keymap(owner);
        }
        let serial = SERIAL_COUNTER.next_serial();
        let keyboard = self.seat.get_keyboard().expect("seat has a keyboard");
        let pressed = key_state == KeyState::Pressed;
        let keycode = code.raw();
        let mut modifier = false;
        let inhibited = self.shortcuts_inhibited();
        let grabbed = inhibited && self.x11_grab_has_keys();
        let game = self.game_has_keys() && !self.panel_has_keys();
        // The release of a key whose press Tileception kept: the program
        // never saw it go down.
        let kept_release = !pressed && self.kept_keys.remove(&keycode);
        let commands = keyboard.input::<Vec<Command>, _>(self, code, key_state, serial, time, |state, mods, handle| {
            let sym = handle.modified_sym().raw();
            let raw_sym = handle.raw_syms().first().map(|keysym| keysym.raw()).unwrap_or(sym);
            modifier = crate::config::modifier_of(raw_sym).is_some();
            if state.is_locked() {
                state.tap_armed = None;
                state.tap_fired.clear();
                if let Some(command @ Command::Action(Action::Vt(_))) =
                    builtin(Mods::from_state(mods), sym, raw_sym, false)
                    && pressed
                {
                    return FilterResult::Intercept(vec![command]);
                }
                // Volume, brightness and media keys work on the lock screen.
                if pressed {
                    let held = Mods::from_state(mods);
                    let media = state.config.lookup(held, raw_sym).or_else(|| state.config.lookup(held, sym)).filter(
                        |matched| {
                            !matched.is_empty() && matched.iter().all(|command| matches!(command, Command::Media(_)))
                        },
                    );
                    if let Some(commands) = media {
                        return FilterResult::Intercept(commands.to_vec());
                    }
                }
                // The built-in lock screen and the greeter are the same tiles.
                if state.draws_lock_screen() {
                    let (held, caps_lock, layout) =
                        (Mods::from_state(mods), mods.caps_lock, mods.serialized.layout_effective);
                    state.greeter_key(sym, held, caps_lock, layout, pressed);
                    if pressed && crate::key_repeat::edits(sym, held) {
                        state.greeter_repeat = Some(Repeat::Greeter { sym, mods: held, caps_lock, layout });
                    }
                    return FilterResult::Intercept(Vec::new());
                }
                // A locker never saw the press of a key kept before it came.
                if kept_release {
                    return FilterResult::Intercept(Vec::new());
                }
                return FilterResult::Forward;
            }
            // Applications' global shortcuts, and the question for their keys,
            // which takes every key press but modifiers.
            if state.settings_record_key(pressed, raw_sym, Mods::from_state(mods)) {
                return FilterResult::Intercept(Vec::new());
            }
            let trigger = crate::global_shortcuts::Trigger::new(Mods::from_state(mods), raw_sym);
            let modifier = crate::config::modifier_of(raw_sym).is_some() || handle.modified_sym().is_modifier_key();
            if state.asking_for_shortcut() && pressed && !modifier {
                let held = Mods::from_state(mods);
                let taken = builtin(held, sym, raw_sym, false).is_some()
                    || state.config.lookup(held, raw_sym).or_else(|| state.config.lookup(held, sym)).is_some();
                state.shortcut_keys_pressed(trigger, types(sym), taken);
                return FilterResult::Intercept(Vec::new());
            }
            // An application's shortcut that went off before keeps its key
            // until let go.
            if (game || inhibited) && !pressed && state.holds_portal_key(keycode) {
                state.portal_shortcut_key(keycode, trigger, false);
                return FilterResult::Intercept(Vec::new());
            }
            if game {
                // The game takes every key, Super ones included, except
                // switching consoles, quitting and leaving game mode. Super
                // on its own, or switching windows (Alt+Tab), shows how to
                // leave.
                let held = Mods::from_state(mods);
                if let Some(command @ Command::Action(Action::Vt(_) | Action::Quit)) =
                    builtin(held, sym, raw_sym, false)
                    && pressed
                {
                    return FilterResult::Intercept(vec![command]);
                }
                let mut bound = held;
                if state.nested && bound.alt && !bound.logo {
                    bound.alt = false;
                    bound.logo = true;
                }
                let commands = state.config.lookup(bound, raw_sym).or_else(|| state.config.lookup(bound, sym));
                if pressed
                    && let Some(commands) = commands
                    && commands.iter().any(|command| matches!(command, Command::GameMode(_)))
                {
                    state.tap_armed = None;
                    return FilterResult::Intercept(commands.to_vec());
                }
                let cycles = |commands: &[Command]| {
                    commands.iter().any(|command| matches!(command, Command::Action(Action::Cycle(_))))
                };
                if pressed
                    && (commands.is_some_and(cycles)
                        || matches!(sym, keysyms::KEY_Tab | keysyms::KEY_ISO_Left_Tab) && held.alt)
                {
                    state.show_game_toast();
                }
                if state
                    .track_tap(pressed, raw_sym, held, TapFor::Game)
                    .is_some_and(|tap| tap.logo || (state.nested && tap.alt))
                {
                    state.show_game_toast();
                }
                if kept_release {
                    return FilterResult::Intercept(Vec::new());
                }
                return FilterResult::Forward;
            }
            if inhibited {
                // The focused window takes every key (a virtual machine or a
                // remote desktop), except switching consoles and quitting.
                // An X11 game with a keyboard grab also receives Super. Tapping
                // Super shows how to restore Tileception shortcuts.
                let tapped =
                    grabbed.then(|| state.track_tap(pressed, raw_sym, Mods::from_state(mods), TapFor::Grab)).flatten();
                if tapped.is_some_and(|tap| tap.logo || (state.nested && tap.alt)) {
                    state.show_grab_toast();
                }
                if !grabbed {
                    state.tap_armed = None;
                }
                if let Some(command @ Command::Action(Action::Vt(_) | Action::Quit)) =
                    builtin(Mods::from_state(mods), sym, raw_sym, false)
                    && pressed
                {
                    return FilterResult::Intercept(vec![command]);
                }
                if kept_release {
                    return FilterResult::Intercept(Vec::new());
                }
                return FilterResult::Forward;
            }
            if state.portal_shortcut_key(keycode, trigger, pressed) {
                return FilterResult::Intercept(Vec::new());
            }
            if let Some(tap) = state.track_tap(pressed, raw_sym, Mods::from_state(mods), TapFor::Desktop) {
                // The release still goes to the client, so it does not
                // think the modifier is stuck; the binding runs after.
                state.tap_fired = state.config.lookup(tap, TAP).map(<[Command]>::to_vec).unwrap_or_default();
            }
            if !pressed {
                return if kept_release { FilterResult::Intercept(Vec::new()) } else { FilterResult::Forward };
            }
            let mut held = Mods::from_state(mods);
            // Unmodified, so Super+Shift+1 is "1" and not "!".
            let raw = handle.raw_syms().first().map(|keysym| keysym.raw()).unwrap_or(sym);
            if let Some(command) =
                builtin(held, sym, raw, state.world.in_overview() && !state.launcher.open && state.power_menu.is_none())
            {
                return FilterResult::Intercept(vec![command]);
            }
            if state.feedback.is_some() {
                return FilterResult::Intercept(vec![Command::FeedbackKey(sym, held)]);
            }
            if state.password_prompt.is_some() {
                return FilterResult::Intercept(vec![Command::UpdatesKey(sym, held)]);
            }
            if state.power_menu.is_some() {
                // The menu takes every key while it is open.
                return FilterResult::Intercept(vec![Command::PowerMenuKey(sym)]);
            }
            if state.colour_pick.is_some() {
                return FilterResult::Intercept(vec![Command::ColourPickKey(sym, held)]);
            }
            if state.shot.is_some() {
                return FilterResult::Intercept(vec![Command::ShotKey(sym, held)]);
            }
            // Escape ends a presented area instead of reaching the program in it.
            if sym == keysyms::KEY_Escape && held == Mods::default() && state.end_zoom() {
                return FilterResult::Intercept(Vec::new());
            }
            // A popup given the keyboard with Super+Enter keeps it until a
            // button is chosen or Esc; other Super shortcuts give it back first.
            if state.notifications.answering.is_some() {
                let enter = matches!(sym, keysyms::KEY_Return | keysyms::KEY_KP_Enter);
                if !held.logo || enter {
                    return FilterResult::Intercept(vec![Command::NotificationKey(sym, held)]);
                }
                state.notifications.answering = None;
                state.force_keyboard_focus_sync();
            }
            // A layer surface with the keyboard (slurp) gets it over the panels.
            let panels = state.layer_focus.is_none();
            if panels && sym == keysyms::KEY_Escape && held == Mods::default() && state.close_tray() {
                return FilterResult::Intercept(Vec::new());
            }
            if panels && state.duck.typing() {
                // The duck's question, like the doctor's field: Super
                // shortcuts and keys that do not type still work.
                let mut bound = held;
                if state.nested && bound.alt && !bound.logo {
                    bound.alt = false;
                    bound.logo = true;
                }
                let commands = state.config.lookup(bound, raw).or_else(|| state.config.lookup(bound, sym));
                if bound.logo {
                    return FilterResult::Intercept(commands.map(<[Command]>::to_vec).unwrap_or_default());
                }
                if let Some(commands) = commands.filter(|matched| !matched.is_empty() && !types(sym)) {
                    return FilterResult::Intercept(commands.to_vec());
                }
                return FilterResult::Intercept(vec![Command::DuckKey(sym, Mods::from_state(mods))]);
            }
            // Before the welcome screen, which is the launcher too.
            if panels && state.popover_typing() && (!state.launcher.open || state.launcher.home) {
                // A popover with a field, such as the network's password,
                // has the keyboard while it is open; Super shortcuts and
                // keys that do not type still work.
                let mut bound = held;
                if state.nested && bound.alt && !bound.logo {
                    bound.alt = false;
                    bound.logo = true;
                }
                let commands = state.config.lookup(bound, raw).or_else(|| state.config.lookup(bound, sym));
                if bound.logo {
                    return FilterResult::Intercept(commands.map(<[Command]>::to_vec).unwrap_or_default());
                }
                if let Some(commands) = commands.filter(|matched| !matched.is_empty() && !types(sym)) {
                    return FilterResult::Intercept(commands.to_vec());
                }
                return FilterResult::Intercept(vec![Command::PopoverKey(sym, Mods::from_state(mods))]);
            }
            if panels && state.chip_popover_key(sym, held) {
                return FilterResult::Intercept(Vec::new());
            }
            if panels
                && state.notifications_keyboard()
                && (!state.launcher.open || state.launcher.home)
                && !(state.doctor.open && state.doctor.focused)
            {
                // The open panel has the keyboard; Super shortcuts and keys
                // that do not type still work.
                let mut bound = held;
                if state.nested && bound.alt && !bound.logo {
                    bound.alt = false;
                    bound.logo = true;
                }
                let commands = state.config.lookup(bound, raw).or_else(|| state.config.lookup(bound, sym));
                if bound.logo {
                    return FilterResult::Intercept(commands.map(<[Command]>::to_vec).unwrap_or_default());
                }
                if let Some(commands) = commands.filter(|matched| !matched.is_empty() && !types(sym)) {
                    return FilterResult::Intercept(commands.to_vec());
                }
                return FilterResult::Intercept(vec![Command::NotificationPanelKey(sym, Mods::from_state(mods))]);
            }
            if panels && state.launcher.open && state.launcher.home {
                // The welcome screen is the desktop: shortcuts still work,
                // and Esc closes the notification panel first.
                if sym == keysyms::KEY_Escape && held == Mods::default() && state.notifications.open {
                    state.close_notifications();
                    return FilterResult::Intercept(Vec::new());
                }
                let mut bound = held;
                if state.nested && bound.alt && !bound.logo {
                    bound.alt = false;
                    bound.logo = true;
                }
                if let Some(commands) = state.config.lookup(bound, raw).or_else(|| state.config.lookup(bound, sym)) {
                    return FilterResult::Intercept(commands.to_vec());
                }
            }
            if panels && state.launcher.open {
                // Bound keys the launcher has no use for (Print, volume,
                // media) still work while it is open.
                if !types(sym)
                    && let Some(commands) = state.config.lookup(held, raw).or_else(|| state.config.lookup(held, sym))
                    && !commands.is_empty()
                {
                    return FilterResult::Intercept(commands.to_vec());
                }
                return FilterResult::Intercept(vec![Command::LauncherKey(sym, Mods::from_state(mods))]);
            }
            if panels && state.doctor.open && state.doctor.focused {
                // Typing goes to the panel; Super shortcuts and keys that do
                // not type (Print, volume, media) still work.
                let mut bound = held;
                if state.nested && bound.alt && !bound.logo {
                    bound.alt = false;
                    bound.logo = true;
                }
                let commands = state.config.lookup(bound, raw).or_else(|| state.config.lookup(bound, sym));
                if bound.logo {
                    return FilterResult::Intercept(commands.map(<[Command]>::to_vec).unwrap_or_default());
                }
                if let Some(commands) = commands.filter(|matched| !matched.is_empty() && !types(sym)) {
                    return FilterResult::Intercept(commands.to_vec());
                }
                return FilterResult::Intercept(vec![Command::DoctorKey(sym, Mods::from_state(mods))]);
            }
            if sym == keysyms::KEY_Escape
                && held == Mods::default()
                && (state.close_calendar()
                    || state.close_minimap()
                    || state.close_updates_popover()
                    || state.close_chip_popover())
            {
                return FilterResult::Intercept(Vec::new());
            }
            if sym == keysyms::KEY_Escape
                && held == Mods::default()
                && (state.notifications.open || !state.selection.windows.is_empty())
            {
                state.close_notifications();
                state.selection.windows.clear();
                return FilterResult::Intercept(Vec::new());
            }
            if state.nested && held.alt && !held.logo {
                // The host desktop keeps Super for itself; Alt stands in.
                held.alt = false;
                held.logo = true;
            }
            match state.config.lookup(held, raw).or_else(|| state.config.lookup(held, sym)) {
                Some(commands) => FilterResult::Intercept(commands.to_vec()),
                None => FilterResult::Forward,
            }
        });
        if commands.is_none() {
            self.key_to_owner(code, key_state);
        } else if pressed {
            self.kept_keys.insert(keycode);
        }
        let tapped = std::mem::take(&mut self.tap_fired);
        let mut commands = commands.unwrap_or_default();
        if pressed && matches!(commands.as_slice(), [Command::Action(Action::ToggleDesk)]) {
            // A tap acts when let go; a hold peeks.
            self.desk_key_pressed(keycode);
            commands.clear();
        }
        let greeter_repeat = self.greeter_repeat.take();
        if !pressed {
            self.key_released(keycode, modifier);
            self.desk_key_released(keycode);
        } else if let Some(repeat) = greeter_repeat.or_else(|| Repeat::for_commands(&commands)) {
            self.start_key_repeat(keycode, repeat);
        } else {
            self.stop_key_repeat();
        }
        for command in commands.into_iter().chain(tapped) {
            if let Err(err) = self.execute(command) {
                tracing::warn!("{err}");
            }
        }
    }

    /// Whether the launcher gets the pointer here: all of it when opened on
    /// purpose; as the welcome screen only over itself and not under the
    /// notification panel. Never under an overlay layer surface.
    pub(crate) fn launcher_takes(&self, point: tileception_core::Point) -> bool {
        if self.overlay_under(point) {
            return false;
        }
        !self.launcher.home || (self.home_contains(point) && !self.notifications_contain(point))
    }

    /// Returns a tapped modifier if it is released without intervening input
    /// and still has the same recipient.
    fn track_tap(&mut self, pressed: bool, sym: u32, held: Mods, whose: TapFor) -> Option<Mods> {
        track_tap(&mut self.tap_armed, pressed, crate::config::modifier_of(sym), held, whose)
    }

    pub fn run(&mut self, action: Action) {
        let change = match action {
            Action::Undo | Action::Redo => return self.step_layout_changes(action == Action::Undo),
            Action::Resize(..) => self.world.focus().map(ChangeKind::ResizeStep),
            Action::Move(_) | Action::ToggleSplit | Action::ToggleFloat | Action::TogglePin | Action::Group => {
                Some(ChangeKind::Edit)
            }
            _ => None,
        };
        // While a drag changes the layout, this is part of its step.
        let change = change.filter(|_| !self.rearranging());
        if let Some(kind) = change {
            self.world.begin_change(kind, self.now());
        }
        self.run_action(action);
        if change.is_some() {
            self.world.commit_change(self.now());
        }
    }

    /// Undoes or redoes a change to the layout of the active area. Ignored
    /// while a drag or gesture holds on to parts of the layout.
    fn step_layout_changes(&mut self, back: bool) {
        if self.rearranging() || self.gesture_holds_layout() {
            return;
        }
        let now = self.now();
        if !(if back { self.world.undo(now) } else { self.world.redo(now) }) {
            return;
        }
        if let Some(window) = self.fullscreen {
            self.set_fullscreen(window, false);
        }
        // Super+D clears every area of a split screen, so all come back.
        for index in 0..self.area_count() {
            self.with_local_area(index, |state| state.world.bring_back_desk(now));
        }
        self.lay_out_areas();
        self.persist_layout();
    }

    /// Whether a drag or gesture is changing the layout.
    fn rearranging(&self) -> bool {
        self.gap_drag.is_some()
            || self.resize_drag.is_some()
            || self.move_drag.is_some()
            || self.gesture.as_ref().is_some_and(Gesture::resizes)
    }

    /// The user starts dragging something in the layout: until
    /// `end_layout_drag`, all that changes is one step to undo.
    fn begin_layout_drag(&mut self) {
        self.world.begin_change(ChangeKind::Edit, self.now());
    }

    /// Lets go of whatever is dragged in the layout where it is now.
    pub(crate) fn end_layout_drag(&mut self) {
        self.move_drag = None;
        self.resize_drag = None;
        self.gap_drag = None;
        self.world.commit_change(self.now());
    }

    /// Lets go of the divider or window edge being dragged, if any. A window
    /// being moved stays held.
    pub(crate) fn end_resize_drag(&mut self) {
        if self.resize_drag.take().is_some() | self.gap_drag.take().is_some() {
            self.world.commit_change(self.now());
        }
    }

    /// Ends a drag of a window that leaves this layout.
    pub(crate) fn drop_layout_drag_of(&mut self, window: WindowId) {
        let moved = self.move_drag.take_if(|drag| drag.window == window).is_some();
        let resized = self.resize_drag.take_if(|drag| drag.window == window).is_some();
        if moved || resized {
            self.world.cancel_change();
        }
    }

    fn run_action(&mut self, action: Action) {
        if let Action::Restore(Some(window)) = action
            && let Some(area) = self.area_for_window(window)
        {
            self.activate_area(&area);
        }
        if self.selection_action(action) {
            if action != Action::Close {
                self.persist_layout();
            }
            return;
        }
        let now = self.now();
        // Navigating leaves fullscreen; closing, spawning and VT switches do not.
        let keeps_fullscreen = matches!(
            action,
            Action::Close
                | Action::Quit
                | Action::Restart
                | Action::Spawn
                | Action::Vt(_)
                | Action::Fullscreen
                | Action::Resize(..)
                | Action::Lock
                | Action::PowerMenu
                | Action::Launcher
                | Action::Notifications
                | Action::ClearNotifications
                | Action::DoNotDisturb(_)
                | Action::NotificationMode(..)
        );
        if let (Some(window_id), false) = (self.fullscreen, keeps_fullscreen) {
            self.set_fullscreen(window_id, false);
        }
        tracing::debug!(?action, "action");
        match action {
            Action::Quit => self.loop_signal.stop(),
            Action::Restart => {
                self.restart = true;
                self.loop_signal.stop();
            }
            Action::Spawn => {
                let terminal = self.terminal.clone();
                let mut parts = terminal.split_whitespace();
                if let Some(cmd) = parts.next() {
                    let args: Vec<String> = parts.map(String::from).collect();
                    self.spawn(cmd, &args);
                }
            }
            Action::Close => self.close_focused(),
            Action::Overview => self.world.toggle_overview(now),
            Action::ExitOverview => self.world.exit_overview(now),
            Action::StepIn => self.world.step_in(None, now),
            Action::StepInPointer => {
                let point = tileception_core::Point::new(self.pointer.x, self.pointer.y);
                self.world.step_in(Some(point), now);
            }
            Action::Cycle(forward) => self.world.cycle(forward, now),
            Action::ToggleSplit => self.world.toggle_split(now),
            Action::Resize(width_delta, height_delta) => {
                self.world.resize_focused(width_delta, height_delta, now);
                self.grow_area_of_focus(width_delta);
            }
            Action::StepOut => self.world.step_out(now),
            Action::Neighbour(dir) => self.world.neighbour(dir, now),
            Action::Move(dir) => self.world.move_focused(dir, now),
            Action::Back => self.world.back(now),
            Action::Forward => self.world.forward(now),
            Action::Maximize => self.world.maximize(now),
            Action::ToggleDesk => self.toggle_desk(),
            Action::ToggleFloat => {
                if let Some(focused) = self.world.focus() {
                    self.world.toggle_float(focused, now);
                }
            }
            Action::TogglePin => {
                if let Some(focused) = self.world.focus() {
                    self.world.toggle_pin(focused, now);
                }
            }
            Action::DesktopSize => {
                if let Some(focused) = self.world.focus() {
                    self.toggle_desktop_size(&[focused]);
                }
            }
            Action::NextTab => self.world.cycle_tab(1),
            Action::PrevTab => self.world.cycle_tab(-1),
            // On a split screen, a saved view holds every area's view.
            Action::SaveView(slot) => self.save_view_everywhere(slot),
            Action::RecallView(slot) => {
                self.recall_view_everywhere(slot);
            }
            Action::Vt(vt_number) => self.change_vt(vt_number),
            Action::Lock => {
                self.lock_session(false);
            }
            Action::PowerMenu => self.shell_power_menu(),
            Action::Launcher => self.shell_launcher(),
            Action::Notifications => self.shell_notifications(),
            Action::ClearNotifications => self.clear_notifications(),
            Action::DoNotDisturb(None) => self.toggle_dnd(),
            Action::DoNotDisturb(Some(enabled)) => self.set_dnd(enabled),
            Action::NotificationMode(Some(mode), until) => self.set_notification_mode(mode, until),
            Action::NotificationMode(None, _) => self.next_notification_mode(),
            Action::Minimap => self.toggle_minimap(),
            Action::Group | Action::Undo | Action::Redo => {}
            Action::Minimize => {
                if let Some(window_id) = self.world.focus() {
                    self.minimize_window(window_id);
                }
            }
            Action::Restore(target) => {
                match target {
                    Some(window_id) => self.world.restore(window_id, now),
                    None => self.world.restore_last(now),
                };
            }
            Action::Fullscreen => {
                if let Some(window_id) = self.world.focus() {
                    let enable = self.fullscreen != Some(window_id);
                    self.set_fullscreen(window_id, enable);
                }
            }
        }
        self.apply_layout();
        if matches!(
            action,
            Action::Move(_)
                | Action::Resize(..)
                | Action::ToggleFloat
                | Action::TogglePin
                | Action::ToggleSplit
                | Action::SaveView(_)
                | Action::RecallView(_)
                | Action::NextTab
                | Action::PrevTab
                | Action::ToggleDesk
                | Action::Minimize
                | Action::Restore(_)
        ) {
            self.persist_layout();
        }
    }

    pub(crate) fn on_motion(&mut self, pos: Point<f64, Logical>, time: u32) {
        self.pointer = pos;
        if self.draws_lock_screen() {
            self.greeter_motion(pos.x, pos.y);
            return;
        }
        let point = tileception_core::Point::new(pos.x, pos.y);
        if !self.is_locked() && self.feedback.is_some() {
            self.feedback_motion(tileception_core::Point::new(pos.x, pos.y));
            let pointer = self.seat.get_pointer().expect("seat has a pointer");
            pointer.motion(self, None, &MotionEvent { location: pos, serial: SERIAL_COUNTER.next_serial(), time });
            pointer.frame(self);
            return;
        }
        // The area picker takes the pointer while it is open.
        if self.shot.is_some() {
            let pointer = self.seat.get_pointer().expect("seat has a pointer");
            pointer.motion(self, None, &MotionEvent { location: pos, serial: SERIAL_COUNTER.next_serial(), time });
            pointer.frame(self);
            self.shot_motion();
            return;
        }
        // The colour picker's magnifier follows the pointer; nothing else sees it.
        if self.colour_pick.is_some() {
            let pointer = self.seat.get_pointer().expect("seat has a pointer");
            pointer.motion(self, None, &MotionEvent { location: pos, serial: SERIAL_COUNTER.next_serial(), time });
            pointer.frame(self);
            self.colour_pick_moved();
            return;
        }
        if !self.is_locked() && self.password_prompt.is_some() {
            let pointer = self.seat.get_pointer().expect("seat has a pointer");
            pointer.motion(self, None, &MotionEvent { location: pos, serial: SERIAL_COUNTER.next_serial(), time });
            pointer.frame(self);
            self.schedule_render();
            return;
        }
        if !self.is_locked() && self.power_menu.is_none() && self.handoff_prompt_motion(pos) {
            let pointer = self.seat.get_pointer().expect("seat has a pointer");
            pointer.motion(self, None, &MotionEvent { location: pos, serial: SERIAL_COUNTER.next_serial(), time });
            pointer.frame(self);
            return;
        }
        if !self.is_locked() && self.power_menu.is_none() && self.tray.open && self.bar_motion(pos, time) {
            return;
        }
        // A popover lies over the welcome screen and the dashboard, so what
        // is being selected in its field comes before them.
        if !self.is_locked() && self.power_menu.is_none() && self.popover_field_drag(point) {
            let pointer = self.seat.get_pointer().expect("seat has a pointer");
            pointer.motion(self, None, &MotionEvent { location: pos, serial: SERIAL_COUNTER.next_serial(), time });
            pointer.frame(self);
            return;
        }
        // A held dashboard item follows the pointer; the plugins' surfaces
        // are left out until it is let go.
        if !self.is_locked() && self.dashboard_drag_motion(point) {
            self.dashboard_pointer_motion(point, time);
            return;
        }
        // A plugin's own surface on the dashboard takes the pointer there.
        if !self.is_locked() && self.dashboard_pointer_motion(point, time) {
            return;
        }
        if !self.is_locked() && self.launcher.open && self.launcher_takes(point) {
            self.launcher_motion(point);
            return;
        }
        if self.power_menu.is_some() {
            if let (Some(index), Some(menu)) = (self.power_action_at(pos.x, pos.y), self.power_menu.as_mut()) {
                menu.selected = index;
            }
            let pointer = self.seat.get_pointer().expect("seat has a pointer");
            pointer.motion(self, None, &MotionEvent { location: pos, serial: SERIAL_COUNTER.next_serial(), time });
            pointer.frame(self);
            return;
        }
        if self.is_locked() {
            let under = self.lock_surface_under(pos);
            let pointer = self.seat.get_pointer().expect("seat has a pointer");
            pointer.motion(self, under, &MotionEvent { location: pos, serial: SERIAL_COUNTER.next_serial(), time });
            pointer.frame(self);
            return;
        }
        if self.media.drag.is_some() {
            // A held slider follows the pointer even outside the panel.
            self.controls_drag(pos.x);
            return;
        }
        if self.panel.drag.is_some() {
            self.panel_drag(pos.x);
            return;
        }
        if self.panel.reorder.is_some() {
            // A held block header: dragged once past the threshold.
            self.panel_reorder_motion(point);
            if self.panel_reordering() {
                return;
            }
        }
        if self.duck_motion(point) || self.doctor_drag(point) || self.mode_field_drag(point) {
            let pointer = self.seat.get_pointer().expect("seat has a pointer");
            pointer.motion(self, None, &MotionEvent { location: pos, serial: SERIAL_COUNTER.next_serial(), time });
            pointer.frame(self);
            return;
        }
        if self.doctor_contains(point) {
            let pointer = self.seat.get_pointer().expect("seat has a pointer");
            pointer.motion(self, None, &MotionEvent { location: pos, serial: SERIAL_COUNTER.next_serial(), time });
            pointer.frame(self);
            return;
        }
        if self.notifications_contain(tileception_core::Point::new(pos.x, pos.y)) {
            let pointer = self.seat.get_pointer().expect("seat has a pointer");
            pointer.motion(self, None, &MotionEvent { location: pos, serial: SERIAL_COUNTER.next_serial(), time });
            pointer.frame(self);
            return;
        }
        if self.bar_motion(pos, time) {
            return;
        }
        if self.strip_motion(pos, time) {
            return;
        }
        let now = self.now();
        if self.selection.anchor.is_some() {
            self.selection_motion(tileception_core::Point::new(pos.x, pos.y));
            return;
        }
        if let Some((index, last)) = self.outputs.boundary_drag {
            if self.move_area_boundary(index, pos.x - last) {
                self.outputs.boundary_drag = Some((index, pos.x));
            }
            return;
        }
        if let Some(mut drag) = self.gap_drag {
            let delta = if drag.horizontal { pos.x - drag.last.x } else { pos.y - drag.last.y };
            if self.world.resize_gap(drag.split, drag.index, delta, now) {
                drag.last = pos;
                self.gap_drag = Some(drag);
                self.apply_layout();
            }
            return;
        }
        if let Some(press) = self.pending_press {
            let moved = (pos.x - press.position.x).hypot(pos.y - press.position.y);
            if let (Some(window), true) = (press.window, moved > DRAG_THRESHOLD) {
                self.pending_press = None;
                self.start_move_drag(window, press.position);
            }
        }
        if let Some(mut drag) = self.resize_drag {
            let (mut delta_x, mut delta_y) = (pos.x - drag.last.x, pos.y - drag.last.y);
            match drag.edge.map(|side| side.axis()) {
                Some(LayoutAxis::Horizontal) => delta_y = 0.0,
                Some(LayoutAxis::Vertical) => delta_x = 0.0,
                None => {}
            }
            // Against the gap between areas, the window moves that gap.
            if let Some(index) = self.area_boundary_beside(drag.window, drag.side_x) {
                self.move_area_boundary(index, delta_x);
                delta_x = 0.0;
            }
            self.world.resize_window(drag.window, drag.side_x, delta_x, drag.side_y, delta_y, now);
            drag.last = pos;
            self.resize_drag = Some(drag);
            self.apply_layout();
            let pointer = self.seat.get_pointer().expect("seat has a pointer");
            pointer.motion(self, None, &MotionEvent { location: pos, serial: SERIAL_COUNTER.next_serial(), time });
            pointer.frame(self);
            return;
        }
        if let Some(mut drag) = self.move_drag {
            if drag.free {
                // Floating windows move freely, as themselves.
                if let Some(rect) = self.world.float_rect(drag.window) {
                    let moved = tileception_core::Rect::new(
                        rect.x + pos.x - drag.last.x,
                        rect.y + pos.y - drag.last.y,
                        rect.w,
                        rect.h,
                    );
                    self.world.set_float_rect(drag.window, moved);
                    self.apply_layout();
                }
                drag.last = pos;
            } else {
                let drop_point = tileception_core::Point::new(pos.x, pos.y);
                drag.target = self.world.drop_target(drop_point, drag.window, self.world.view(now));
            }
            self.move_drag = Some(drag);
            let pointer = self.seat.get_pointer().expect("seat has a pointer");
            pointer.motion(self, None, &MotionEvent { location: pos, serial: SERIAL_COUNTER.next_serial(), time });
            pointer.frame(self);
            return;
        }
        if self.pointer_to_owner_in_area(pos, time) {
            return;
        }
        let motion = self.pointer_motion_in_area(pos);
        let pointer = self.seat.get_pointer().expect("seat has a pointer");
        pointer.motion(
            self,
            motion.focus,
            &MotionEvent { location: motion.location, serial: SERIAL_COUNTER.next_serial(), time },
        );
        // Smithay's grab coordinates are client-scaled, but the seat's global
        // location remains on screen for compositor drags and handoff.
        pointer.set_location(pos);
        pointer.frame(self);
    }

    /// A client asked to be moved from its own title bar.
    pub fn begin_title_drag(&mut self, window: WindowId) {
        if self.move_away(window) {
            return;
        }
        if self.move_drag.is_none() && !self.world.in_overview() {
            self.world.focus_window(window, self.now());
            self.apply_layout();
            let position = self.pointer;
            self.start_move_drag(window, position);
        }
    }

    /// Picks a window up so it follows the pointer as a picture.
    pub(crate) fn start_move_drag(&mut self, window: WindowId, position: Point<f64, Logical>) {
        let now = self.now();
        let screen = self.world.screen();
        let shown =
            self.drawn_windows(now).into_iter().find(|drawn| drawn.window_id == window).map(|drawn| drawn.content);
        let (grab, size) = match shown {
            Some(content) if content.w > 0.0 && content.h > 0.0 => {
                let grab = (
                    ((position.x - content.x) / content.w).clamp(0.0, 1.0),
                    ((position.y - content.y) / content.h).clamp(0.0, 1.0),
                );
                let scale = (DRAG_PICTURE * screen.w / content.w).min(DRAG_PICTURE * screen.h / content.h).min(1.0);
                (grab, (content.w * scale, content.h * scale))
            }
            // A tab that is not on show: a picture of a typical size.
            _ => ((0.5, 0.1), (DRAG_PICTURE * screen.w, DRAG_PICTURE * screen.h)),
        };
        // A pinned window moves as a picture, as a tiled one does, to drop it anywhere.
        let free = self.world.tree().is_floating(window) && !self.world.in_overview() && !self.world.is_pinned(window);
        self.begin_layout_drag();
        self.move_drag = Some(MoveDrag { window, grab, size, target: None, free, last: position });
    }

    /// Whether a release belongs to a program that saw the press: the
    /// pointer's grab began with this button over one of its surfaces, and
    /// no drag of ours took the press over.
    fn release_owed_to_program(&self, button: u32) -> bool {
        let Some(pointer) = self.seat.get_pointer() else { return false };
        let program_press =
            pointer.grab_start_data().is_some_and(|start| start.button == button && start.focus.is_some());
        program_press
            && self.move_drag.is_none()
            && self.resize_drag.is_none()
            && self.gap_drag.is_none()
            && self.outputs.boundary_drag.is_none()
            && self.selection.anchor.is_none()
            && self.pending_press.is_none()
    }

    pub(crate) fn on_button(&mut self, button: u32, state: ButtonState, time: u32) {
        self.tap_armed = None;
        match state {
            ButtonState::Pressed => self.buttons_held.insert(button),
            ButtonState::Released => self.buttons_held.remove(&button),
        };
        // A program that saw the press sees the release, even when something
        // of ours opened over it in between. The screen share picker opens
        // while a browser's "Entire Screen" tab is still held down; without
        // the release the browser keeps the button down, and the next click
        // only lets go of it.
        if state == ButtonState::Released && !self.draws_lock_screen() && self.release_owed_to_program(button) {
            let pointer = self.seat.get_pointer().expect("seat has a pointer");
            pointer.button(self, &ButtonEvent { button, state, serial: SERIAL_COUNTER.next_serial(), time });
            pointer.frame(self);
            return;
        }
        // A game's clicks are its own, with Super or the drag modifier held
        // too: none of Tileception's window gestures.
        if self.game_has_pointer() {
            let pointer = self.seat.get_pointer().expect("seat has a pointer");
            pointer.button(self, &ButtonEvent { button, state, serial: SERIAL_COUNTER.next_serial(), time });
            pointer.frame(self);
            return;
        }
        // Before the shell's buttons capture the press, so a click on one in
        // the panel gives the panel the keyboard too.
        if state == ButtonState::Pressed && button == BTN_LEFT {
            self.notifications_press(tileception_core::Point::new(self.pointer.x, self.pointer.y));
        }
        if !self.is_locked() && button == BTN_MIDDLE && self.shell_middle_button(state == ButtonState::Pressed) {
            return;
        }
        if !self.is_locked() && button == BTN_LEFT && self.shell_pointer_button(state == ButtonState::Pressed) {
            self.schedule_render();
            return;
        }
        if !self.is_locked() && self.feedback.is_some() {
            if button == BTN_LEFT && state == ButtonState::Pressed {
                let point = tileception_core::Point::new(self.pointer.x, self.pointer.y);
                if let Some(target) = self.feedback_pointer_target(point)
                    && target.on_press()
                {
                    target.activate(self, point);
                }
            }
            if button == BTN_LEFT && state == ButtonState::Released {
                self.feedback_release();
            }
            return;
        }
        // The password prompt is modal: clicks beside its buttons do nothing.
        if !self.is_locked() && self.password_prompt.is_some() {
            return;
        }
        // A held slider lets go wherever the button comes up.
        if state == ButtonState::Released && button == BTN_LEFT && (self.controls_release() || self.panel_release()) {
            return;
        }
        if self.draws_lock_screen() {
            match (button, state) {
                (BTN_LEFT, ButtonState::Pressed) => self.greeter_click(self.pointer.x, self.pointer.y),
                (BTN_LEFT, ButtonState::Released) => self.greeter_release(),
                (BTN_MIDDLE, ButtonState::Pressed) => self.greeter_middle_click(),
                _ => {}
            }
            return;
        }
        let serial = SERIAL_COUNTER.next_serial();
        let pointer = self.seat.get_pointer().expect("seat has a pointer");
        if self.is_locked() {
            pointer.button(self, &ButtonEvent { button, state, serial, time });
            pointer.frame(self);
            return;
        }
        if self.shot.is_some() {
            self.shot_button(button, state == ButtonState::Pressed);
            return;
        }
        if self.colour_pick.is_some() {
            // A left click picks; any other button cancels.
            if state == ButtonState::Pressed {
                if button == BTN_LEFT { self.finish_colour_pick() } else { self.cancel_colour_pick() }
            }
            return;
        }
        if state == ButtonState::Pressed && self.power_menu.is_none() && !self.launcher.open {
            // Clicking into another area of a split screen makes it the active
            // one; another machine's window there is looked up again in it.
            if self.activate_area_under_pointer() {
                self.pointer_to_owner(self.pointer, time);
            }
        }
        let pointer_at = tileception_core::Point::new(self.pointer.x, self.pointer.y);
        if self.power_menu.is_none() && self.handoff_prompt_button(button, state == ButtonState::Pressed) {
            return;
        }
        if self.power_menu.is_none()
            && (self.tray.open || self.chip_popover_open() || state == ButtonState::Released)
            && self.bar_button(button, state == ButtonState::Pressed)
        {
            return;
        }
        if state == ButtonState::Released && button == BTN_LEFT && self.dashboard_release() {
            return;
        }
        if !self.is_locked()
            && self.dashboard_has_pointer()
            && self.dashboard_pointer_button(button, state == ButtonState::Pressed, time)
        {
            return;
        }
        if self.launcher.open && state == ButtonState::Released && button == BTN_LEFT {
            self.launcher_release();
        }
        // A press beside the welcome screen closes the dashboard's list of
        // what can be added, and does nothing more.
        if self.launcher.open
            && self.launcher.home
            && state == ButtonState::Pressed
            && !self.launcher_takes(pointer_at)
            && self.dashboard_close_adding()
        {
            return;
        }
        if self.launcher.open && self.launcher_takes(pointer_at) {
            if state == ButtonState::Pressed && button == BTN_LEFT {
                self.launcher_click(pointer_at);
            }
            return;
        }
        if self.power_menu.is_some() {
            // A click picks a button; a click anywhere else closes the menu.
            if state == ButtonState::Pressed {
                match self.power_action_at(self.pointer.x, self.pointer.y) {
                    Some(index) => self.activate_power_item(index),
                    None => self.close_power_menu(),
                }
            }
            return;
        }
        let now = self.now();
        let point = tileception_core::Point::new(self.pointer.x, self.pointer.y);
        if state == ButtonState::Released && button == BTN_LEFT && (self.controls_release() || self.panel_release()) {
            return;
        }
        // A held duck lets go wherever the button comes up.
        if state == ButtonState::Released && self.duck_pressed() && self.duck_button(button == BTN_LEFT, false, point) {
            return;
        }
        if state == ButtonState::Released && button == BTN_LEFT && (self.doctor_release() || self.mode_field_release())
        {
            return;
        }
        if state == ButtonState::Pressed && button == BTN_LEFT && self.doctor_press(point) {
            return;
        }
        // A release over a panel still ends what began elsewhere: a drag of
        // ours, or a press a program is waiting to see let go.
        let ends_elsewhere = state == ButtonState::Released
            && (self.selection.anchor.is_some()
                || self.outputs.boundary_drag.is_some()
                || self.gap_drag.is_some()
                || self.resize_drag.is_some()
                || self.move_drag.is_some()
                || self.pending_press.is_some()
                || pointer.is_grabbed());
        if !ends_elsewhere {
            if self.doctor_contains(point) {
                return;
            }
            if self.notifications_contain(point) {
                if state == ButtonState::Pressed && button == BTN_LEFT {
                    self.notification_click(point);
                }
                return;
            }
        }
        if self.move_drag.is_none() && self.duck_button(button == BTN_LEFT, state == ButtonState::Pressed, point) {
            return;
        }
        if self.move_drag.is_none() && self.bar_button(button, state == ButtonState::Pressed) {
            return;
        }
        if self.move_drag.is_none() && self.strip_button(button, state == ButtonState::Pressed) {
            return;
        }

        if state == ButtonState::Released {
            if let Some(anchor) = self.selection.anchor.take() {
                if (point.x - anchor.x).hypot(point.y - anchor.y) < DRAG_THRESHOLD {
                    // A click, not a box: keep the selection as it was before the press,
                    // toggling the window under a Super+Shift click.
                    self.selection.windows = std::mem::take(&mut self.selection.additive);
                    let mods = self.seat.get_keyboard().expect("seat has a keyboard").modifier_state();
                    if mods.shift && mods.logo {
                        let toggled = self.tab_at(anchor, now).or_else(|| {
                            self.drawn_windows(now)
                                .into_iter()
                                .find(|drawn| drawn.content.contains(anchor))
                                .map(|drawn| drawn.window_id)
                        });
                        if let Some(window) = toggled {
                            self.toggle_selection(window);
                        }
                        return;
                    }
                }
                if self.world.in_overview() && (point.x - anchor.x).hypot(point.y - anchor.y) < DRAG_THRESHOLD {
                    self.world.click_in_overview(anchor, now);
                    self.apply_layout();
                }
                return;
            }
            if self.outputs.boundary_drag.take().is_some() {
                return;
            }
            if self.gap_drag.is_some() || self.resize_drag.is_some() {
                self.end_layout_drag();
                self.persist_layout();
                return;
            }
            if let Some(drag) = self.move_drag.take() {
                if let Some(target) = drag.target {
                    self.world.apply_drop(drag.window, target, now);
                }
                self.end_layout_drag();
                self.apply_layout();
                self.persist_layout();
                // A title bar drag began with a press the client saw; close it.
                pointer.button(self, &ButtonEvent { button, state, serial, time });
                pointer.frame(self);
                return;
            }
            if let Some(press) = self.pending_press.take() {
                if self.world.in_overview() {
                    let press_point = tileception_core::Point::new(press.position.x, press.position.y);
                    self.world.click_in_overview(press_point, now);
                    self.apply_layout();
                }
                return;
            }
        }

        let over_layer = {
            use smithay::wayland::shell::wlr_layer::Layer;
            self.layer_surface_under(self.pointer, &[Layer::Overlay, Layer::Top]).is_some()
        };
        let drag_held = {
            let keyboard = self.seat.get_keyboard().expect("seat has a keyboard");
            Mods::from_state(&keyboard.modifier_state()).has(self.config.drag_mod)
        };
        if state == ButtonState::Pressed && button == BTN_RIGHT && drag_held && !pointer.is_grabbed() && !over_layer {
            // Modifier + right drag resizes from the nearest corner.
            if let Some(shown) = self.drawn_windows(now).into_iter().find(|candidate| candidate.content.contains(point))
            {
                self.world.focus_window(shown.window_id, now);
                self.apply_layout();
                let centre = shown.content.center();
                let side_x = if point.x < centre.x { Side::Left } else { Side::Right };
                let side_y = if point.y < centre.y { Side::Top } else { Side::Bottom };
                self.begin_layout_drag();
                self.resize_drag =
                    Some(ResizeDrag { window: shown.window_id, side_x, side_y, edge: None, last: self.pointer });
                return;
            }
        }
        if state == ButtonState::Pressed && button == BTN_LEFT && !pointer.is_grabbed() && !over_layer {
            let drawn = self.drawn_windows(now);
            let under = drawn.iter().find(|candidate| candidate.content.contains(point)).copied();
            let mods = self.seat.get_keyboard().expect("seat has a keyboard").modifier_state();
            let tab = self.tab_at(point, now);
            let overview = self.world.in_overview();
            // Super+Shift: a click toggles the window, a drag selects with a box.
            // In Overview a drag from empty space also selects with a box.
            if (mods.shift && mods.logo) || (overview && under.is_none() && tab.is_none()) {
                self.selection.anchor = Some(point);
                self.selection.additive = if mods.shift { self.selection.windows.clone() } else { Default::default() };
                return;
            }
            // Shift+click selects tabs and previews; on a live window it belongs
            // to the program, for example to extend a text selection.
            if mods.shift
                && (tab.is_some() || under.is_some_and(|candidate| !candidate.live))
                && let Some(window) = tab.or(under.map(|drawn| drawn.window_id))
            {
                self.toggle_selection(window);
                return;
            }
            if !mods.shift {
                self.selection.windows.clear();
            }
            // The gap between areas of a split screen moves like any other.
            if let Some(index) = self.area_boundary_at(self.pointer) {
                self.outputs.boundary_drag = Some((index, self.pointer.x));
                return;
            }
            if overview {
                // Dragging a window in Overview moves it; a click zooms in.
                self.pending_press =
                    Some(PendingPress { position: self.pointer, window: under.map(|drawn| drawn.window_id) });
                return;
            }

            // A click during an animation ends it.
            if self.world.is_animating(now) {
                self.world.finish_animation();
            }
            // The gap beside a pinned window resizes its strip; the gap
            // between two pinned along an edge moves their boundary.
            if let Some((window, side)) = self.world.pin_edge_at(point) {
                self.begin_layout_drag();
                self.resize_drag =
                    Some(ResizeDrag { window, side_x: side, side_y: side, edge: Some(side), last: self.pointer });
                return;
            }
            if let Some(drag) = self.gap_at(self.pointer) {
                self.begin_layout_drag();
                self.gap_drag = Some(drag);
                return;
            }
            if let Some(tab) = self.tab_at(point, now) {
                self.world.focus_window(tab, now);
                self.apply_layout();
                self.pending_press = Some(PendingPress { position: self.pointer, window: Some(tab) });
                return;
            }
            let Some(shown) = under else {
                pointer.button(self, &ButtonEvent { button, state, serial, time });
                pointer.frame(self);
                return;
            };
            if self.world.focus() != Some(shown.window_id) {
                self.world.focus_window(shown.window_id, now);
                self.apply_layout();
            }
            if drag_held {
                self.start_move_drag(shown.window_id, self.pointer);
                return;
            }
            if !shown.live {
                // A click on a preview only focuses it.
                return;
            }
        }
        if self.button_to_owner(button, state) {
            return;
        }
        pointer.button(self, &ButtonEvent { button, state, serial, time });
        pointer.frame(self);
    }

    /// The window whose tab is under a point.
    pub(crate) fn tab_at(&self, point: tileception_core::Point, now: f64) -> Option<WindowId> {
        if self.float_covers(point) {
            return None;
        }
        let strip =
            self.world.tab_strips(self.world.view(now)).into_iter().find(|tab_strip| tab_strip.rect.contains(point))?;
        let index = ((point.x - strip.rect.x) / strip.rect.w * strip.views.len() as f64) as usize;
        strip.views.get(index.min(strip.views.len() - 1)).copied()
    }

    pub(crate) fn on_axis(&mut self, event: &AxisInput) {
        self.ui_pressed = None;
        if self.draws_lock_screen() {
            return;
        }
        if !self.is_locked() && self.feedback.is_some() {
            let amount = event.amount(Axis::Vertical).or_else(|| event.amount_v120(Axis::Vertical)).unwrap_or(0.0);
            if amount != 0.0 {
                self.feedback_scroll(if amount > 0.0 { 1 } else { -1 });
            }
            return;
        }
        // The password prompt and the area picker take the wheel from what is under them.
        if !self.is_locked() && (self.password_prompt.is_some() || self.shot.is_some()) {
            return;
        }
        let point = tileception_core::Point::new(self.pointer.x, self.pointer.y);
        let card = !(self.launcher.open && !self.launcher.home && self.launcher_takes(point))
            && self.bar_card_at(point)
            && self.bar_takes(point);
        if !self.is_locked() && self.power_menu.is_none() && (self.tray.open || card) {
            let notches = event
                .amount_v120(Axis::Vertical)
                .map(|v120| v120 / 120.0)
                .or_else(|| event.amount(Axis::Vertical).map(|amount| amount / 50.0))
                .unwrap_or(0.0);
            self.bar_scroll(notches);
            return;
        }
        if !self.is_locked() && self.power_menu.is_none() {
            let notches = event
                .amount_v120(Axis::Vertical)
                .or_else(|| event.amount_v120(Axis::Horizontal))
                .map(|v120| v120 / 120.0)
                .or_else(|| {
                    event.amount(Axis::Vertical).or_else(|| event.amount(Axis::Horizontal)).map(|amount| amount / 50.0)
                })
                .unwrap_or(0.0);
            if self.strip_scroll(notches) {
                return;
            }
        }
        if self.launcher.open && !self.is_locked() && !self.dashboard_has_pointer() && self.launcher_takes(point) {
            if let Some(value) = event.amount(Axis::Vertical).or_else(|| event.amount_v120(Axis::Vertical))
                && value != 0.0
            {
                self.launcher_scroll(if value > 0.0 { 1 } else { -1 });
            }
            return;
        }
        if !self.is_locked() && self.doctor_contains(point) {
            let amount = event.amount(Axis::Vertical).or_else(|| event.amount_v120(Axis::Vertical)).unwrap_or(0.0);
            if amount != 0.0 {
                self.doctor_scroll(if amount > 0.0 { 1.0 } else { -1.0 });
            }
            return;
        }
        if !self.is_locked() && self.notifications.open && self.notifications_contain(point) {
            let discrete = event.amount_v120(Axis::Vertical).is_some() && event.source() == AxisSource::Wheel;
            let amount = event.amount(Axis::Vertical).or_else(|| event.amount_v120(Axis::Vertical)).unwrap_or(0.0);
            if amount != 0.0 && self.controls_scroll(point, amount, discrete) {
                return;
            }
            if amount != 0.0 {
                let layout = self.panel_controls().plugins;
                if self.panel_level_scroll(&layout, point, amount, discrete) {
                    return;
                }
            }
            if amount != 0.0 {
                self.notification_scroll(if amount > 0.0 { 1 } else { -1 });
            }
            return;
        }
        if !self.is_locked() && self.bar_takes(point) {
            // In notches: a wheel step is one, smooth scrolling adds up to one.
            let notches = event
                .amount_v120(Axis::Vertical)
                .map(|v120| v120 / 120.0)
                .or_else(|| event.amount(Axis::Vertical).map(|amount| amount / 50.0))
                .unwrap_or(0.0);
            self.bar_scroll(notches);
            return;
        }
        self.tap_armed = None;
        if !self.is_locked() && self.wheel_binding(event) {
            return;
        }
        if self.scroll_to_owner(event) {
            return;
        }
        self.deliver_axis(event);
    }

    /// Scrolling for the program under the pointer.
    pub(crate) fn deliver_axis(&mut self, event: &AxisInput) {
        let source = event.source();
        let pointer = self.seat.get_pointer().expect("seat has a pointer");
        let scale = if !self.is_locked() && matches!(source, AxisSource::Finger | AxisSource::Continuous) {
            pointer.current_focus().map(|surface| self.pointer_scale_in_areas(&surface)).unwrap_or((1.0, 1.0))
        } else {
            (1.0, 1.0)
        };
        let amount = |axis| event.amount(axis).unwrap_or_else(|| event.amount_v120(axis).unwrap_or(0.0) * 15.0 / 120.0);
        let horizontal = amount(Axis::Horizontal) / scale.0;
        let vertical = amount(Axis::Vertical) / scale.1;
        let mut frame = AxisFrame::new(event.time_msec()).source(source);
        if horizontal != 0.0 {
            frame = frame.value(Axis::Horizontal, horizontal);
            if let Some(v120) = event.amount_v120(Axis::Horizontal) {
                frame = frame.v120(Axis::Horizontal, v120 as i32);
            }
        }
        if vertical != 0.0 {
            frame = frame.value(Axis::Vertical, vertical);
            if let Some(v120) = event.amount_v120(Axis::Vertical) {
                frame = frame.v120(Axis::Vertical, v120 as i32);
            }
        }
        if source == AxisSource::Finger {
            if event.amount(Axis::Horizontal) == Some(0.0) {
                frame = frame.stop(Axis::Horizontal);
            }
            if event.amount(Axis::Vertical) == Some(0.0) {
                frame = frame.stop(Axis::Vertical);
            }
        }
        if !self.is_locked() && self.dashboard_has_pointer() {
            self.dashboard_pointer_axis(frame);
            return;
        }
        pointer.axis(self, frame);
        pointer.frame(self);
    }

    /// Runs a binding like `Super+WheelUp`. Returns whether the scroll was
    /// taken: scrolling along an axis with a binding for the held modifiers
    /// never reaches the client, but the other axis still does, so binding
    /// `Shift+WheelDown` leaves a tilt wheel's Shift scrolling alone.
    fn wheel_binding(&mut self, event: &AxisInput) -> bool {
        // A game's scrolling is its own, with Super held too.
        if self.game_has_pointer() {
            return false;
        }
        let keyboard = self.seat.get_keyboard().expect("seat has a keyboard");
        let mut held = Mods::from_state(&keyboard.modifier_state());
        if held == Mods::default() {
            return false;
        }
        if self.nested && held.alt && !held.logo {
            held.alt = false;
            held.logo = true;
        }
        let bound = |keysym| self.config.lookup(held, keysym).is_some();
        let vertical = bound(WHEEL_UP) || bound(WHEEL_DOWN);
        let horizontal = bound(WHEEL_LEFT) || bound(WHEEL_RIGHT);
        if !vertical && !horizontal {
            return false;
        }
        let moves = |axis| event.amount(axis).or_else(|| event.amount_v120(axis)).is_some_and(|value| value != 0.0);
        let (taken_horizontal, taken_vertical) =
            (horizontal && moves(Axis::Horizontal), vertical && moves(Axis::Vertical));
        if !taken_horizontal && !taken_vertical {
            return false;
        }
        // The axis without a binding scrolls the client as usual.
        if moves(Axis::Horizontal) != taken_horizontal || moves(Axis::Vertical) != taken_vertical {
            self.deliver_axis(&AxisInput {
                horizontal: event.horizontal.filter(|_| !taken_horizontal),
                horizontal_v120: event.horizontal_v120.filter(|_| !taken_horizontal),
                vertical: event.vertical.filter(|_| !taken_vertical),
                vertical_v120: event.vertical_v120.filter(|_| !taken_vertical),
                ..*event
            });
        }
        // A binding acts where the pointer is, as a click there would.
        self.activate_area_under_pointer();
        // Natural scrolling turns the touchpad around for content, not for
        // bindings: Super with two fingers up still steps in.
        let sign =
            if self.config.file.touchpad.natural_scroll && event.source() == AxisSource::Finger { -1.0 } else { 1.0 };
        // One notch of a wheel is 120; smooth scrolling adds up to a step.
        let notch = |axis| {
            sign * event
                .amount_v120(axis)
                .map(|v120| v120 / 120.0)
                .unwrap_or_else(|| event.amount(axis).unwrap_or(0.0) / 50.0)
        };
        if taken_horizontal {
            self.wheel_accum.0 += notch(Axis::Horizontal);
        }
        if taken_vertical {
            self.wheel_accum.1 += notch(Axis::Vertical);
        }
        let mut keys = Vec::new();
        while self.wheel_accum.1 <= -1.0 {
            self.wheel_accum.1 += 1.0;
            keys.push(WHEEL_UP);
        }
        while self.wheel_accum.1 >= 1.0 {
            self.wheel_accum.1 -= 1.0;
            keys.push(WHEEL_DOWN);
        }
        while self.wheel_accum.0 <= -1.0 {
            self.wheel_accum.0 += 1.0;
            keys.push(WHEEL_LEFT);
        }
        while self.wheel_accum.0 >= 1.0 {
            self.wheel_accum.0 -= 1.0;
            keys.push(WHEEL_RIGHT);
        }
        for key in keys {
            for command in self.config.lookup(held, key).map(<[Command]>::to_vec).unwrap_or_default() {
                if let Err(err) = self.execute(command) {
                    tracing::warn!("{err}");
                }
            }
        }
        true
    }

    /// The client surface under a point, for live windows only.
    pub(crate) fn surface_under(&self, pos: Point<f64, Logical>) -> Option<(WlSurface, Point<f64, Logical>)> {
        use smithay::wayland::shell::wlr_layer::Layer;
        if let Some(hit) = self.layer_surface_under(pos, &[Layer::Overlay, Layer::Top]) {
            return Some(hit);
        }
        if let Some(hit) = self.window_surface_under(pos) {
            return Some(hit);
        }
        self.layer_surface_under(pos, &[Layer::Bottom, Layer::Background])
    }

    /// The scale of a local window surface, including its popups/subsurfaces.
    pub(crate) fn pointer_surface_scale(&self, surface: &WlSurface) -> Option<(f64, f64)> {
        for overlay in &self.x11_overlays {
            if overlay.wl_surface().as_ref() == Some(surface) {
                return self.overlay_transform(overlay).map(|(_, scale)| scale);
            }
        }
        for drawn in self.drawn_windows(self.now()) {
            let Some(window) = self.windows.get(&drawn.window_id) else { continue };
            let mut contains = false;
            window.with_surfaces(|candidate, _| contains |= candidate == surface);
            if contains {
                return Some(drawn.scale);
            }
        }
        None
    }

    /// Use a virtual surface origin so Smithay delivers client-local pixels.
    /// An implicit grab retains its press origin, so its motion must also be
    /// expressed relative to the press using the grabbed window's scale.
    pub(crate) fn scaled_pointer_motion(&self, pos: Point<f64, Logical>, grab_scale: (f64, f64)) -> ClientMotion {
        self.scaled_motion_of(self.seat.get_pointer().as_ref(), pos, grab_scale)
    }

    /// [`Tileception::scaled_pointer_motion`] for any seat's pointer: the
    /// agent's has grabs of its own.
    pub(crate) fn scaled_motion_of(
        &self,
        pointer: Option<&smithay::input::pointer::PointerHandle<Self>>,
        pos: Point<f64, Logical>,
        grab_scale: (f64, f64),
    ) -> ClientMotion {
        let mut under = self.surface_under(pos);
        let mut location = pos;
        if let Some(start) = pointer.and_then(|pointer| pointer.grab_start_data())
            && start.focus.is_some()
        {
            location = start.location
                + Point::from(((pos.x - start.location.x) / grab_scale.0, (pos.y - start.location.y) / grab_scale.1));
            if let Some((_, origin)) = under.as_mut() {
                *origin += location - pos;
            }
        }
        ClientMotion { focus: under, location }
    }

    fn window_surface_under(&self, pos: Point<f64, Logical>) -> Option<(WlSurface, Point<f64, Logical>)> {
        for overlay in self.x11_overlays.iter().rev() {
            if self.handoff.windows.overlay_is_away(overlay) {
                continue;
            }
            let Some((origin, scale)) = self.overlay_transform(overlay) else { continue };
            let local = Point::from(((pos.x - origin.x) / scale.0, (pos.y - origin.y) / scale.1));
            if let Some(surface) = overlay.wl_surface() {
                let hit = smithay::desktop::utils::under_from_surface_tree(
                    &surface,
                    local,
                    (0, 0),
                    smithay::desktop::WindowSurfaceType::ALL,
                );
                if let Some((hit_surface, loc)) = hit {
                    return Some((hit_surface, pos - (local - loc.to_f64())));
                }
            }
        }
        let point = tileception_core::Point::new(pos.x, pos.y);
        let now = self.now();
        let drawn = self.drawn_windows(now);
        // Menus may reach outside their window's tile.
        for shown in drawn.iter().filter(|candidate| candidate.live) {
            let Some(window) = self.windows.get(&shown.window_id) else { continue };
            let local =
                Point::from(((pos.x - shown.origin.x) / shown.scale.0, (pos.y - shown.origin.y) / shown.scale.1));
            if let Some((hit_surface, loc)) = window.surface_under(local, smithay::desktop::WindowSurfaceType::POPUP) {
                return Some((hit_surface, pos - (local - loc.to_f64())));
            }
        }
        let shown = drawn.iter().find(|candidate| candidate.content.contains(point))?;
        if !shown.live {
            return None;
        }
        let window = self.windows.get(&shown.window_id)?;
        let local = Point::from(((pos.x - shown.origin.x) / shown.scale.0, (pos.y - shown.origin.y) / shown.scale.1));
        window
            .surface_under(local, smithay::desktop::WindowSurfaceType::ALL)
            .map(|(hit_surface, loc)| (hit_surface, pos - (local - loc.to_f64())))
    }

    /// Whether a floating window is drawn over this point. Dividers and tab
    /// strips under it are out of reach: the click belongs to the window.
    pub(crate) fn float_covers(&self, point: tileception_core::Point) -> bool {
        self.drawn_windows(self.now())
            .iter()
            .any(|drawn| drawn.role == tileception_core::WindowRole::Floating && drawn.content.contains(point))
    }

    /// The split boundary under a point, if any, for dragging gaps.
    pub(crate) fn gap_at(&self, pos: Point<f64, Logical>) -> Option<GapDrag> {
        let point = tileception_core::Point::new(pos.x, pos.y);
        // A floating window of the area beside may reach over this one.
        if self.float_covers(point) || self.float_area_at(point).is_some() {
            return None;
        }
        let view = self.world.target_view();
        let tree = self.world.tree();
        let reach = self.world.settings.gap / 2.0 + 4.0;
        for split in tree.subtree(tree.root()) {
            let Node::Split { axis, children, .. } = tree.node(split) else { continue };
            for index in 0..children.len().saturating_sub(1) {
                let (Some(first_rect), Some(_)) =
                    (self.world.node_rect(children[index], view), self.world.node_rect(children[index + 1], view))
                else {
                    continue;
                };
                let hit = match axis {
                    LayoutAxis::Horizontal => {
                        (pos.x - first_rect.right()).abs() <= reach
                            && pos.y >= first_rect.y
                            && pos.y < first_rect.bottom()
                    }
                    LayoutAxis::Vertical => {
                        (pos.y - first_rect.bottom()).abs() <= reach
                            && pos.x >= first_rect.x
                            && pos.x < first_rect.right()
                    }
                };
                if hit {
                    return Some(GapDrag { split, index, last: pos, horizontal: *axis == LayoutAxis::Horizontal });
                }
            }
        }
        None
    }
}

/// Pointer delivery in client pixels, with a virtual surface origin.
pub(crate) struct ClientMotion {
    pub focus: Option<(WlSurface, Point<f64, Logical>)>,
    pub location: Point<f64, Logical>,
}

/// One scroll step, from a local pointer or from another machine.
#[derive(Clone, Copy)]
pub(crate) struct AxisInput {
    pub source: AxisSource,
    pub time: u32,
    pub horizontal: Option<f64>,
    pub vertical: Option<f64>,
    pub horizontal_v120: Option<f64>,
    pub vertical_v120: Option<f64>,
}

impl AxisInput {
    fn from_event<I: InputBackend>(event: &I::PointerAxisEvent) -> AxisInput {
        AxisInput {
            source: event.source(),
            time: event.time_msec(),
            horizontal: event.amount(Axis::Horizontal),
            vertical: event.amount(Axis::Vertical),
            horizontal_v120: event.amount_v120(Axis::Horizontal),
            vertical_v120: event.amount_v120(Axis::Vertical),
        }
    }

    fn source(&self) -> AxisSource {
        self.source
    }

    fn time_msec(&self) -> u32 {
        self.time
    }

    fn amount(&self, axis: Axis) -> Option<f64> {
        match axis {
            Axis::Horizontal => self.horizontal,
            Axis::Vertical => self.vertical,
        }
    }

    fn amount_v120(&self, axis: Axis) -> Option<f64> {
        match axis {
            Axis::Horizontal => self.horizontal_v120,
            Axis::Vertical => self.vertical_v120,
        }
    }
}

/// Where a modifier-only tap goes: the desktop, a window in game mode or
/// an X11 game with a keyboard grab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TapFor {
    /// Tileception's own tap bindings, such as Super for the launcher.
    Desktop,
    /// A game in game mode received the press. The tap shows its notice.
    Game,
    /// An X11 game with an active keyboard grab received the press.
    Grab,
}

/// Tracks a modifier-only press in `armed`. Returns the modifier if it is
/// released with no intervening input and still has the same recipient.
/// If a game releases the keyboard before Super comes up, ignore the tap
/// instead of running the desktop binding.
fn track_tap(
    armed: &mut Option<(Mods, TapFor)>,
    pressed: bool,
    this: Option<Mods>,
    held: Mods,
    whose: TapFor,
) -> Option<Mods> {
    match (pressed, this) {
        // The held count includes this key. It must be the only key down.
        (true, Some(modifier)) if held == modifier || held == Mods::default() => *armed = Some((modifier, whose)),
        (true, _) => *armed = None,
        (false, Some(modifier)) if armed.is_some_and(|(tapped, _)| tapped == modifier) => {
            let for_this = armed.take().is_some_and(|(_, pressed_for)| pressed_for == whose);
            return for_this.then_some(modifier);
        }
        (false, _) => {}
    }
    None
}

/// Keys that work whatever the config says.
pub(crate) fn builtin(held: Mods, sym: u32, raw: u32, in_overview: bool) -> Option<Command> {
    let plain = held == Mods::default();
    if in_overview && plain && sym == keysyms::KEY_Escape {
        return Some(Command::Action(Action::ExitOverview));
    }
    if in_overview && plain && sym == keysyms::KEY_Return {
        return Some(Command::Action(Action::StepIn));
    }
    if (keysyms::KEY_XF86Switch_VT_1..=keysyms::KEY_XF86Switch_VT_12).contains(&sym) {
        return Some(Command::Action(Action::Vt((sym - keysyms::KEY_XF86Switch_VT_1 + 1) as i32)));
    }
    if held.ctrl && held.alt {
        if (keysyms::KEY_F1..=keysyms::KEY_F12).contains(&raw) {
            return Some(Command::Action(Action::Vt((raw - keysyms::KEY_F1 + 1) as i32)));
        }
        if raw == keysyms::KEY_BackSpace || sym == keysyms::KEY_Terminate_Server {
            return Some(Command::Action(Action::Quit));
        }
    }
    None
}

/// Whether a key is one the Doctor's or the launcher's text field uses: text,
/// or editing and moving around in it. Everything else may run its shortcut.
fn types(sym: u32) -> bool {
    use keysyms::*;
    let editing = [
        KEY_Return,
        KEY_KP_Enter,
        KEY_BackSpace,
        KEY_Delete,
        KEY_Tab,
        KEY_ISO_Left_Tab,
        KEY_Escape,
        KEY_Left,
        KEY_Right,
        KEY_Up,
        KEY_Down,
        KEY_Home,
        KEY_End,
        KEY_Page_Up,
        KEY_Page_Down,
        KEY_Insert,
    ];
    editing.contains(&sym)
        || smithay::input::keyboard::Keysym::new(sym).key_char().is_some_and(|character| !character.is_control())
}

#[cfg(test)]
mod tests {
    use super::{TapFor, track_tap};
    use crate::config::Mods;

    const SUPER: Mods = Mods { logo: true, ctrl: false, alt: false, shift: false };

    #[test]
    fn a_modifier_pressed_and_let_go_on_its_own_is_a_tap() {
        let mut armed = None;
        assert_eq!(track_tap(&mut armed, true, Some(SUPER), SUPER, TapFor::Desktop), None);
        assert_eq!(track_tap(&mut armed, false, Some(SUPER), SUPER, TapFor::Desktop), Some(SUPER));
        assert_eq!(armed, None);
    }

    #[test]
    fn another_key_in_between_is_no_tap() {
        let mut armed = None;
        track_tap(&mut armed, true, Some(SUPER), SUPER, TapFor::Desktop);
        track_tap(&mut armed, true, None, SUPER, TapFor::Desktop);
        assert_eq!(track_tap(&mut armed, false, Some(SUPER), SUPER, TapFor::Desktop), None);
    }

    #[test]
    fn super_pressed_for_a_grabbing_game_is_no_tap_on_the_desktop() {
        // The game got the press and let go of its grab before the release.
        let mut armed = None;
        track_tap(&mut armed, true, Some(SUPER), SUPER, TapFor::Grab);
        assert_eq!(track_tap(&mut armed, false, Some(SUPER), SUPER, TapFor::Desktop), None);
        assert_eq!(armed, None);
        // The same for a game whose game mode ended, and the other way round.
        track_tap(&mut armed, true, Some(SUPER), SUPER, TapFor::Game);
        assert_eq!(track_tap(&mut armed, false, Some(SUPER), SUPER, TapFor::Desktop), None);
        track_tap(&mut armed, true, Some(SUPER), SUPER, TapFor::Desktop);
        assert_eq!(track_tap(&mut armed, false, Some(SUPER), SUPER, TapFor::Grab), None);
    }

    #[test]
    fn a_tap_for_a_game_still_shows_its_notice() {
        let mut armed = None;
        track_tap(&mut armed, true, Some(SUPER), SUPER, TapFor::Grab);
        assert_eq!(track_tap(&mut armed, false, Some(SUPER), SUPER, TapFor::Grab), Some(SUPER));
    }
}
