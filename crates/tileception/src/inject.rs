//! Pretend input for scripted tests: `tileception msg pointer/click/scroll/key/keydown/type/gesture/touch`.
//! Keys and clicks take the same path as real ones. Only headless or nested,
//! so a script can never drive a real session.

use std::time::{Duration, Instant};

use smithay::{
    backend::input::{ButtonState, KeyState},
    input::keyboard::{Keycode, xkb},
    reexports::calloop::{
        RegistrationToken,
        timer::{TimeoutAction, Timer},
    },
    utils::{Logical, Point},
};

use crate::Tileception;

pub(crate) const BTN_LEFT: u32 = 0x110;
pub(crate) const BTN_RIGHT: u32 = 0x111;
pub(crate) const BTN_MIDDLE: u32 = 0x112;

#[derive(Debug, Clone, PartialEq)]
pub enum Inject {
    /// Moves the pointer.
    Pointer(f64, f64),
    /// Moves the pointer by this much, as a mouse does: past a screen edge
    /// linked to another machine, and on there.
    Motion(f64, f64),
    /// Presses and lets go of a button, after moving there when given.
    Click { position: Option<(f64, f64)>, button: u32 },
    /// Presses or lets go of a button, as a mouse does: held, it drags.
    Button { button: u32, pressed: bool },
    /// Scrolls the wheel by this many notches. Positive values scroll down
    /// or, with `horizontal`, right.
    Scroll { notches: f64, horizontal: bool },
    /// A key combination such as `Super+slash` or `Return`, let go at once
    /// or after `hold` milliseconds, as a held key is (Super+D peeks).
    Key { combo: String, hold: Option<u32> },
    /// Holds a key down (`Alt`, `Super`, `a`) until it is let go, so a
    /// script can Alt+drag.
    HoldKey { key: String, pressed: bool },
    /// Types text, with Shift where a character needs it.
    Type(String),
    /// A touchpad gesture (`Super+Pinch2In`), or a touchscreen one
    /// (`TouchSwipe3Left`, `TouchEdgeTop`) around the pointer. A touchpad
    /// gesture goes `amount` times the distance a binding needs (2 unless
    /// given); with `hold` the fingers stay down until `gesture lift`, and
    /// the same gesture again moves them on to a new amount.
    Gesture { mods: crate::config::Mods, gesture: crate::gestures::GestureKey, amount: f64, hold: bool },
    /// Lifts the fingers of a held touchpad gesture.
    GestureLift,
    /// One finger on the touchscreen: a tap, or a drag to a second point.
    Touch { from: (f64, f64), target: (f64, f64) },
    /// One touch event per frame for a numbered finger. A press or move
    /// carries a position. A release only needs the finger number.
    Finger { finger: u32, down: bool, position: Option<(f64, f64)> },
}

/// Keys held down until a timer releases them.
pub(crate) struct TimedHold {
    held: Vec<Keycode>,
    key: Keycode,
    /// Whether they are held on the agent's keyboard rather than the person's.
    agent: bool,
    until: Instant,
    timer: RegistrationToken,
}

