//! Game mode: while a game has the keyboard, Tileception's own Super
//! bindings step aside so Super and its combinations reach the game.
//!
//! Super+Caps Lock (the `game-mode` command) switches it for the focused
//! window. It also comes on by itself, whichever launcher started the game:
//! when the focused game goes fullscreen or locks the pointer, or when any
//! fullscreen window locks the pointer and hides the cursor for mouse-look.
//! Tileception shortcuts resume when the game loses keyboard focus. Game mode
//! stays with the window until it closes or, if enabled automatically, stops
//! playing.
//!
//! Strong signals identify a game (see [`Verdict`]). They include a window rule,
//! the Wayland game content type, the program or its launcher ([`identify`]),
//! a game-specific library ([`crate::game_engines`]) and Feral GameMode
//! registration ([`crate::feral_gamemode`]). Weak signals include Unity, SDL
//! or OpenAL in the process and an X11 compositor bypass request. They also
//! occur in video players, editors, kiosks and remote desktop clients. With
//! any number of weak signals, game mode requires fullscreen and a pointer
//! lock for relative motion. The cursor may stay visible. Confinement alone
//! is insufficient because remote desktop clients also confine the pointer.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use smithay::{
    backend::renderer::gles::GlesRenderer,
    input::{
        keyboard::{Keycode, keysyms},
        pointer::CursorImageStatus,
    },
    reexports::wayland_server::{Resource, protocol::wl_surface::WlSurface},
    wayland::{
        pointer_constraints::{PointerConstraint, with_pointer_constraint},
        seat::WaylandFocus,
    },
};
use tileception_apps::{AppIndex, interpreted_program};
use tileception_core::{Rect, WindowId};

use crate::{
    Tileception,
    commands::Command,
    config::Mods,
    render::OutputElement,
    ui::{Painter, Style, ease_out, glyph},
};

/// The Caps Lock key's keycode (evdev 58, plus xkb's 8), for the way out
/// on layouts that give it another keysym.
const CAPS_LOCK_KEYCODE: u32 = 66;
/// How long an unchanged window goes before its rules and process are
/// asked again (a title rule, a content type that changed).
const RECHECK: Duration = Duration::from_secs(1);
/// How long the toast stays before it fades.
const TOAST: Duration = Duration::from_millis(2500);
const FADE_IN: f64 = 0.12;
const FADE_OUT: f64 = 0.4;
/// Ancestors looked at before giving up, well past any launcher's depth.
const MAX_ANCESTORS: usize = 32;
/// Delay after each check before rechecking a process still unclassified as a
/// game. Games may load their engine or register with GameMode after opening
/// their first window. Stop rechecking after these retries.
const LOOK_AGAIN: [Duration; 2] = [Duration::from_secs(5), Duration::from_secs(30)];
/// How long to reuse an X11 window's cached compositor bypass hint.
const HINT_AGE: Duration = Duration::from_secs(1);
/// How long to wait before retrying an unanswered request for a bypass hint.
const HINT_PATIENCE: Duration = Duration::from_secs(5);

/// `tileception msg game-mode ...`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GameModeCommand {
    Toggle,
    On,
    Off,
    Status,
}

pub fn parse(args: &[&str]) -> Result<GameModeCommand, String> {
    match args {
        [] | ["toggle"] => Ok(GameModeCommand::Toggle),
        ["on"] => Ok(GameModeCommand::On),
        ["off"] => Ok(GameModeCommand::Off),
        ["status"] => Ok(GameModeCommand::Status),
        _ => Err("game-mode takes on, off, toggle or status".into()),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Active {
    window: WindowId,
    /// Switched on with the command rather than by itself.
    manual: bool,
    /// The game was fullscreen when it last had the keyboard: if it leaves
    /// fullscreen while another window has it, it stopped playing.
    fullscreen: bool,
}

#[derive(Default)]
pub struct GameMode {
    active: Option<Active>,
    /// Windows game mode was switched off for, which it does not come back
    /// for by itself until that window stops playing or closes; each with
    /// whether it was fullscreen when it last had the keyboard.
    declined: HashMap<WindowId, bool>,
    /// Process classification per window and app ID. Refresh on app ID
    /// changes and retry at [`LOOK_AGAIN`] while the process remains unclassified
    /// as a game.
    identities: HashMap<WindowId, Identity>,
    /// The processes registered with Feral GameMode.
    pub(crate) registered: crate::feral_gamemode::Registered,
    /// Latest compositor bypass hints for X11 windows.
    hints: Hints,
    /// When the toast was shown, and what it says.
    toast: Option<(Instant, Toast)>,
    /// The game had the keyboard at the last look, so the toast shows again
    /// when it gets it back.
    game_focused: bool,
    /// What the last look saw (the focused window and what it was doing),
    /// and when: the rules and the process are asked again only when that
    /// changes, or after a second.
    last_seen: Option<(Option<WindowId>, Play)>,
    last_check: Option<Instant>,
    /// The Caps Lock key held down that switched game mode, whose release
    /// is not for the keyboard either.
    chord_key: Option<Keycode>,
}

/// Cached X11 compositor bypass hint and request timing.
struct Hint {
    bypass: bool,
    /// When it was asked for, or answered.
    when: Instant,
    /// Asked for and not yet answered.
    pending: bool,
}

/// Latest compositor bypass hints per X11 window, read off the main thread.
#[derive(Default)]
struct Hints(HashMap<u32, Hint>);

impl Hints {
    /// Returns the cached bypass hint and whether to request it from Xwayland.
    /// Marks the hint pending on the first request, after [`HINT_AGE`] for
    /// a cached response or after [`HINT_PATIENCE`] for an unanswered request.
    fn read(&mut self, window: u32, now: Instant) -> (bool, bool) {
        let Some(hint) = self.0.get_mut(&window) else {
            self.0.insert(window, Hint { bypass: false, when: now, pending: true });
            return (false, true);
        };
        let wait = if hint.pending { HINT_PATIENCE } else { HINT_AGE };
        if now.saturating_duration_since(hint.when) < wait {
            return (hint.bypass, false);
        }
        hint.when = now;
        hint.pending = true;
        (hint.bypass, true)
    }

    /// Stores Xwayland's response if the window is still tracked.
    /// Returns whether the cached hint changed.
    fn answer(&mut self, window: u32, bypass: bool, now: Instant) -> bool {
        let Some(hint) = self.0.get_mut(&window) else { return false };
        let changed = hint.bypass != bypass;
        *hint = Hint { bypass, when: now, pending: false };
        changed
    }
}

impl GameMode {
    /// Records Xwayland's bypass hint from the event loop. If the hint changed,
    /// recheck the window without waiting for [`RECHECK`].
    pub(crate) fn answer_bypass(&mut self, window: u32, bypass: bool) {
        if self.hints.answer(window, bypass, Instant::now()) {
            self.last_check = None;
        }
    }
}

/// Most recent game classification from a window's process.
struct Identity {
    app_id: String,
    /// Why it is a game, by a strong signal.
    game: Option<String>,
    /// Why it may be one, by a weak signal.
    hint: Option<String>,
    /// The process and its ancestors up to Tileception. GameMode may have
    /// registered any of them.
    pids: Vec<Pid>,
    looked: Instant,
    looks: usize,
}

impl Identity {
    /// Returns whether an unclassified process is due for another check.
    fn stale(&self, now: Instant) -> bool {
        self.game.is_none()
            && self
                .looks
                .checked_sub(1)
                .and_then(|last| LOOK_AGAIN.get(last))
                .is_some_and(|wait| now - self.looked >= *wait)
    }
}

/// What suppresses Tileception shortcuts in the focused window: game mode,
/// an X11 game's keyboard grab, or both.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Holders {
    game: bool,
    grab: bool,
}

impl Holders {
    fn any(self) -> bool {
        self.game || self.grab
    }

    /// Returns the shortcut state after Super+Caps Lock clears both causes.
    fn after_way_out(self) -> Self {
        Self { game: false, grab: false }
    }

    /// Reports that game mode ended if it was active. Otherwise reports that
    /// Tileception restored its shortcuts despite the grab.
    fn toast_after_way_out(self) -> Toast {
        debug_assert!(!self.after_way_out().any());
        if self.game { Toast::Off } else { Toast::GrabAside }
    }

    /// Shows the grab notice if a grab still receives keys. Otherwise confirms
    /// that game mode ended and shortcuts are available.
    fn toast_after_game_mode(self) -> Toast {
        if self.grab { Toast::Grab } else { Toast::Off }
    }
}

/// Game mode and keyboard grab notifications.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Toast {
    /// Game mode is on, and how to leave it.
    On,
    /// Game mode is off.
    Off,
    /// An X11 game holds the keyboard. Show how to restore shortcuts.
    Grab,
    /// Tileception shortcuts are available again.
    GrabAside,
}

#[cfg(test)]
impl Toast {
    /// Whether the toast tells the user that Super shortcuts work again.
    fn shortcuts_work(self) -> bool {
        matches!(self, Toast::Off | Toast::GrabAside)
    }
}

