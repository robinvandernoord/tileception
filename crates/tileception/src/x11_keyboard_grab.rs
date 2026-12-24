//! Handles X11 keyboard grabs (xwayland-keyboard-grab). An X11 game with an
//! active grab receives all keys while it has keyboard focus, even with game
//! mode off. This works like keyboard shortcuts inhibition for a virtual
//! machine. Xwayland requests the grab when a program calls `XGrabKeyboard`
//! and releases it when the program does.
//!
//! The window must qualify as a game by a window rule, content type or process
//! identification. Tileception accepts other grabs without routing Super to
//! those programs, so keyboard grabs from menus leave shortcuts available.
//!
//! Smithay's grab would pin keyboard focus and let a program keep the keyboard
//! from other windows. Tileception records the grab without pinning focus.
//! Press Super+Caps Lock to restore Tileception shortcuts.

use smithay::{
    delegate_xwayland_keyboard_grab,
    input::Seat,
    reexports::wayland_server::{Resource, protocol::wl_surface::WlSurface},
    wayland::{
        seat::WaylandFocus,
        xwayland_keyboard_grab::{XWaylandKeyboardGrab, XWaylandKeyboardGrabHandler},
    },
};

use crate::{Tileception, focus::KeyboardFocus};

/// Xwayland's current grab. Each new grab replaces the previous one.
pub struct X11KeyboardGrab {
    grab: XWaylandKeyboardGrab<Tileception>,
    held: Held<WlSurface>,
}

/// Whether a grab on `surface` can receive keys, independent of whether the
/// program still holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Held<S> {
    surface: S,
    /// Game classification at the last key event. Only games receive shortcuts
    /// through a grab.
    game: bool,
    /// Whether the user pressed Super+Caps Lock to restore Tileception shortcuts
    /// for the rest of this grab.
    set_aside: bool,
}

impl<S: PartialEq> Held<S> {
    fn new(surface: S) -> Self {
        Self { surface, game: false, set_aside: false }
    }

    /// Whether the grab takes every key: its window is a game, its surface
    /// has the keyboard and the grab was not set aside.
    fn has_keys(&self, focus: Option<&S>) -> bool {
        self.game && !self.set_aside && focus == Some(&self.surface)
    }
}

impl XWaylandKeyboardGrabHandler for Tileception {
    /// Records the grab without changing the seat's keyboard grab.
    fn grab(&mut self, surface: WlSurface, _seat: Seat<Self>, grab: XWaylandKeyboardGrab<Self>) {
        tracing::debug!(surface = ?surface.id(), "X11 keyboard grab");
        self.x11_keyboard_grab = Some(X11KeyboardGrab { grab, held: Held::new(surface) });
    }

    fn keyboard_focus_for_xsurface(&self, surface: &WlSurface) -> Option<KeyboardFocus> {
        Some(KeyboardFocus::Wayland(surface.clone()))
    }
}

delegate_xwayland_keyboard_grab!(Tileception);

impl Tileception {
    /// Whether an X11 game's keyboard grab takes every key: the program
    /// still holds the grab, its window is a game and has the keyboard, the
    /// grab was not set aside, and none of Tileception's own panels has the
    /// keyboard.
    pub(crate) fn x11_grab_has_keys(&self) -> bool {
        let Some(grab) = self.x11_keyboard_grab.as_ref().filter(|grab| grab.grab.grab().is_alive()) else {
            return false;
        };
        if self.panel_has_keys() {
            return false;
        }
        let focus = self.seat.get_keyboard().and_then(|keyboard| keyboard.current_focus());
        let surface = focus.as_ref().and_then(|focus| focus.wl_surface());
        grab.held.has_keys(surface.as_deref())
    }

    /// Returns the window with the current grab, if the program still holds it.
    pub(crate) fn x11_grab_window(&self) -> Option<tileception_core::WindowId> {
        let grab = self.x11_keyboard_grab.as_ref().filter(|grab| grab.grab.grab().is_alive())?;
        self.window_of_surface(&grab.held.surface)
    }

    /// Restores Tileception shortcuts when Super+Caps Lock is pressed during an
    /// active grab. The override lasts until the program releases the grab.
    pub(crate) fn set_x11_grab_aside(&mut self) {
        if let Some(grab) = self.x11_keyboard_grab.as_mut() {
            tracing::debug!("Tileception shortcuts restored during X11 keyboard grab");
            grab.held.set_aside = true;
        }
    }

    /// Before each key event, clears released grabs and refreshes the game's
    /// classification. A rule, content type or app ID change can affect it.
    pub(crate) fn refresh_x11_grab(&mut self) {
        let Some(grab) = self.x11_keyboard_grab.as_ref() else { return };
        if !grab.grab.grab().is_alive() {
            self.x11_keyboard_grab = None;
            return;
        }
        let window = self.window_of_surface(&grab.held.surface);
        let game = window.is_some_and(|window| self.counts_as_game(window));
        if let Some(grab) = self.x11_keyboard_grab.as_mut() {
            grab.held.game = game;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Held;

    fn game(surface: u32) -> Held<u32> {
        Held { game: true, ..Held::new(surface) }
    }

    #[test]
    fn a_games_grab_takes_the_keys_only_while_its_surface_has_the_keyboard() {
        let grab = game(1);
        assert!(grab.has_keys(Some(&1)));
        assert!(!grab.has_keys(Some(&2)));
        assert!(!grab.has_keys(None));
    }

    #[test]
    fn a_grab_by_anything_but_a_game_takes_no_keys() {
        // A new grab is not a game's until its window is looked at.
        let grab = Held::new(1);
        assert!(!grab.has_keys(Some(&1)));
    }

    #[test]
    fn a_grab_set_aside_gives_the_keys_back() {
        let mut grab = game(1);
        grab.set_aside = true;
        assert!(!grab.has_keys(Some(&1)));
        // A new grab by the game starts over.
        assert!(game(1).has_keys(Some(&1)));
    }
}