pub fn parse(verb: &str, rest: &str) -> Result<Inject, String> {
    let args: Vec<&str> = rest.split_whitespace().collect();
    let number = |arg: &str| arg.parse::<f64>().map_err(|_| format!("{verb}: {arg:?} is not a number"));
    match verb {
        "pointer" => match args[..] {
            [x_arg, y_arg] => Ok(Inject::Pointer(number(x_arg)?, number(y_arg)?)),
            _ => Err("pointer needs x and y".into()),
        },
        "motion" => match args[..] {
            [x_arg, y_arg] => Ok(Inject::Motion(number(x_arg)?, number(y_arg)?)),
            _ => Err("motion needs dx and dy".into()),
        },
        "press" | "release" => {
            let button = match args[..] {
                [] | ["left"] => BTN_LEFT,
                ["right"] => BTN_RIGHT,
                ["middle"] => BTN_MIDDLE,
                _ => return Err(format!("{verb} takes left, right or middle")),
            };
            Ok(Inject::Button { button, pressed: verb == "press" })
        }
        "click" => {
            let (position, button) = match args[..] {
                [] => (None, "left"),
                [button_name] => (None, button_name),
                [x_arg, y_arg] => (Some((number(x_arg)?, number(y_arg)?)), "left"),
                [x_arg, y_arg, button_name] => (Some((number(x_arg)?, number(y_arg)?)), button_name),
                _ => return Err("click takes [x y] [left|right|middle]".into()),
            };
            let button = match button {
                "left" => BTN_LEFT,
                "right" => BTN_RIGHT,
                "middle" => BTN_MIDDLE,
                other => return Err(format!("click: no button {other:?}")),
            };
            Ok(Inject::Click { position, button })
        }
        "scroll" => match args[..] {
            [notches] => Ok(Inject::Scroll { notches: number(notches)?, horizontal: false }),
            [notches, "horizontal"] => Ok(Inject::Scroll { notches: number(notches)?, horizontal: true }),
            _ => Err("scroll needs a number of notches, below 0 for up, and horizontal for sideways".into()),
        },
        "key" => match args[..] {
            [combo] => Ok(Inject::Key { combo: combo.to_string(), hold: None }),
            [combo, "hold", millis] => {
                let millis = millis.strip_suffix("ms").unwrap_or(millis);
                let millis =
                    millis.parse::<u32>().map_err(|_| format!("key: hold needs milliseconds, not {millis:?}"))?;
                Ok(Inject::Key { combo: combo.to_string(), hold: Some(millis) })
            }
            [] => Err("key needs a key, such as Return or Super+slash".into()),
            _ => Err("key takes a key, such as Super+slash, and optionally hold <ms>".into()),
        },
        "keydown" | "keyup" => match args[..] {
            [key] => Ok(Inject::HoldKey { key: key.to_string(), pressed: verb == "keydown" }),
            _ => Err(format!("{verb} needs one key, such as Alt or Shift")),
        },
        "type" => Ok(Inject::Type(rest.to_string())),
        "touch" => match args[..] {
            [verb @ ("down" | "move"), finger, x_arg, y_arg] => Ok(Inject::Finger {
                finger: finger.parse().map_err(|_| format!("touch: invalid finger number {finger:?}"))?,
                down: verb == "down",
                position: Some((number(x_arg)?, number(y_arg)?)),
            }),
            ["up", finger] => Ok(Inject::Finger {
                finger: finger.parse().map_err(|_| format!("touch: invalid finger number {finger:?}"))?,
                down: false,
                position: None,
            }),
            [x_arg, y_arg] => {
                Ok(Inject::Touch { from: (number(x_arg)?, number(y_arg)?), target: (number(x_arg)?, number(y_arg)?) })
            }
            [x_arg, y_arg, target_x_arg, target_y_arg] => Ok(Inject::Touch {
                from: (number(x_arg)?, number(y_arg)?),
                target: (number(target_x_arg)?, number(target_y_arg)?),
            }),
            _ => Err("touch: use x y to tap, x y x2 y2 to drag, down <finger> <x> <y>, \
                      move <finger> <x> <y> or up <finger>"
                .into()),
        },
        "gesture" if args[..] == ["lift"] => Ok(Inject::GestureLift),
        "gesture" => {
            let (combo, options) = args.split_first().ok_or("gesture needs a gesture, such as Swipe3Left")?;
            let (held, name) = combo.rsplit_once('+').unwrap_or(("", combo));
            let mods = match held {
                "" => crate::config::Mods::default(),
                held => crate::config::parse_combo(&format!("{held}+space"))?.0,
            };
            let gesture = crate::gestures::parse_gesture(name, true)
                .ok_or("gesture needs a gesture, such as Swipe3Left, Super+Pinch2In or TouchEdgeTop")??;
            let (amount, hold) = match options {
                [] => (2.0, false),
                ["hold"] => (2.0, true),
                [amount] => (number(amount)?, false),
                [amount, "hold"] => (number(amount)?, true),
                _ => return Err("gesture takes a gesture, then an amount and hold if wanted".into()),
            };
            if amount < 0.0 {
                return Err("gesture: the amount cannot be below 0".into());
            }
            Ok(Inject::Gesture { mods, gesture, amount, hold })
        }
        _ => Err(format!("unknown input command {verb:?}")),
    }
}