enum Verdict {
    /// A game, by a strong signal.
    Game(String),
    /// A weak game signal. Check the window's behaviour with [`Play::playing`].
    Hint(String),
    NotGame,
    /// A window rule says it is not a game.
    RuledOut,
}

/// Strength of the game classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sure {
    Game,
    Hint,
    Unknown,
}

/// What the focused window is doing that game mode looks at.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Play {
    fullscreen: bool,
    /// The pointer is locked in place, as for mouse-look.
    locked: bool,
    /// The pointer is kept inside the window, as strategy games do and as
    /// remote desktop clients do. It lets a game be told by a strong signal
    /// only, and is what changes when a confinement starts.
    confined: bool,
    cursor_hidden: bool,
}

impl Play {
    /// Checks whether the window meets the requirements for its classification.
    /// A known game needs fullscreen or a pointer lock. A weak signal needs both.
    /// Fullscreen video has no lock, Blender locks the pointer while dragging
    /// a value in a window, and fullscreen SDL remote desktop clients confine
    /// the pointer. Without a signal, the window must also hide the cursor.
    fn playing(self, sure: Sure) -> bool {
        match sure {
            Sure::Game => self.fullscreen || self.locked,
            Sure::Hint => self.fullscreen && self.locked,
            Sure::Unknown => self.fullscreen && self.locked && self.cursor_hidden,
        }
    }

    /// Whether any window doing this could be playing.
    fn could_play(self) -> bool {
        self.fullscreen || self.locked
    }
}

impl Tileception {
    /// The window game mode is on for, if any.
    pub(crate) fn game_window(&self) -> Option<WindowId> {
        self.game.active.map(|active| active.window)
    }

    /// Whether keys go to the game without Tileception's shortcuts: game
    /// mode is on and the game has the keyboard.
    pub(crate) fn game_has_keys(&self) -> bool {
        self.game.active.is_some_and(|active| self.keyboard_window() == Some(active.window))
    }

    /// The window whose surface holds the keyboard: a window's own menus
    /// and subsurfaces count as the window.
    fn keyboard_window(&self) -> Option<WindowId> {
        let focus = self.seat.get_keyboard()?.current_focus()?;
        let surface = focus.wl_surface()?;
        self.window_of_surface(&surface)
    }

    /// The window a surface belongs to, through subsurfaces and popups.
    pub(crate) fn window_of_surface(&self, surface: &WlSurface) -> Option<WindowId> {
        let mut root = surface.clone();
        while let Some(parent) = smithay::wayland::compositor::get_parent(&root) {
            root = parent;
        }
        if let Some(window) = self.window_id(&root) {
            return Some(window);
        }
        let popup = self.popups.find_popup(&root)?;
        self.window_id(&smithay::desktop::find_popup_root_surface(&popup).ok()?)
    }

    pub(crate) fn game_mode_command(&mut self, command: GameModeCommand) -> Result<String, String> {
        // The focused window is the one meant, when game mode is on for
        // another one that does not have the keyboard.
        let on_focused = self.game.active.is_some_and(|active| self.keyboard_window() == Some(active.window));
        match command {
            GameModeCommand::Status => return Ok(self.game_mode_status()),
            GameModeCommand::On if on_focused => {
                // Taken over from coming on by itself: it now stays on until
                // switched off or the game closes.
                if let Some(active) = self.game.active.as_mut() {
                    active.manual = true;
                }
            }
            GameModeCommand::Toggle if on_focused => self.leave_game_mode(true),
            GameModeCommand::Off => self.leave_game_mode(true),
            GameModeCommand::Toggle | GameModeCommand::On => {
                let window = self.keyboard_window().ok_or("game-mode: no window has the keyboard")?;
                self.game.active = None;
                self.enter_game_mode(window, true);
            }
        }
        Ok(self.game_mode_status())
    }

    fn game_mode_status(&mut self) -> String {
        let why = |verdict| match verdict {
            Verdict::Game(reason) => reason,
            Verdict::Hint(reason) => format!("perhaps, {reason}"),
            Verdict::NotGame => "-".into(),
            Verdict::RuledOut => "not a game, by window rule".into(),
        };
        let Some(active) = self.game.active else {
            // What the focused window counts as, to see why game mode
            // stays off for it.
            return match self.keyboard_window() {
                Some(window) => format!("game mode off. Window {}: {}", window.0, why(self.verdict(window))),
                None => "game mode off".into(),
            };
        };
        let how = if active.manual { "manual" } else { "automatic" };
        format!("game mode on for window {} ({how}): {}", active.window.0, why(self.verdict(active.window)))
    }

    fn enter_game_mode(&mut self, window: WindowId, manual: bool) {
        if self.game.active.is_some_and(|active| active.window == window) {
            return;
        }
        tracing::info!(window = window.0, manual, "game mode on");
        let fullscreen = self.play(window).fullscreen;
        self.game.active = Some(Active { window, manual, fullscreen });
        self.game.declined.remove(&window);
        self.game.game_focused = self.keyboard_window() == Some(window);
        self.show_game_toast();
    }

    /// Ends game mode; `declined` keeps it from coming back by itself for
    /// the same window straight away.
    fn leave_game_mode(&mut self, declined: bool) {
        let Some(active) = self.game.active.take() else { return };
        tracing::info!(window = active.window.0, "game mode off");
        if declined {
            let fullscreen = self.fullscreen_on_its_screen(active.window);
            self.game.declined.insert(active.window, fullscreen);
            // Switched off to get the shortcuts back: the game's keyboard
            // grab must not keep them.
            if self.x11_grab_window() == Some(active.window) {
                self.set_x11_grab_aside();
            }
        }
        // Game mode that ended by itself leaves a keyboard grab standing.
        let holders = Holders { game: false, grab: self.x11_grab_has_keys() };
        self.game.toast = Some((Instant::now(), holders.toast_after_game_mode()));
        self.schedule_render();
    }

    /// Super+Caps Lock (any binding of `game-mode` to Caps Lock), taken
    /// before the keyboard state sees it: Caps Lock does not change, and the
    /// program gets neither half. While a game has the keyboard, Super+Caps
    /// Lock leaves game mode even when no binding says so. Returns whether
    /// the key was taken.
    pub(crate) fn game_mode_chord(&mut self, code: Keycode, pressed: bool) -> bool {
        if !pressed {
            if self.game.chord_key == Some(code) {
                self.game.chord_key = None;
                return true;
            }
            return false;
        }
        if self.is_locked() || self.asking_for_shortcut() || self.settings_recording() {
            return false;
        }
        let Some(keyboard) = self.seat.get_keyboard() else { return false };
        // A game in game mode, an X11 game that grabbed the keyboard, or
        // one that is both: none may keep the keyboard from the user.
        let holders = Holders { game: self.game_has_keys(), grab: self.x11_grab_has_keys() };
        // A virtual machine or remote desktop holding every key gets this one
        // too, unless it is the game being left.
        if !holders.any() && self.shortcuts_inhibited() {
            return false;
        }
        let caps_lock = keyboard.with_xkb_state(self, |context| {
            context.xkb().lock().is_ok_and(|xkb| {
                xkb.raw_syms_for_key_in_layout(code, xkb.active_layout())
                    .iter()
                    .any(|sym| sym.raw() == keysyms::KEY_Caps_Lock)
            })
        });
        // The way out works with Caps Lock given another meaning too.
        if !caps_lock && !(holders.any() && code.raw() == CAPS_LOCK_KEYCODE) {
            return false;
        }
        let mut held = Mods::from_state(&keyboard.modifier_state());
        if self.nested && held.alt && !held.logo {
            held.alt = false;
            held.logo = true;
        }
        if holders.any() && held == (Mods { logo: true, ..Mods::default() }) {
            // The way out, whatever the bindings say. One press gives the
            // shortcuts back from game mode and from a grab alike.
            self.game.chord_key = Some(code);
            self.tap_armed = None;
            if holders.grab {
                self.set_x11_grab_aside();
            }
            if holders.game {
                self.leave_game_mode(true);
            }
            self.game.toast = Some((Instant::now(), holders.toast_after_way_out()));
            self.schedule_render();
            return true;
        }
        if holders.grab && !holders.game {
            // Only the way out is taken from the program: Caps Lock itself,
            // and with other modifiers, is one of its keys.
            return false;
        }
        let Some(commands) = self
            .config
            .lookup(held, keysyms::KEY_Caps_Lock)
            .filter(|commands| commands.iter().any(|command| matches!(command, Command::GameMode(_))))
            .map(<[Command]>::to_vec)
        else {
            return false;
        };
        self.game.chord_key = Some(code);
        // Super was not let go on its own.
        self.tap_armed = None;
        for command in commands {
            if let Err(error) = self.execute(command) {
                tracing::warn!("{error}");
            }
        }
        true
    }

