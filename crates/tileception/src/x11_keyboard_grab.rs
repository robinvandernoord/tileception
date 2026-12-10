//! X11 keyboard grabs (xwayland-keyboard-grab): an X11 game that grabs the
//! keyboard is counted as holding every key while its window has the
//! keyboard, like a virtual machine with keyboard shortcuts inhibition, so
//! it gets Super without game mode. Xwayland asks for the grab when a
//! program calls `XGrabKeyboard` and lets go when the program does.
//!
//! Only a window Tileception counts as a game (as game mode does: by window
//! rule, content type or what runs it) holds the keys this way. Any other
//! program's grab is accepted and means nothing, so a menu that grabs the
//! keyboard while it is open does not take Super with it.
//!
//! Smithay's own grab for this protocol pins the keyboard focus to the
//! window, which would let a program keep the keyboard from every other
//! window. The grab is only noted here instead: focus moves as usual, and
//! Super+Caps Lock sets the grab aside.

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

/// The grab Xwayland holds for one of its windows. Xwayland keeps one at a
/// time, so a new one replaces the last.
pub struct X11KeyboardGrab {
    grab: XWaylandKeyboardGrab<Tileception>,
    held: Held<WlSurface>,
}

/// What a grab on `surface` means for the keys, apart from whether the
/// program still holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Held<S> {
    surface: S,
    /// Whether the surface's window counts as a game, as of the last key:
    /// only a game's grab takes the keys.
    game: bool,
    /// Set aside with Super+Caps Lock: Tileception's shortcuts work again
    /// for as long as the program keeps this grab.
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
    /// Noted, and not made the keyboard's grab: see the module's notes.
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

    /// The window of the grab the program still holds.
    pub(crate) fn x11_grab_window(&self) -> Option<tileception_core::WindowId> {
        let grab = self.x11_keyboard_grab.as_ref().filter(|grab| grab.grab.grab().is_alive())?;
        self.window_of_surface(&grab.held.surface)
    }

    /// Super+Caps Lock while a grab takes every key: Tileception's
    /// shortcuts work again until the program lets go of this grab.
    pub(crate) fn set_x11_grab_aside(&mut self) {
        if let Some(grab) = self.x11_keyboard_grab.as_mut() {
            tracing::debug!("X11 keyboard grab set aside");
            grab.held.set_aside = true;
        }
    }

    /// Before each key: forgets a grab the program let go of, and asks
    /// again whether the grabbing window is a game, which a rule, its
    /// content type or its app id can change.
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