/// The left-hand key for a modifier's short name (`Super`, `Alt`), if it is one.
pub(crate) fn modifier_key(name: &str) -> Option<&'static str> {
    match name.to_ascii_lowercase().as_str() {
        "super" | "logo" | "win" => Some("Super_L"),
        "shift" => Some("Shift_L"),
        "ctrl" | "control" => Some("Control_L"),
        "alt" => Some("Alt_L"),
        _ => None,
    }
}

/// A key by its xkb name, ignoring case when the exact name is unknown.
pub(crate) fn keysym(name: &str) -> xkb::Keysym {
    let sym = xkb::keysym_from_name(name, xkb::KEYSYM_NO_FLAGS);
    if sym.raw() == 0 { xkb::keysym_from_name(name, xkb::KEYSYM_CASE_INSENSITIVE) } else { sym }
}

/// The key (and whether Shift is needed) that gives a keysym, in a keymap
/// compiled like the seat's.
pub(crate) struct Keys {
    keymap: xkb::Keymap,
}

impl Keys {
    pub(crate) fn new(keyboard: &crate::config::Keyboard) -> Option<Keys> {
        let (model, layout, variant, options) = keyboard.names();
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let keymap =
            xkb::Keymap::new_from_names(&context, "", &model, &layout, &variant, options, xkb::KEYMAP_COMPILE_NO_FLAGS)
                .or_else(|| {
                    xkb::Keymap::new_from_names(&context, "", "", "us", "", None, xkb::KEYMAP_COMPILE_NO_FLAGS)
                })?;
        Some(Keys { keymap })
    }

    fn find(&self, sym: xkb::Keysym) -> Option<(Keycode, bool)> {
        self.locate(sym, 0, 2).map(|(code, level)| (code, level == 1))
    }

    /// Resolves a key combination such as `ctrl+s` or `Return` into held
    /// modifier keycodes and the final keycode, adding Shift when required.
    pub(crate) fn combo(&self, combo: &str) -> Result<(Vec<Keycode>, Keycode), String> {
        let mut parts: Vec<&str> = combo.split('+').map(str::trim).collect();
        let key = parts.pop().ok_or("empty key")?;
        let mut held = Vec::new();
        for modifier in parts {
            let name = modifier_key(modifier).ok_or_else(|| format!("unknown modifier {modifier:?}"))?;
            held.push(self.find(xkb::keysym_from_name(name, xkb::KEYSYM_NO_FLAGS)).ok_or(name)?.0);
        }
        // A modifier on its own, such as a tap of Super, by its key's name.
        let name = modifier_key(key).unwrap_or(key);
        let (code, shift) = self.find(keysym(name)).ok_or_else(|| format!("no key gives {key:?}"))?;
        if shift && held.is_empty() {
            held.extend(self.find(xkb::Keysym::Shift_L).map(|shift_key| shift_key.0));
        }
        Ok((held, code))
    }

    /// The keys that type `text`, one press per character, with Shift held
    /// where a character needs it.
    pub(crate) fn typing(&self, text: &str) -> Result<Vec<(Vec<Keycode>, Keycode)>, String> {
        let shift = self.find(xkb::Keysym::Shift_L).map(|shift_key| shift_key.0);
        text.chars()
            .map(|character| {
                let sym = xkb::utf32_to_keysym(character as u32);
                let (code, shifted) = self.find(sym).ok_or_else(|| format!("no key types {character:?}"))?;
                let held: Vec<Keycode> = if shifted { shift.into_iter().collect() } else { Vec::new() };
                Ok((held, code))
            })
            .collect()
    }

    /// The key that gives a keysym in `layout`, and the shift level it is on,
    /// looking at the first `levels`: 1 is Shift, 2 AltGr, 3 both.
    pub(crate) fn locate(&self, sym: xkb::Keysym, layout: u32, levels: u32) -> Option<(Keycode, u32)> {
        let (min, max) = (self.keymap.min_keycode().raw(), self.keymap.max_keycode().raw());
        // Unshifted first, so "a" is not typed as Shift+A.
        for level in 0..levels {
            for raw in min..=max {
                let code = Keycode::new(raw);
                if level < self.keymap.num_levels_for_key(code, layout)
                    && self.keymap.key_get_syms_by_level(code, layout, level).contains(&sym)
                {
                    return Some((code, level));
                }
            }
        }
        None
    }
}