    /// The keys that leave game mode, for the toast: Super+Caps Lock always
    /// does (Alt for Super in a nested window).
    fn game_exit_label(&self) -> &'static str {
        if self.nested { "Alt+Caps Lock" } else { "Super+Caps Lock" }
    }

    /// Super pressed on its own while game mode is on, switching it on, and
    /// coming back to the game.
    pub(crate) fn show_game_toast(&mut self) {
        self.game.toast = Some((Instant::now(), Toast::On));
        self.schedule_render();
    }

    /// Super pressed on its own while an X11 game's keyboard grab takes
    /// every key: says so, and how to get the shortcuts back.
    pub(crate) fn show_grab_toast(&mut self) {
        self.game.toast = Some((Instant::now(), Toast::Grab));
        self.schedule_render();
    }

    /// Whether the pointer is over the game while it has the keyboard: its
    /// clicks and scrolling are the game's too, with Super held or not.
    pub(crate) fn game_has_pointer(&self) -> bool {
        if !self.game_has_keys() {
            return false;
        }
        let focus = self.seat.get_pointer().and_then(|pointer| pointer.current_focus());
        let surface = focus.and_then(|focus| focus.wl_surface().map(|surface| surface.into_owned()));
        surface.and_then(|surface| self.window_of_surface(&surface)) == self.game_window()
    }

    /// Follows the focused window into and out of game mode. Game mode stays
    /// with its game while another window has the keyboard (Super works
    /// there as usual) and shows its toast again when the game gets it
    /// back. It ends when the game closes, or, having come on by itself,
    /// when the game stops playing while it has the keyboard. Switched off,
    /// it stays off for that game until it stops playing or closes.
    ///
    /// Called after every batch of events, so it looks closer only when the
    /// focused window or what it is doing changed, or after [`RECHECK`]; and
    /// asks a window's rules and process only while it is fullscreen or
    /// holds the pointer.
    pub(crate) fn game_mode_refresh(&mut self) {
        let focused = self.keyboard_window();
        let seen = (focused, focused.map(|window| self.play(window)).unwrap_or_default());
        let now = Instant::now();
        if self.game.last_seen == Some(seen) && self.game.last_check.is_some_and(|last| now - last < RECHECK) {
            return;
        }
        self.game.last_seen = Some(seen);
        self.game.last_check = Some(now);
        if let Some(active) = self.game.active.as_mut()
            && focused == Some(active.window)
        {
            active.fullscreen = seen.1.fullscreen;
        }
        if let Some(active) = self.game.active {
            let has_keys = focused == Some(active.window);
            // Without the keyboard, a game cannot hold the pointer, so only
            // leaving fullscreen tells that it stopped.
            let stopped = if has_keys {
                !self.window_playing(active.window)
            } else {
                active.fullscreen && !self.fullscreen_on_its_screen(active.window)
            };
            if !self.windows.contains_key(&active.window) || (!active.manual && stopped) {
                self.leave_game_mode(false);
            } else if has_keys && !self.game.game_focused {
                self.show_game_toast();
            }
            self.game.game_focused = has_keys;
        }
        if !self.game.declined.is_empty() {
            let declined = std::mem::take(&mut self.game.declined);
            // As with game mode itself: without the keyboard, only leaving
            // fullscreen tells that a game stopped.
            self.game.declined = declined
                .into_iter()
                .filter_map(|(window, fullscreen)| {
                    if !self.windows.contains_key(&window) {
                        None
                    } else if focused == Some(window) {
                        self.window_playing(window).then_some((window, seen.1.fullscreen))
                    } else {
                        (!fullscreen || self.fullscreen_on_its_screen(window)).then_some((window, fullscreen))
                    }
                })
                .collect();
        }
        // Another game that is played takes game mode over.
        if let Some(window) = focused
            && self.game.active.is_none_or(|active| active.window != window)
            && !self.game.declined.contains_key(&window)
            && self.window_playing(window)
        {
            self.game.active = None;
            self.enter_game_mode(window, false);
        }
        if self.game.identities.len() > self.windows.len() {
            let windows = &self.windows;
            self.game.identities.retain(|window, _| windows.contains_key(window));
        }
        if self.game.hints.0.len() > self.windows.len() {
            let x11: Vec<u32> = self
                .windows
                .values()
                .filter_map(|window| window.x11_surface().map(smithay::xwayland::X11Surface::window_id))
                .collect();
            self.game.hints.0.retain(|window, _| x11.contains(window));
        }
    }

    /// Whether `window` is being played: a game (by rule or by what runs
    /// it) that is fullscreen or holds the pointer, or anything fullscreen
    /// that steers by mouse with the cursor hidden.
    fn window_playing(&mut self, window: WindowId) -> bool {
        let play = self.play(window);
        if !play.could_play() {
            return false;
        }
        let Some(sure) = self.is_game(window) else { return false };
        play.playing(sure)
    }

    /// Whether `window` is fullscreen on the screen (or area) it is on,
    /// which need not be the one in use.
    fn fullscreen_on_its_screen(&mut self, window: WindowId) -> bool {
        let Some(area) = self.area_for_window(window) else { return false };
        self.with_area(&area, |state| state.fullscreen == Some(window)).unwrap_or(false)
    }

    fn play(&self, window: WindowId) -> Play {
        // Whether the window holds the pointer: locked, or else confined.
        let held = self.windows.get(&window).and_then(|window| window.wl_surface()).and_then(|surface| {
            let pointer = self.seat.get_pointer().expect("seat has a pointer");
            with_pointer_constraint(&surface, &pointer, |constraint| {
                let constraint = constraint.filter(|constraint| constraint.is_active())?;
                Some(matches!(&*constraint, PointerConstraint::Locked(_)))
            })
        });
        Play {
            fullscreen: self.fullscreen == Some(window),
            locked: held == Some(true),
            confined: held == Some(false),
            cursor_hidden: matches!(self.cursor_status, CursorImageStatus::Hidden),
        }
    }

    /// How sure a window is a game: `None` when a rule says it is not,
    /// which also keeps game mode from coming on by itself.
    fn is_game(&mut self, window_id: WindowId) -> Option<Sure> {
        match self.verdict(window_id) {
            Verdict::Game(_) => Some(Sure::Game),
            Verdict::Hint(_) => Some(Sure::Hint),
            Verdict::NotGame => Some(Sure::Unknown),
            Verdict::RuledOut => None,
        }
    }

    /// Returns whether the window has a strong game signal, regardless of
    /// whether game mode is active. X11 grabs use this check because a weak
    /// signal also needs evidence of play beyond the grab.
    pub(crate) fn counts_as_game(&mut self, window: WindowId) -> bool {
        self.is_game(window) == Some(Sure::Game)
    }

    /// Classifies a window and records the reason. Checks rules, content type,
    /// GameMode registration and the X11 hint for changes on each call.
    /// Inspects the process once per app ID and retries while it remains
    /// unclassified as a game.
    fn verdict(&mut self, window_id: WindowId) -> Verdict {
        let Some(window) = self.windows.get(&window_id) else { return Verdict::NotGame };
        let app_id = crate::state::app_id(window);
        let title = crate::state::window_title(window);
        match crate::rules::decide(&self.config.file.rules, &app_id, &title).game {
            Some(true) => return Verdict::Game("window rule".into()),
            Some(false) => return Verdict::RuledOut,
            None => {}
        }
        if window.wl_surface().is_some_and(|surface| crate::frame_timing::says_game(&surface)) {
            return Verdict::Game("it says so (content type)".into());
        }
        let now = Instant::now();
        let remote = is_remote_desktop(&app_id);
        let known = self.game.identities.get(&window_id).filter(|identity| identity.app_id == app_id);
        if known.is_none_or(|identity| identity.stale(now)) {
            let looks = known.map_or(0, |identity| identity.looks) + 1;
            let pid = window_pid(self, window);
            let look = look(Path::new("/proc"), pid, std::process::id(), &app_id, self.launcher.apps());
            tracing::info!(window = window_id.0, app = app_id, pid, game = look.game, hint = look.hint, "game check");
            let identity = Identity { app_id, game: look.game, hint: look.hint, pids: look.pids, looked: now, looks };
            self.game.identities.insert(window_id, identity);
        }
        let x11 = window.x11_surface().map(smithay::xwayland::X11Surface::window_id);
        let Some(identity) = self.game.identities.get(&window_id) else { return Verdict::NotGame };
        if let Some(reason) = &identity.game {
            return Verdict::Game(reason.clone());
        }
        if self.game.registered.any_of(&identity.pids) {
            return Verdict::Game("registered with GameMode".into());
        }
        let engine = identity.hint.clone();
        let bypass = x11.is_some_and(|x11| self.bypasses_compositor(x11, now));
        if remote {
            // Remote desktop clients can grab the pointer and use SDL to
            // display the remote screen. Ignore weak signals for these apps.
            return Verdict::NotGame;
        }
        match (engine, bypass) {
            (Some(engine), true) => Verdict::Hint(format!("{engine} and requests compositor bypass")),
            (Some(engine), false) => Verdict::Hint(engine),
            (None, true) => Verdict::Hint("requests compositor bypass".into()),
            (None, false) => Verdict::NotGame,
        }
    }

    /// Returns the cached value of whether `_NET_WM_BYPASS_COMPOSITOR` is 1.
    /// Requests an asynchronous refresh after [`HINT_AGE`]. Uses the cached
    /// value while waiting, or false before the first response. A changed
    /// hint triggers an early recheck.
    fn bypasses_compositor(&mut self, x11: u32, now: Instant) -> bool {
        let (bypass, ask) = self.game.hints.read(x11, now);
        if ask {
            self.ask_x11_bypass(x11);
        }
        bypass
    }

    /// The toast at the top centre saying game mode is on and how to leave
    /// it, or that it is off: a struck-through, quiet gamepad then, so the
    /// two are told apart at a glance. A keyboard stands for an X11
    /// game's keyboard grab in the same way.
    pub fn game_toast_elements(&self, renderer: &mut GlesRenderer) -> Vec<OutputElement> {
        let Some((shown, toast)) = self.game.toast else { return Vec::new() };
        let now = Instant::now();
        let until = shown + TOAST;
        if now >= until + Duration::from_secs_f64(FADE_OUT) {
            return Vec::new();
        }
        let theme = &self.theme;
        let appear = ease_out(now.duration_since(shown).as_secs_f64() / FADE_IN);
        let leaving = now.saturating_duration_since(until).as_secs_f64() / FADE_OUT;
        let alpha = (appear * (1.0 - leaving).clamp(0.0, 1.0)) as f32;
        let screen = self.output_rect();
        let width = 340.0_f64.min(screen.w - 24.0);
        let height = 64.0;
        let card = Rect::new(screen.x + (screen.w - width) / 2.0, screen.y + 16.0, width, height);
        let mut painter = Painter::new(self, renderer);
        painter.alpha = alpha;
        painter.offset = (0.0, (appear - 1.0) * 12.0);
        painter.popup(card);
        let icon = Rect::new(card.x + 14.0, card.y + (card.h - 36.0) / 2.0, 36.0, 36.0);
        let holds = matches!(toast, Toast::On | Toast::Grab);
        let symbol = match toast {
            Toast::On => glyph::GAMEPAD,
            Toast::Off => glyph::GAMEPAD_OFF,
            Toast::Grab | Toast::GrabAside => glyph::KEYBOARD,
        };
        if holds {
            painter.fill(icon, theme.accent.alpha(0.18), 18.0);
            painter.glyph(symbol, icon, 18, theme.accent);
        } else {
            painter.fill(icon, theme.surface_raised, 18.0);
            painter.glyph(symbol, icon, 18, theme.muted);
        }
        let text_x = icon.right() + 14.0;
        let text_w = card.right() - 16.0 - text_x;
        let title = match toast {
            Toast::On => "Game mode on",
            Toast::Off => "Game mode off",
            Toast::Grab => "Game grabbed the keyboard",
            Toast::GrabAside => "Shortcuts restored",
        };
        painter.text(
            title,
            Rect::new(text_x, card.y + 11.0, text_w, 22.0),
            Style::new(theme.font_size, theme.text).bold(),
        );
        let keys = match toast {
            Toast::On => format!("{} to turn off", self.game_exit_label()),
            Toast::Grab => format!("{} to restore shortcuts", self.game_exit_label()),
            Toast::Off | Toast::GrabAside => {
                let mods = if self.nested { "Alt" } else { "Super" };
                format!("{mods} shortcuts work again")
            }
        };
        painter.text(
            &keys,
            Rect::new(text_x, card.y + 33.0, text_w, 20.0),
            Style::new(theme.font_size * 0.92, theme.muted),
        );
        painter.finish()
    }
}

