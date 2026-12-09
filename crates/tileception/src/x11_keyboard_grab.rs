//! X11 keyboard grabs (xwayland-keyboard-grab): an X11 program that grabs
//! the keyboard, as games do, is counted as holding every key while its
//! window has the keyboard, like a virtual machine with keyboard shortcuts
//! inhibition. Xwayland asks for the grab when a program calls
//! `XGrabKeyboard` and lets go when the program does.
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
    /// Set aside with Super+Caps Lock: Tileception's shortcuts work again
    /// for as long as the program keeps this grab.
    set_aside: bool,
}

impl<S: PartialEq> Held<S> {
    fn new(surface: S) -> Self {
        Self { surface, set_aside: false }
    }

    /// Whether the grab takes every key: its surface has the keyboard and
    /// the grab was not set aside.
    fn has_keys(&self, focus: Option<&S>) -> bool {
        !self.set_aside && focus == Some(&self.surface)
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
    /// Whether an X11 program's keyboard grab takes every key: the program
    /// still holds the grab, its window has the keyboard, the grab was not
    /// set aside, and none of Tileception's own panels has the keyboard.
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

    /// Super+Caps Lock while a grab takes every key: Tileception's
    /// shortcuts work again until the program lets go of this grab.
    pub(crate) fn set_x11_grab_aside(&mut self) {
        if let Some(grab) = self.x11_keyboard_grab.as_mut() {
            tracing::debug!("X11 keyboard grab set aside");
            grab.held.set_aside = true;
        }
    }

    /// Forgets a grab the program let go of.
    pub(crate) fn forget_dead_x11_grab(&mut self) {
        if self.x11_keyboard_grab.as_ref().is_some_and(|grab| !grab.grab.grab().is_alive()) {
            self.x11_keyboard_grab = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Held;

    #[test]
    fn a_grab_takes_the_keys_only_while_its_surface_has_the_keyboard() {
        let grab = Held::new(1);
        assert!(grab.has_keys(Some(&1)));
        assert!(!grab.has_keys(Some(&2)));
        assert!(!grab.has_keys(None));
    }

    #[test]
    fn a_grab_set_aside_gives_the_keys_back() {
        let mut grab = Held::new(1);
        grab.set_aside = true;
        assert!(!grab.has_keys(Some(&1)));
        // A new grab by the program starts over.
        assert!(Held::new(1).has_keys(Some(&1)));
    }
}