impl Tileception {
    pub fn inject(&mut self, input: Inject) -> Result<(), String> {
        if self.headless.is_none() && !self.nested {
            return Err("pretend input only works headless or nested".into());
        }
        self.pretend(input)
    }

    /// Input on the person's seat, as theirs is: for scripts headless or
    /// nested, and for an agent the person allowed where its own seat
    /// cannot go (`computer_seat.rs`).
    pub(crate) fn pretend(&mut self, input: Inject) -> Result<(), String> {
        let time = (self.now() * 1000.0) as u32;
        // This machine's own input, as a device's would be when it stays here.
        if self.handoff.forwarding.is_none() {
            self.used_here();
            if matches!(
                input,
                Inject::Pointer(..)
                    | Inject::Motion(..)
                    | Inject::Click { .. }
                    | Inject::Button { .. }
                    | Inject::Scroll { .. }
            ) {
                self.mouse_used();
            }
        }
        match input {
            Inject::Pointer(x_pos, y_pos) => {
                let pos = self.zoom_absolute((x_pos, y_pos).into());
                self.inject_motion(pos.x, pos.y, time);
            }
            Inject::Motion(right, down) => {
                if !self.forward_message(tileception_handoff::Message::Motion { right, down }) {
                    let delta = (right, down).into();
                    let pos = self.zoom_relative(delta);
                    // Like a mouse: a lock holds the pointer still, and
                    // programs that read raw motion get it either way.
                    if let Some(pos) = self.constrained_motion(delta, delta, u64::from(time) * 1000, pos) {
                        self.inject_motion(pos.x, pos.y, time);
                    }
                }
            }
            Inject::Click { position, button } => {
                if let Some((x_pos, y_pos)) = position {
                    let pos = self.zoom_absolute((x_pos, y_pos).into());
                    self.inject_motion(pos.x, pos.y, time);
                }
                for pressed in [true, false] {
                    if !self.forward_message(tileception_handoff::Message::Button { button, pressed }) {
                        let state = if pressed { ButtonState::Pressed } else { ButtonState::Released };
                        self.on_button(button, state, time + u32::from(!pressed));
                    }
                }
            }
            Inject::Button { button, pressed } => {
                if !self.forward_message(tileception_handoff::Message::Button { button, pressed })
                    && self.handoff.held.button(tileception_handoff::Source::Local, button, pressed)
                {
                    let state = if pressed { ButtonState::Pressed } else { ButtonState::Released };
                    self.on_button(button, state, time);
                }
            }
            Inject::Key { combo, hold } => {
                let keys = Keys::new(&self.config.file.keyboard).ok_or("no keymap")?;
                let (held, code) = keys.combo(&combo)?;
                match hold {
                    None => self.tap(&held, code, time),
                    Some(millis) => self.hold(held, code, millis, time),
                }
            }
            Inject::HoldKey { key, pressed } => {
                let keys = Keys::new(&self.config.file.keyboard).ok_or("no keymap")?;
                let name = modifier_key(&key).unwrap_or(&key);
                let (code, _) = keys.find(keysym(name)).ok_or_else(|| format!("no key gives {key:?}"))?;
                let state = if pressed { KeyState::Pressed } else { KeyState::Released };
                self.handle_key(code, state, time);
            }
            Inject::Type(text) => {
                let keys = Keys::new(&self.config.file.keyboard).ok_or("no keymap")?;
                for (index, (held, code)) in keys.typing(&text)?.into_iter().enumerate() {
                    self.tap(&held, code, time + 4 * index as u32);
                }
            }
            Inject::Gesture { mods, gesture: crate::gestures::GestureKey::Pad(fingers, motion), amount, hold } => {
                self.inject_gesture(mods, fingers, motion, amount, hold, time)
            }
            Inject::Gesture { gesture, .. } => self.inject_touch_gesture(gesture, time),
            Inject::GestureLift => self.gesture_end(false, time),
            Inject::Touch { from, target } => self.inject_touch(from, target, time),
            Inject::Finger { finger, down, position } => self.inject_finger(finger, down, position, time),
            // As a wheel reports it: 120ths of a notch, and 15 pixels a notch.
            Inject::Scroll { notches, horizontal } => {
                let (pixels, v120) = (Some(notches * 15.0), Some(notches * 120.0));
                self.on_axis(&crate::input::AxisInput {
                    source: smithay::backend::input::AxisSource::Wheel,
                    time,
                    horizontal: if horizontal { pixels } else { None },
                    vertical: if horizontal { None } else { pixels },
                    horizontal_v120: if horizontal { v120 } else { None },
                    vertical_v120: if horizontal { None } else { v120 },
                })
            }
        }
        Ok(())
    }