/// Returns the application PID for a Wayland or X11 window. For X11, prefer
/// the X server's client PID, which identifies the application rather than
/// Xwayland. Fall back to `_NET_WM_PID`, which can refer to an unrelated host
/// process when a Flatpak or another sandbox reports its own namespace PID.
fn window_pid(state: &Tileception, window: &smithay::desktop::Window) -> Option<u32> {
    if let Some(x11) = window.x11_surface() {
        return x11.get_client_pid().ok().filter(|pid| *pid != 0).or_else(|| x11.pid());
    }
    let client = window.toplevel()?.wl_surface().client()?;
    let credentials = client.get_credentials(&state.display_handle).ok()?;
    u32::try_from(credentials.pid).ok()
}

/// Desktop entry and script identified from a window's process.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct WindowProgram {
    /// The desktop entry that launches the program or script.
    pub entry: Option<String>,
    /// The script run by the interpreter, if any.
    pub script: Option<PathBuf>,
}

pub(crate) fn window_program(state: &Tileception, window: &smithay::desktop::Window) -> WindowProgram {
    window_pid(state, window)
        .and_then(|pid| read_process(Path::new("/proc"), pid))
        .map(|process| program_of(&process, state.launcher.apps()))
        .unwrap_or_default()
}

/// Finds the desktop entry for the process's program. For an interpreter, look up its script.
fn program_of(process: &Process, apps: &AppIndex) -> WindowProgram {
    if let Some(app) = &process.flatpak {
        let entry = apps.get(&format!("{app}.desktop")).map(|app| app.desktop_id.clone());
        return WindowProgram { entry, script: None };
    }
    let first = process.cmdline.first().map(Path::new);
    let script =
        process.exe.as_deref().or(first).and_then(|executable| interpreted_program(executable, &process.cmdline));
    let Some(script) = script else {
        let mut programs = process.exe.as_deref().into_iter().chain(first);
        let entry = programs.find_map(|program| apps.by_program(program)).map(|app| app.desktop_id.clone());
        return WindowProgram { entry, script: None };
    };
    // For `python3 main.py`, use the working directory to identify the script.
    let script = script.map(PathBuf::from).map(|script| match &process.cwd {
        Some(cwd) if cwd.join(&script).is_file() => cwd.join(script),
        _ => script,
    });
    let entry = script.as_deref().and_then(|script| apps.by_script(script)).map(|app| app.desktop_id.clone());
    WindowProgram { entry, script }
}

/// What `/proc` says about one process.
#[derive(Debug, Default)]
struct Process {
    exe: Option<PathBuf>,
    cmdline: Vec<String>,
    parent: u32,
    cwd: Option<PathBuf>,
    /// The Flatpak app it runs in, if any.
    flatpak: Option<String>,
}

fn read_process(proc: &Path, pid: u32) -> Option<Process> {
    let dir = proc.join(pid.to_string());
    let stat = std::fs::read_to_string(dir.join("stat")).ok()?;
    let cmdline = std::fs::read(dir.join("cmdline")).unwrap_or_default();
    Some(Process {
        exe: std::fs::read_link(dir.join("exe")).ok(),
        cmdline: cmdline
            .split(|byte| *byte == 0)
            .filter(|arg| !arg.is_empty())
            .map(|arg| String::from_utf8_lossy(arg).into_owned())
            .collect(),
        parent: parent_of(&stat)?,
        cwd: std::fs::read_link(dir.join("cwd")).ok(),
        flatpak: flatpak_of(&dir),
    })
}

/// Identifies the Flatpak app for the process in `dir` from its systemd scope
/// or its sandbox's `.flatpak-info`. Desktop portals also read this file.
/// Every Flatpak sandbox has it, regardless of how it was launched.
fn flatpak_of(dir: &Path) -> Option<String> {
    let cgroup = std::fs::read_to_string(dir.join("cgroup")).unwrap_or_default();
    if let Some(app) = flatpak_app(&cgroup) {
        return Some(app.to_owned());
    }
    let info = std::fs::read_to_string(dir.join("root/.flatpak-info")).ok()?;
    flatpak_info_app(&info).map(str::to_owned)
}

/// Reads `name` from the `[Application]` section of `.flatpak-info`.
fn flatpak_info_app(info: &str) -> Option<&str> {
    let lines = info.lines().map(str::trim).skip_while(|line| *line != "[Application]").skip(1);
    lines.take_while(|line| !line.starts_with('[')).find_map(|line| {
        let (key, value) = line.split_once('=')?;
        (key.trim_end() == "name" && !value.trim().is_empty()).then(|| value.trim())
    })
}

/// Recognises `lutris-wrapper`, which starts each Lutris game and adopts its
/// orphaned processes if Lutris exits. It uses `lutris-wrapper: <game>` as
/// its process title when possible. Otherwise it runs as a Python script of
/// that name.
fn is_lutris_wrapper(process: &Process) -> bool {
    process.cmdline.first().is_some_and(|first| first.starts_with("lutris-wrapper:"))
        || process
            .cmdline
            .iter()
            .take(2)
            .any(|arg| Path::new(arg).file_name().is_some_and(|name| name == "lutris-wrapper"))
}

/// Process identity including its start time, so it remains distinct when
/// the PID is reused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Pid {
    pub pid: u32,
    /// Clock ticks after boot when it started, or `None` when its `stat`
    /// could not be read (it was gone), which matches nothing.
    pub started: Option<u64>,
}

impl Pid {
    pub fn read(proc: &Path, pid: u32) -> Self {
        let stat = std::fs::read_to_string(proc.join(pid.to_string()).join("stat")).unwrap_or_default();
        Self { pid, started: started_of(&stat) }
    }
}

/// The start time, field 22, from `/proc/<pid>/stat`.
fn started_of(stat: &str) -> Option<u64> {
    let after_name = &stat[stat.rfind(')')? + 1..];
    after_name.split_whitespace().nth(19)?.parse().ok()
}