    fn inject_motion(&mut self, x_pos: f64, y_pos: f64, time: u32) {
        if self.handoff.forwarding.is_some()
            || self.handoff_cross(tileception_handoff::Source::Local, (x_pos, y_pos).into())
        {
            return;
        }
        let pos: Point<f64, Logical> = self.desktop_motion((x_pos, y_pos).into());
        self.shake_motion(pos);
        self.on_motion(pos, time);
        self.activate_constraint_under();
    }

    /// Holds `held` and presses `key`, then lets go of both after `millis`
    /// milliseconds without holding up the compositor meanwhile.
    fn hold(&mut self, held: Vec<Keycode>, key: Keycode, millis: u32, time: u32) {
        for modifier in &held {
            self.handle_key(*modifier, KeyState::Pressed, time);
        }
        self.handle_key(key, KeyState::Pressed, time + 1);
        self.let_go_later(held, key, millis, false);
    }

    /// Releases `key`, then `held`, after `millis` milliseconds without
    /// blocking the compositor: on the agent's keyboard when `agent`, else on
    /// the person's. Leaves the hold in `Computer::timed_hold`, so a run that
    /// ends early can end it too.
    pub(crate) fn let_go_later(&mut self, held: Vec<Keycode>, key: Keycode, millis: u32, agent: bool) {
        let wait = Duration::from_millis(u64::from(millis));
        let keys = held.clone();
        let inserted = self.loop_handle.insert_source(Timer::from_duration(wait), move |_, _, state| {
            state.let_go(&keys, key, agent);
            TimeoutAction::Drop
        });
        match inserted {
            Ok(timer) => {
                self.computer.timed_hold = Some(TimedHold { held, key, agent, until: Instant::now() + wait, timer });
            }
            Err(error) => tracing::warn!("could not time the held key: {error}"),
        }
    }

    fn let_go(&mut self, held: &[Keycode], key: Keycode, agent: bool) {
        if agent {
            self.computer_let_go(held, key);
            return;
        }
        let time = (self.now() * 1000.0) as u32;
        self.handle_key(key, KeyState::Released, time);
        for modifier in held.iter().rev() {
            self.handle_key(*modifier, KeyState::Released, time + 1);
        }
    }

    /// Releases a timed hold now. One whose time is up is left to its timer,
    /// so a key the person pressed since is not released as well.
    pub(crate) fn end_timed_hold(&mut self, hold: TimedHold) {
        if Instant::now() < hold.until {
            self.loop_handle.remove(hold.timer);
            self.let_go(&hold.held, hold.key, hold.agent);
        }
    }