/// The parent pid from `/proc/<pid>/stat`. The name before it is in
/// parentheses and may hold spaces and parentheses itself.
fn parent_of(stat: &str) -> Option<u32> {
    let after_name = &stat[stat.rfind(')')? + 1..];
    after_name.split_whitespace().nth(1)?.parse().ok()
}

/// Remote desktop and virtual machine clients, by app id. They show another
/// computer's screen, grab the pointer and often are built on SDL, as games
/// are, so SDL says nothing of a game in them, nor does a hint to bypass the
/// compositor.
fn is_remote_desktop(app_id: &str) -> bool {
    const CLIENTS: [&str; 12] = [
        "freerdp",
        "remmina",
        "rdesktop",
        "krdc",
        "vncviewer",
        "virt-viewer",
        "virt-manager",
        "gnome.boxes",
        "rustdesk",
        "anydesk",
        "teamviewer",
        "xpra",
    ];
    let app_id = app_id.to_ascii_lowercase();
    CLIENTS.iter().any(|client| app_id.contains(client))
}

/// Wine runs every Windows program, whoever starts it: its loader, or a
/// command line naming a `.exe`.
fn runs_wine(process: &Process) -> bool {
    let exe_name = process.exe.as_deref().and_then(Path::file_name).and_then(|name| name.to_str()).unwrap_or("");
    exe_name.starts_with("wine")
        || process.cmdline.first().is_some_and(|first| first.to_ascii_lowercase().ends_with(".exe"))
}

/// The Flatpak app a process runs in, from its systemd scope
/// (`app-flatpak-com.valvesoftware.Steam-1234.scope`).
fn flatpak_app(cgroup: &str) -> Option<&str> {
    let scope = cgroup.lines().find_map(|line| line.rsplit('/').find(|part| part.starts_with("app-flatpak-")))?;
    let rest = scope.strip_prefix("app-flatpak-")?.strip_suffix(".scope")?;
    Some(rest.rsplit_once('-').map_or(rest, |(app, _)| app))
}

/// The desktop entries that may describe a process: its executable, and its
/// command line's first word, or the script an interpreter runs.
fn entries_for<'a>(process: &Process, apps: &'a AppIndex) -> Vec<&'a tileception_apps::App> {
    let mut programs: Vec<&Path> = process.exe.iter().map(PathBuf::as_path).collect();
    programs.extend(process.cmdline.iter().take(2).filter(|arg| !arg.starts_with('-')).map(Path::new));
    programs.into_iter().filter_map(|program| apps.by_program(program)).collect()
}

fn program_name(process: &Process) -> String {
    let program = process.exe.as_deref().or_else(|| process.cmdline.first().map(Path::new));
    program.and_then(Path::file_name).map_or_else(|| "?".into(), |name| name.to_string_lossy().into_owned())
}

fn is_game_entry(app: &tileception_apps::App) -> bool {
    app.categories.iter().any(|category| category == "Game")
}

/// Game signals and process ancestry from one inspection.
#[derive(Debug, Default, PartialEq, Eq)]
struct Look {
    /// Why it is a game.
    game: Option<String>,
    /// Why it may be one: a weak signal.
    hint: Option<String>,
    /// The process and its ancestors up to `own_pid`.
    pids: Vec<Pid>,
}

/// Checks process `pid` for window `app_id`. Identifies the program or
/// launcher with [`identify`] before inspecting its loaded libraries.
fn look(proc: &Path, pid: Option<u32>, own_pid: u32, app_id: &str, apps: &AppIndex) -> Look {
    use crate::game_engines::{Strength, engines_of, names};
    let mut look = Look { game: identify(proc, pid, own_pid, app_id, apps), ..Look::default() };
    let Some(pid) = pid else { return look };
    look.pids = lineage(proc, pid, own_pid);
    if look.game.is_none() {
        let engines = engines_of(proc, pid);
        look.game = names(&engines, Strength::Strong).map(|names| format!("uses {names}"));
        look.hint = names(&engines, Strength::Weak).map(|names| format!("uses {names}"));
    }
    look
}

/// Returns the process and its nearest ancestors with their start times to
/// detect PID reuse. Stops before `own_pid` or init.
fn lineage(proc: &Path, pid: u32, own_pid: u32) -> Vec<Pid> {
    let mut pids: Vec<Pid> = Vec::new();
    let mut pid = pid;
    while pid > 1 && pid != own_pid && pids.len() <= MAX_ANCESTORS && !pids.iter().any(|seen| seen.pid == pid) {
        let stat = std::fs::read_to_string(proc.join(pid.to_string()).join("stat")).unwrap_or_default();
        pids.push(Pid { pid, started: started_of(&stat) });
        let Some(parent) = parent_of(&stat) else { break };
        pid = parent;
    }
    pids
}