    /// Holds `held`, presses and lets go of `key`, then lets go of `held`.
    fn tap(&mut self, held: &[Keycode], key: Keycode, time: u32) {
        for modifier in held {
            self.handle_key(*modifier, KeyState::Pressed, time);
        }
        self.handle_key(key, KeyState::Pressed, time + 1);
        self.handle_key(key, KeyState::Released, time + 2);
        for modifier in held.iter().rev() {
            self.handle_key(*modifier, KeyState::Released, time + 3);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_input_commands() {
        assert_eq!(parse("pointer", "10 20"), Ok(Inject::Pointer(10.0, 20.0)));
        assert_eq!(parse("click", ""), Ok(Inject::Click { position: None, button: BTN_LEFT }));
        assert_eq!(parse("click", "5 6 right"), Ok(Inject::Click { position: Some((5.0, 6.0)), button: BTN_RIGHT }));
        assert_eq!(parse("key", "Super+slash"), Ok(Inject::Key { combo: "Super+slash".into(), hold: None }));
        assert_eq!(parse("key", "Super+d hold 600"), Ok(Inject::Key { combo: "Super+d".into(), hold: Some(600) }));
        assert_eq!(parse("key", "Super+d hold 600ms"), Ok(Inject::Key { combo: "Super+d".into(), hold: Some(600) }));
        assert!(parse("key", "Super+d hold").is_err());
        assert!(parse("key", "Super+d hold soon").is_err());
        assert!(parse("key", "Super+d Return").is_err());
        assert_eq!(parse("scroll", "-2"), Ok(Inject::Scroll { notches: -2.0, horizontal: false }));
        assert_eq!(parse("scroll", "3 horizontal"), Ok(Inject::Scroll { notches: 3.0, horizontal: true }));
        assert!(parse("scroll", "").is_err());
        assert_eq!(parse("type", "make gaps smaller"), Ok(Inject::Type("make gaps smaller".into())));
        assert!(parse("pointer", "1").is_err());
        assert!(parse("key", " ").is_err());
        assert_eq!(parse("keydown", "Alt"), Ok(Inject::HoldKey { key: "Alt".into(), pressed: true }));
        assert_eq!(parse("keyup", "Alt"), Ok(Inject::HoldKey { key: "Alt".into(), pressed: false }));
        assert!(parse("keydown", "").is_err());
        let logo = crate::config::Mods { logo: true, ..Default::default() };
        assert_eq!(
            parse("gesture", "Super+Pinch2In"),
            Ok(Inject::Gesture {
                mods: logo,
                gesture: crate::gestures::GestureKey::Pad(2, crate::gestures::Motion::In),
                amount: 2.0,
                hold: false,
            })
        );
        assert!(parse("gesture", "Super+t").is_err());
        assert_eq!(
            parse("gesture", "TouchPinch2Out"),
            Ok(Inject::Gesture {
                mods: Default::default(),
                gesture: crate::gestures::GestureKey::Touch(2, crate::gestures::Motion::Out),
                amount: 2.0,
                hold: false,
            })
        );
        assert_eq!(
            parse("gesture", "Swipe3Left 0.5 hold"),
            Ok(Inject::Gesture {
                mods: Default::default(),
                gesture: crate::gestures::GestureKey::Pad(3, crate::gestures::Motion::Left),
                amount: 0.5,
                hold: true,
            })
        );
        assert_eq!(parse("gesture", "lift"), Ok(Inject::GestureLift));
        assert!(parse("gesture", "Swipe3Left -1").is_err());
        assert!(parse("gesture", "Swipe3Left 1 2").is_err());
        assert_eq!(parse("touch", "1 2"), Ok(Inject::Touch { from: (1.0, 2.0), target: (1.0, 2.0) }));
        assert!(parse("touch", "1 2 3").is_err());
        let finger = |down, position| Ok(Inject::Finger { finger: 1, down, position });
        assert_eq!(parse("touch", "down 1 2 3"), finger(true, Some((2.0, 3.0))));
        assert_eq!(parse("touch", "move 1 2 3"), finger(false, Some((2.0, 3.0))));
        assert_eq!(parse("touch", "up 1"), finger(false, None));
        assert!(parse("touch", "down 1").is_err());
    }

    #[test]
    fn finds_keys_for_symbols() {
        let keys =
            Keys::new(&crate::config::Keyboard { layout: Some("us".into()), ..Default::default() }).expect("us keymap");
        let (small, a_shift) = keys.find(xkb::utf32_to_keysym('a' as u32)).expect("a");
        let (big, big_shift) = keys.find(xkb::utf32_to_keysym('A' as u32)).expect("A");
        assert_eq!((small, a_shift, big_shift), (big, false, true));
        assert!(keys.find(xkb::utf32_to_keysym('?' as u32)).is_some_and(|found| found.1));
        assert!(keys.find(xkb::Keysym::Return).is_some());
    }
}