/// Why the window of process `pid` with `app_id` is a game, or `None`.
/// A game is whatever runs under Wine, or whatever has a desktop entry in
/// the `Game` category (its own, by app id, Flatpak or program), or was
/// started, however indirectly, by a program that has one: Steam, Lutris,
/// Heroic, Bottles or a game's own launcher. The search stops at
/// `own_pid`, so programs started from Tileception's launcher are not all
/// games.
///
/// The processes are the ones seen from here. A Flatpak launcher's games
/// have process ids of their own inside its sandbox, but a Wayland
/// client's is the socket's, and so the one outside; from there the chain
/// of parents leads out of the sandbox through `bwrap` like any other.
/// It rarely needs to: every process in the sandbox names the launcher's
/// app.
fn identify(proc: &Path, pid: Option<u32>, own_pid: u32, app_id: &str, apps: &AppIndex) -> Option<String> {
    if let Some(app) = apps.get(&format!("{app_id}.desktop")).filter(|app| is_game_entry(app)) {
        return Some(format!("{} is a game", app.desktop_id));
    }
    let mut pid = pid?;
    let first = read_process(proc, pid)?;
    if runs_wine(&first) {
        return Some("runs under Wine".into());
    }
    if let Some(app) = first
        .flatpak
        .as_deref()
        .and_then(|app_id| apps.get(&format!("{app_id}.desktop")))
        .filter(|app| is_game_entry(app))
    {
        return Some(format!("Flatpak {} is a game", app.desktop_id));
    }
    let mut process = first;
    for depth in 0..MAX_ANCESTORS {
        if depth > 0 && is_lutris_wrapper(&process) {
            return Some("started by Lutris (a game launcher)".into());
        }
        if let Some(app) = entries_for(&process, apps).into_iter().find(|app| is_game_entry(app)) {
            // Named by the program, not the entry: a launcher such as Steam
            // is also run by every game shortcut it makes.
            return Some(if depth == 0 {
                format!("{} is a game", app.desktop_id)
            } else {
                format!("started by {} (a game launcher)", program_name(&process))
            });
        }
        pid = process.parent;
        if pid <= 1 || pid == own_pid {
            return None;
        }
        process = read_process(proc, pid)?;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_way_out_gives_the_shortcuts_back_from_game_mode_and_a_grab() {
        for holders in [
            Holders { game: true, grab: false },
            Holders { game: false, grab: true },
            // Game mode on for an X11 game that also grabbed the keyboard:
            // leaving game mode alone would leave the grab holding the keys.
            Holders { game: true, grab: true },
        ] {
            assert!(!holders.after_way_out().any(), "{holders:?}");
            assert!(Toast::shortcuts_work(holders.toast_after_way_out()), "{holders:?}");
        }
        assert_eq!(Holders { game: true, grab: true }.toast_after_way_out(), Toast::Off);
        assert_eq!(Holders { game: false, grab: true }.toast_after_way_out(), Toast::GrabAside);
    }

    #[test]
    fn the_toast_for_game_mode_ending_is_true_about_a_grab() {
        let ended = Holders { game: false, grab: false };
        assert_eq!(ended.toast_after_game_mode(), Toast::Off);
        let grabbed = Holders { game: false, grab: true };
        assert_eq!(grabbed.toast_after_game_mode(), Toast::Grab);
        assert!(!Toast::shortcuts_work(grabbed.toast_after_game_mode()));
    }

    #[test]
    fn parses_commands() {
        assert_eq!(parse(&[]), Ok(GameModeCommand::Toggle));
        assert_eq!(parse(&["on"]), Ok(GameModeCommand::On));
        assert_eq!(parse(&["status"]), Ok(GameModeCommand::Status));
        assert!(parse(&["sideways"]).is_err());
    }

    #[test]
    fn reads_the_start_time_past_odd_names() {
        let stat = "77 (Web Content (x) y) R 5 77 77 0 -1 4194560 100 0 0 0 1 2 0 0 20 0 4 0 987654 1000 20";
        assert_eq!(started_of(stat), Some(987_654));
        assert_eq!(parent_of(stat), Some(5));
        assert_eq!(started_of("77 (x) R 5 77"), None);
        assert_eq!(started_of("garbage"), None);
    }

    #[test]
    fn remote_desktop_clients_are_known_by_app_id() {
        for app_id in ["sdl-freerdp", "xfreerdp", "org.remmina.Remmina", "virt-viewer", "org.gnome.Boxes", "RustDesk"] {
            assert!(is_remote_desktop(app_id), "{app_id}");
        }
        for app_id in ["hl_linux", "mpv", "Celeste.bin.x86_64", "org.blender.Blender", ""] {
            assert!(!is_remote_desktop(app_id), "{app_id}");
        }
    }

    #[test]
    fn reads_the_parent_past_odd_names() {
        assert_eq!(parent_of("1234 (hl_linux) S 1200 1234 1234 0"), Some(1200));
        assert_eq!(parent_of("77 (Web Content (x)) R 5 77"), Some(5));
        assert_eq!(parent_of("garbage"), None);
    }

    #[test]
    fn finds_flatpak_apps() {
        let cgroup = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-flatpak-com.valvesoftware.Steam-4021.scope\n";
        assert_eq!(flatpak_app(cgroup), Some("com.valvesoftware.Steam"));
        assert_eq!(flatpak_app("0::/user.slice/session-2.scope\n"), None);
    }

    #[test]
    fn mouse_look_counts_without_a_known_game() {
        let play = |fullscreen, locked, cursor_hidden| Play { fullscreen, locked, cursor_hidden, confined: false };
        assert!(play(true, false, false).playing(Sure::Game));
        assert!(play(false, true, false).playing(Sure::Game));
        assert!(!play(false, false, false).playing(Sure::Game));
        // A video player: fullscreen, but it never takes the pointer.
        assert!(!play(true, false, true).playing(Sure::Unknown));
        assert!(play(true, true, true).playing(Sure::Unknown));
        assert!(!play(false, true, true).playing(Sure::Unknown));
    }

    #[test]
    fn a_hint_counts_only_fullscreen_with_the_pointer_held() {
        let play = |fullscreen, locked, cursor_hidden| Play { fullscreen, locked, cursor_hidden, confined: false };
        // mpv maps SDL and OpenAL: fullscreen with the cursor hidden.
        assert!(!play(true, false, true).playing(Sure::Hint));
        // Blender maps them too, and locks the pointer to drag a value.
        assert!(!play(false, true, true).playing(Sure::Hint));
        // A game that draws its own cursor, or keeps the pointer inside.
        assert!(play(true, true, false).playing(Sure::Hint));
        assert!(!play(true, true, false).playing(Sure::Unknown));
        // A remote desktop client on SDL (FreeRDP's) confines the pointer
        // fullscreen; that is not enough, hidden cursor or not.
        let confined = Play { fullscreen: true, confined: true, ..Play::default() };
        assert!(!confined.playing(Sure::Hint));
        assert!(!Play { cursor_hidden: true, ..confined }.playing(Sure::Hint));
        assert!(!confined.playing(Sure::Unknown));
        // A game by a strong signal is a game with the pointer confined.
        assert!(confined.playing(Sure::Game));
        assert!(!Play { fullscreen: false, locked: true, ..confined }.playing(Sure::Hint));
        // Whatever plays unknown plays hinted, and whatever plays hinted
        // plays as a game; none plays unless it could.
        for bits in 0..16 {
            let play = Play {
                fullscreen: bits & 1 != 0,
                locked: bits & 2 != 0,
                confined: bits & 2 == 0 && bits & 4 != 0,
                cursor_hidden: bits & 8 != 0,
            };
            assert!(!play.playing(Sure::Unknown) || play.playing(Sure::Hint), "{play:?}");
            assert!(!play.playing(Sure::Hint) || play.playing(Sure::Game), "{play:?}");
            assert!(!play.playing(Sure::Game) || play.could_play(), "{play:?}");
        }
    }

    #[test]
    fn a_process_is_looked_at_again_a_few_times_unless_a_game() {
        let start = Instant::now();
        let identity = |game: Option<&str>, looks| Identity {
            app_id: String::new(),
            game: game.map(str::to_owned),
            hint: None,
            pids: Vec::new(),
            looked: start,
            looks,
        };
        assert!(!identity(None, 1).stale(start + Duration::from_secs(4)));
        assert!(identity(None, 1).stale(start + Duration::from_secs(5)));
        assert!(!identity(None, 2).stale(start + Duration::from_secs(29)));
        assert!(identity(None, 2).stale(start + Duration::from_secs(30)));
        assert!(!identity(None, 3).stale(start + Duration::from_secs(3600)));
        assert!(!identity(Some("uses Unity"), 1).stale(start + Duration::from_secs(3600)));
    }

    #[test]
    fn reads_the_app_a_sandbox_names() {
        let info = "[Application]\nname=com.usebottles.bottles\nruntime=runtime/org.gnome.Platform/x86_64/47\n\n\
                    [Instance]\ninstance-id=123\nname=not-this\n";
        assert_eq!(flatpak_info_app(info), Some("com.usebottles.bottles"));
        assert_eq!(flatpak_info_app("[Runtime]\nname=org.gnome.Platform\n"), None);
        assert_eq!(flatpak_info_app("[Instance]\nname=x\n[Application]\nruntime=y\n[Context]\nname=z\n"), None);
        assert_eq!(flatpak_info_app("[Application]\n name = org.example.App \n"), Some("org.example.App"));
        assert_eq!(flatpak_info_app(""), None);
    }

    /// A pretend `/proc` and applications folder.
    struct Fixture {
        root: PathBuf,
    }

    impl Fixture {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!("tileception-game-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(root.join("proc")).expect("fixture dir");
            std::fs::create_dir_all(root.join("applications")).expect("fixture dir");
            Self { root }
        }

        /// What `/proc/<pid>/stat` says: the parent is field 4, the start
        /// time field 22.
        fn stat(&self, pid: u32, parent: u32, started: u64) {
            let dir = self.root.join("proc").join(pid.to_string());
            let stat = format!("{pid} (x y) S {parent} 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 {started} 5000 0");
            std::fs::write(dir.join("stat"), stat).expect("stat");
        }

        /// What `lineage` reads of a process made by `process`.
        fn pid(&self, pid: u32) -> Pid {
            Pid { pid, started: Some(1000 + u64::from(pid)) }
        }

        fn process(&self, pid: u32, parent: u32, exe: &str, cmdline: &[&str]) {
            let dir = self.root.join("proc").join(pid.to_string());
            std::fs::create_dir_all(&dir).expect("process dir");
            self.stat(pid, parent, 1000 + u64::from(pid));
            std::fs::write(dir.join("cmdline"), cmdline.join("\0")).expect("cmdline");
            std::os::unix::fs::symlink(exe, dir.join("exe")).expect("exe link");
        }

        /// The libraries a process has mapped.
        fn maps(&self, pid: u32, libraries: &[&str]) {
            let lines: String =
                libraries.iter().map(|path| format!("7f00-7f10 r-xp 00000000 08:01 9  {path}\n")).collect();
            std::fs::write(self.root.join("proc").join(pid.to_string()).join("maps"), lines).expect("maps");
        }

        /// Puts a process in a Flatpak sandbox, as its root shows it.
        fn sandbox(&self, pid: u32, app: &str) {
            let root = self.root.join("proc").join(pid.to_string()).join("root");
            std::fs::create_dir_all(&root).expect("sandbox root");
            std::fs::write(root.join(".flatpak-info"), format!("[Application]\nname={app}\n")).expect("info");
        }

        /// Puts a process in the systemd scope of a Flatpak app.
        fn scope(&self, pid: u32, app: &str) {
            let cgroup =
                format!("0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-flatpak-{app}-77.scope\n");
            std::fs::write(self.root.join("proc").join(pid.to_string()).join("cgroup"), cgroup).expect("cgroup");
        }

        fn entry(&self, desktop_id: &str, exec: &str, categories: &str) {
            let text =
                format!("[Desktop Entry]\nType=Application\nName={desktop_id}\nExec={exec}\nCategories={categories}\n");
            std::fs::write(self.root.join("applications").join(format!("{desktop_id}.desktop")), text).expect("entry");
        }

        fn apps(&self) -> AppIndex {
            AppIndex::scan_with_options(&[self.root.join("applications")], "Tileception", "", &[])
        }

        fn proc(&self) -> PathBuf {
            self.root.join("proc")
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn a_window_process_names_its_desktop_entry() {
        let fixture = Fixture::new("entry");
        fixture.entry("viewer", "/opt/viewer/view %f", "");
        fixture.entry("script", "/opt/tools/script.py", "");
        fixture.entry("python", "python3", "");
        fixture.entry("explicit", "python3 /opt/tools/explicit.py", "");
        let entry = |exe: Option<&str>, args: &[&str]| {
            let process = Process {
                exe: exe.map(PathBuf::from),
                cmdline: args.iter().map(|arg| (*arg).to_owned()).collect(),
                ..Default::default()
            };
            program_of(&process, &fixture.apps()).entry
        };
        assert_eq!(entry(Some("/opt/viewer/view"), &["view", "a.png"]).as_deref(), Some("viewer.desktop"));
        // The process started under a distinct name, such as a wrapper name.
        assert_eq!(entry(Some("/opt/viewer/view-bin"), &["/opt/viewer/view"]).as_deref(), Some("viewer.desktop"));
        let script = entry(Some("/usr/bin/python3.12"), &["python3", "-u", "/opt/tools/script.py"]);
        assert_eq!(script.as_deref(), Some("script.desktop"));
        let explicit = entry(Some("/usr/bin/python3.12"), &["python3", "/opt/tools/explicit.py"]);
        assert_eq!(explicit.as_deref(), Some("explicit.desktop"));
        // Use paths to distinguish scripts with the same file name.
        fixture.entry("alpha", "python3 /opt/alpha/main.py", "");
        fixture.entry("beta", "python3 /opt/beta/main.py", "");
        for name in ["alpha", "beta"] {
            let script = format!("/opt/{name}/main.py");
            let found = entry(Some("/usr/bin/python3.12"), &["python3", &script]);
            assert_eq!(found, Some(format!("{name}.desktop")));
        }
        assert_eq!(entry(Some("/usr/bin/python3"), &["python3", "/home/me/other.py"]), None);
        // A script without its own entry must stay unmatched even if it shares a file name with an
        // app.
        assert_eq!(entry(Some("/usr/bin/python3"), &["python3", "/opt/gamma/main.py"]), None);
        // An open file does not identify the program that opened it.
        assert_eq!(entry(Some("/usr/bin/other"), &["other", "/opt/viewer/view"]), None);
    }

    #[test]
    fn a_script_started_from_its_directory_has_a_full_path() {
        let fixture = Fixture::new("relative");
        let directory = fixture.root.join("beta");
        std::fs::create_dir_all(&directory).expect("script dir");
        std::fs::write(directory.join("main.py"), "").expect("script");
        fixture.entry("alpha", "python3 /opt/alpha/main.py", "");
        let process = |cwd: &Path| Process {
            exe: Some("/usr/bin/python3".into()),
            cmdline: vec!["python3".into(), "main.py".into()],
            cwd: Some(cwd.to_owned()),
            ..Default::default()
        };
        let found = program_of(&process(&directory), &fixture.apps());
        assert_eq!(found, WindowProgram { entry: None, script: Some(directory.join("main.py")) });
        // With no matching file in the working directory, the script path is unknown.
        let found = program_of(&process(&fixture.root), &fixture.apps());
        assert_eq!(found.entry.as_deref(), Some("alpha.desktop"));
    }

    #[test]
    fn a_reused_process_id_is_not_the_registered_game() {
        let fixture = Fixture::new("reuse");
        fixture.process(50, 1, "/usr/bin/tileception", &["tileception"]);
        // A window whose process was started by a script, which has gone.
        fixture.process(700, 50, "/usr/bin/sh", &["sh", "start.sh"]);
        fixture.process(710, 700, "/usr/bin/xterm", &["xterm"]);
        let window = look(&fixture.proc(), Some(710), 50, "xterm", &fixture.apps()).pids;
        assert_eq!(window, [fixture.pid(710), fixture.pid(700)]);

        let registered = crate::feral_gamemode::Registered::with_proc(fixture.proc());
        // GameMode holds the process the window has.
        registered.add(710);
        assert!(registered.any_of(&window));
        registered.remove(710);
        assert!(!registered.any_of(&window));

        // The script ends, and a game later started gets its process id.
        std::fs::remove_dir_all(fixture.proc().join("700")).expect("remove process");
        fixture.process(700, 1, "/games/hl_linux", &["/games/hl_linux"]);
        fixture.stat(700, 1, 424_242);
        registered.add(700);
        assert!(registered.any_of(&[Pid::read(&fixture.proc(), 700)]));
        assert!(!registered.any_of(&window), "the old window took the new game's process id for its ancestor");
        // Nor does an ancestor that was already gone when the window was seen.
        let gone = [Pid { pid: 700, started: None }];
        assert!(!registered.any_of(&gone));
    }

    #[test]
    fn a_hint_is_asked_for_without_waiting_and_kept_per_window() {
        let start = Instant::now();
        let after = |seconds| start + Duration::from_secs(seconds);
        let mut hints = Hints::default();
        // Never asked: not asking, and a question to send.
        assert_eq!(hints.read(7, after(0)), (false, true));
        // Not asked again while the answer is awaited.
        assert_eq!(hints.read(7, after(1)), (false, false));
        assert_eq!(hints.read(7, after(4)), (false, false));
        // An unanswered question is asked again after a while.
        assert_eq!(hints.read(7, after(5)), (false, true));
        // Two windows keep their own hint.
        assert_eq!(hints.read(8, after(5)), (false, true));
        assert!(hints.answer(7, true, after(6)));
        assert!(!hints.answer(8, false, after(6)));
        assert_eq!(hints.read(7, after(6)), (true, false));
        assert_eq!(hints.read(8, after(6)), (false, false));
        // What was said stands while it is asked about again.
        assert_eq!(hints.read(7, after(7)), (true, true));
        assert_eq!(hints.read(7, after(7)), (true, false));
        // An answer for a window that was dropped changes nothing.
        hints.0.remove(&8);
        assert!(!hints.answer(8, true, after(8)));
        assert_eq!(hints.read(8, after(8)), (false, true));
    }

    #[test]
    fn an_answer_that_changes_a_hint_brings_the_next_look_forward() {
        let mut game = GameMode { last_check: Some(Instant::now()), ..GameMode::default() };
        let _ = game.hints.read(3, Instant::now());
        game.answer_bypass(3, false);
        assert!(game.last_check.is_some());
        game.answer_bypass(3, true);
        assert!(game.last_check.is_none());
    }

    #[test]
    fn a_launchers_category_reaches_its_games() {
        let fixture = Fixture::new("launcher");
        fixture.entry("steam", "/usr/bin/steam %U", "Network;FileTransfer;Game;");
        fixture.entry("vlc", "/usr/bin/vlc %U", "AudioVideo;Player;");
        fixture.process(100, 1, "/home/u/.local/share/Steam/steamrt64/steam", &["steam", "-silent"]);
        fixture.process(200, 100, "/usr/bin/bash", &["/bin/sh", "-c", "reaper"]);
        fixture.process(300, 200, "/games/Half-Life/hl_linux", &["/games/Half-Life/hl_linux", "-steam"]);
        fixture.process(400, 50, "/usr/bin/vlc", &["/usr/bin/vlc", "film.mkv"]);
        fixture.process(50, 1, "/usr/bin/tileception", &["tileception"]);
        let apps = fixture.apps();
        let reason = identify(&fixture.proc(), Some(300), 50, "hl_linux", &apps);
        assert_eq!(reason.as_deref(), Some("started by steam (a game launcher)"));
        assert_eq!(identify(&fixture.proc(), Some(400), 50, "vlc", &apps), None);
    }

    #[test]
    fn a_shell_is_not_the_launcher_that_uses_one() {
        let fixture = Fixture::new("shell");
        // Valve's Steam entry starts through `sh -c`, as Tileception's
        // launcher starts every program.
        fixture.entry("steam", "sh -c 'STEAM_FRAME_FORCE_CLOSE=1 steam %U'", "Network;FileTransfer;Game;");
        fixture.process(50, 1, "/usr/bin/tileception", &["tileception"]);
        fixture.process(60, 50, "/usr/bin/dash", &["sh", "-c", "/opt/T3 Code/t3code"]);
        fixture.process(70, 60, "/opt/T3 Code/t3code", &["/opt/T3 Code/t3code"]);
        fixture.process(100, 1, "/usr/lib/steam/steam", &["/usr/lib/steam/steam"]);
        fixture.process(110, 100, "/games/hl_linux", &["/games/hl_linux"]);
        let apps = fixture.apps();
        assert_eq!(identify(&fixture.proc(), Some(70), 50, "com.t3tools.T3Code", &apps), None);
        assert_eq!(
            identify(&fixture.proc(), Some(110), 50, "hl_linux", &apps).as_deref(),
            Some("started by steam (a game launcher)")
        );
    }

    #[test]
    fn the_search_stops_at_tileception() {
        let fixture = Fixture::new("stop");
        // Tileception itself started from something filed as a game.
        fixture.entry("arcade", "/usr/bin/arcade-session", "Game;");
        fixture.process(10, 1, "/usr/bin/arcade-session", &["arcade-session"]);
        fixture.process(50, 10, "/usr/bin/tileception", &["tileception"]);
        fixture.process(60, 50, "/usr/bin/foot", &["foot"]);
        assert_eq!(identify(&fixture.proc(), Some(60), 50, "foot", &fixture.apps()), None);
    }

    #[test]
    fn wine_and_own_entries_are_games() {
        let fixture = Fixture::new("wine");
        fixture.entry("org.example.Puzzle", "puzzle", "Game;LogicGame;");
        fixture.process(70, 1, "/usr/lib/wine/wine64-preloader", &["C:\\Games\\Hitman.Exe"]);
        fixture.process(80, 1, "/usr/bin/puzzle", &["puzzle"]);
        let apps = fixture.apps();
        assert_eq!(identify(&fixture.proc(), Some(70), 50, "hitman.exe", &apps).as_deref(), Some("runs under Wine"));
        assert_eq!(
            identify(&fixture.proc(), None, 50, "org.example.Puzzle", &apps).as_deref(),
            Some("org.example.Puzzle.desktop is a game")
        );
        assert_eq!(
            identify(&fixture.proc(), Some(80), 50, "", &apps).as_deref(),
            Some("org.example.Puzzle.desktop is a game")
        );
    }

    #[test]
    fn lutris_games_are_found_by_its_wrapper() {
        let fixture = Fixture::new("lutris");
        // No entry for Lutris here, and Lutris itself was closed: the
        // wrapper now hangs off the session.
        fixture.process(50, 1, "/usr/bin/tileception", &["tileception"]);
        fixture.process(900, 1, "/usr/bin/python3.12", &["lutris-wrapper: Celeste"]);
        fixture.process(910, 900, "/games/Celeste/Celeste.bin.x86_64", &["/games/Celeste/Celeste.bin.x86_64"]);
        // Without setproctitle the wrapper keeps its script's command line.
        fixture.process(
            920,
            1,
            "/usr/bin/python3.12",
            &["python3", "/usr/share/lutris/bin/lutris-wrapper", "Celeste", "0"],
        );
        fixture.process(930, 920, "/usr/bin/bash", &["bash", "start.sh"]);
        fixture.process(940, 930, "/games/Celeste/Celeste", &["./Celeste"]);
        // A program that merely mentions the wrapper is not one.
        fixture.process(950, 50, "/usr/bin/gedit", &["gedit", "--new-window", "lutris-wrapper"]);
        fixture.process(960, 950, "/usr/bin/foot", &["foot"]);
        let apps = fixture.apps();
        let lutris = Some("started by Lutris (a game launcher)");
        assert_eq!(identify(&fixture.proc(), Some(910), 50, "", &apps).as_deref(), lutris);
        assert_eq!(identify(&fixture.proc(), Some(940), 50, "", &apps).as_deref(), lutris);
        assert_eq!(identify(&fixture.proc(), Some(960), 50, "foot", &apps), None);
    }

    #[test]
    fn a_launchers_own_window_and_electron_children_follow_its_entry() {
        let fixture = Fixture::new("heroic");
        // Heroic: an Electron program whose games are its main process's
        // descendants, through the store's command line tool.
        fixture.entry("heroic", "/opt/Heroic/heroic %U", "Game;");
        fixture.process(50, 1, "/usr/bin/tileception", &["tileception"]);
        fixture.process(300, 50, "/opt/Heroic/heroic", &["/opt/Heroic/heroic"]);
        fixture.process(310, 300, "/opt/Heroic/heroic", &["/opt/Heroic/heroic", "--type=renderer"]);
        fixture.process(320, 300, "/opt/Heroic/resources/bin/legendary", &["legendary", "launch", "Game"]);
        fixture.process(330, 320, "/games/Game/Game.x86_64", &["/games/Game/Game.x86_64"]);
        let apps = fixture.apps();
        assert_eq!(
            identify(&fixture.proc(), Some(310), 50, "heroic", &apps).as_deref(),
            Some("heroic.desktop is a game")
        );
        assert_eq!(
            identify(&fixture.proc(), Some(330), 50, "", &apps).as_deref(),
            Some("started by heroic (a game launcher)")
        );
    }

    #[test]
    fn a_flatpak_launchers_games_name_its_app() {
        let fixture = Fixture::new("flatpak");
        fixture.entry("com.usebottles.bottles", "flatpak run com.usebottles.bottles", "Utility;Game;Emulator;");
        fixture.entry("org.gnome.Calculator", "flatpak run org.gnome.Calculator", "Utility;Calculator;");
        fixture.process(50, 1, "/usr/bin/tileception", &["tileception"]);
        // Outside: bwrap, started for the launcher. Inside, the launcher
        // and a native game it started, with the process ids seen from
        // outside. The game is in the sandbox without a scope of its own.
        fixture.process(400, 50, "/usr/bin/bwrap", &["bwrap", "--args", "40", "bottles"]);
        fixture.process(410, 400, "/app/bin/bottles", &["/app/bin/bottles"]);
        fixture.process(420, 410, "/run/host/games/quake", &["/run/host/games/quake"]);
        fixture.sandbox(420, "com.usebottles.bottles");
        // One with a scope and no readable root.
        fixture.process(430, 410, "/run/host/games/doom", &["/run/host/games/doom"]);
        fixture.scope(430, "com.usebottles.bottles");
        // A sandboxed program that is no game.
        fixture.process(500, 50, "/usr/bin/bwrap", &["bwrap", "--args", "41", "gnome-calculator"]);
        fixture.process(510, 500, "/app/bin/gnome-calculator", &["gnome-calculator"]);
        fixture.sandbox(510, "org.gnome.Calculator");
        let apps = fixture.apps();
        let bottles = Some("Flatpak com.usebottles.bottles.desktop is a game");
        assert_eq!(identify(&fixture.proc(), Some(420), 50, "", &apps).as_deref(), bottles);
        assert_eq!(identify(&fixture.proc(), Some(430), 50, "", &apps).as_deref(), bottles);
        assert_eq!(identify(&fixture.proc(), Some(510), 50, "org.gnome.Calculator", &apps), None);
        // The chain of parents leaves the sandbox through bwrap.
        assert_eq!(lineage(&fixture.proc(), 420, 50), [fixture.pid(420), fixture.pid(410), fixture.pid(400)]);
    }

    #[test]
    fn engines_tell_a_game_or_only_hint_at_one() {
        let fixture = Fixture::new("engines");
        fixture.entry("mpv", "mpv --player-operation-mode=pseudo-gui -- %U", "AudioVideo;Player;");
        fixture.entry("steam", "/usr/bin/steam %U", "Game;");
        fixture.process(50, 1, "/usr/bin/tileception", &["tileception"]);
        fixture.process(600, 50, "/games/Knight/knight.x86_64", &["./knight.x86_64"]);
        fixture
            .maps(600, &["/games/Knight/UnityPlayer.so", "/games/Knight/libfmod.so.13", "/usr/lib/libSDL2-2.0.so.0"]);
        fixture.process(640, 50, "/opt/walkthrough/Walkthrough.x86_64", &["./Walkthrough.x86_64"]);
        fixture.maps(640, &["/opt/walkthrough/UnityPlayer.so", "/usr/lib/libc.so.6"]);
        fixture.process(610, 50, "/usr/bin/mpv", &["mpv", "film.mkv"]);
        fixture.maps(610, &["/usr/lib/libavdevice.so.60", "/usr/lib/libSDL2-2.0.so.0", "/usr/lib/libopenal.so.1"]);
        fixture.process(620, 50, "/usr/bin/foot", &["foot"]);
        fixture.maps(620, &["/usr/lib/libc.so.6"]);
        fixture.process(100, 1, "/usr/bin/steam", &["steam"]);
        fixture.process(630, 100, "/games/hl", &["/games/hl"]);
        fixture.maps(630, &["/usr/lib/libSDL2-2.0.so.0"]);
        let apps = fixture.apps();
        let look = |pid, app_id| look(&fixture.proc(), Some(pid), 50, app_id, &apps);
        assert_eq!(
            look(600, ""),
            Look {
                game: Some("uses FMOD".into()),
                hint: Some("uses Unity and SDL".into()),
                pids: vec![fixture.pid(600)]
            }
        );
        // Unity on its own, as in a walkthrough, is only a hint.
        assert_eq!(
            look(640, "walkthrough"),
            Look { game: None, hint: Some("uses Unity".into()), pids: vec![fixture.pid(640)] }
        );
        assert_eq!(
            look(610, "mpv"),
            Look { game: None, hint: Some("uses SDL and OpenAL".into()), pids: vec![fixture.pid(610)] }
        );
        assert_eq!(look(620, "foot"), Look { game: None, hint: None, pids: vec![fixture.pid(620)] });
        // What started it settles it before its libraries are read.
        assert_eq!(
            look(630, ""),
            Look {
                game: Some("started by steam (a game launcher)".into()),
                hint: None,
                pids: vec![fixture.pid(630), fixture.pid(100)]
            }
        );
        // A window whose process is unknown has only its app id.
        assert_eq!(super::look(&fixture.proc(), None, 50, "mpv", &apps), Look::default());
    }

    #[test]
    fn a_lineage_ends_at_tileception_init_or_a_loop() {
        let fixture = Fixture::new("lineage");
        fixture.process(50, 1, "/usr/bin/tileception", &["tileception"]);
        fixture.process(60, 50, "/usr/bin/sh", &["sh"]);
        fixture.process(70, 60, "/usr/bin/game", &["game"]);
        fixture.process(80, 1, "/usr/bin/game", &["game"]);
        fixture.process(90, 91, "/usr/bin/a", &["a"]);
        fixture.process(91, 90, "/usr/bin/b", &["b"]);
        assert_eq!(lineage(&fixture.proc(), 70, 50), [fixture.pid(70), fixture.pid(60)]);
        assert_eq!(lineage(&fixture.proc(), 80, 50), [fixture.pid(80)]);
        assert_eq!(lineage(&fixture.proc(), 90, 50), [fixture.pid(90), fixture.pid(91)]);
        // A process that is gone has no start time, so nothing it is
        // compared with can be taken for it.
        assert_eq!(lineage(&fixture.proc(), 4242, 50), [Pid { pid: 4242, started: None }]);
    }
}
