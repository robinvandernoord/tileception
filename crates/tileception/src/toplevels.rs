//! The window list for other programs (ext-foreign-toplevel-list): taskbars,
//! window switchers and scripts see each window's title and app id.

use std::collections::HashMap;

use smithay::{
    delegate_foreign_toplevel_list,
    wayland::foreign_toplevel_list::{ForeignToplevelHandle, ForeignToplevelListHandler, ForeignToplevelListState},
};
use tileception_core::WindowId;

use crate::{
    Tileception,
    state::{app_id, window_title},
};

pub struct Toplevels {
    pub state: ForeignToplevelListState,
    /// Each listed window's handle, with the title and app id last sent.
    listed: HashMap<WindowId, (ForeignToplevelHandle, String, String)>,
    /// Set when a window may have opened, closed, been placed on or left
    /// every screen, or changed its title or app id, so the list is brought
    /// up to date after the next frame rather than after every frame.
    dirty: bool,
}

impl Toplevels {
    pub fn new(display: &smithay::reexports::wayland_server::DisplayHandle) -> Self {
        Self { state: ForeignToplevelListState::new::<Tileception>(display), listed: HashMap::new(), dirty: true }
    }

    /// Asks for the list to be brought up to date after the next frame.
    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// Whether the list needs bringing up to date, clearing the request.
    fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }
}

impl Tileception {
    /// Asks for the window list to be brought up to date after the next
    /// frame. Call it wherever a window opens, closes, is placed on or taken
    /// off a screen (which `output_for_window` sees) or changes its title or
    /// app id.
    pub fn mark_toplevels_dirty(&mut self) {
        self.toplevels.mark_dirty();
    }

    /// Brings the list in line with the windows after a frame in which they
    /// may have changed: new windows appear, renamed ones update and closed
    /// ones go.
    pub fn update_toplevels(&mut self) {
        if !self.toplevels.take_dirty() {
            return;
        }
        // Minimized windows are still open, so they stay listed.
        let open: std::collections::HashSet<_> =
            self.windows.keys().copied().filter(|window_id| self.output_for_window(*window_id).is_some()).collect();
        let gone: Vec<WindowId> =
            self.toplevels.listed.keys().filter(|window_id| !open.contains(window_id)).copied().collect();
        for window_id in gone {
            if let Some((handle, ..)) = self.toplevels.listed.remove(&window_id) {
                self.toplevels.state.remove_toplevel(&handle);
            }
        }
        for (window_id, window) in &self.windows {
            // Wayland windows count once they are placed, on their first commit.
            if !open.contains(window_id) {
                continue;
            }
            let (title, app) = (window_title(window), app_id(window));
            match self.toplevels.listed.get_mut(window_id) {
                Some((handle, sent_title, sent_app)) => {
                    if *sent_title == title && *sent_app == app {
                        continue;
                    }
                    if *sent_title != title {
                        handle.send_title(&title);
                    }
                    if *sent_app != app {
                        handle.send_app_id(&app);
                    }
                    handle.send_done();
                    *sent_title = title;
                    *sent_app = app;
                }
                None => {
                    let handle = self.toplevels.state.new_toplevel::<Tileception>(title.clone(), app.clone());
                    // Screen sharing finds the window from its entry.
                    handle.user_data().insert_if_missing_threadsafe(|| *window_id);
                    self.toplevels.listed.insert(*window_id, (handle, title, app));
                }
            }
        }
        self.toplevels.state.cleanup_closed_handles();
    }
}

impl Tileception {
    /// The window whose entry in the list has this identifier.
    pub fn window_with_identifier(&self, identifier: &str) -> Option<WindowId> {
        self.toplevels
            .listed
            .iter()
            .find(|(_, (handle, ..))| handle.identifier() == identifier)
            .map(|(window_id, _)| *window_id)
    }
}

impl ForeignToplevelListHandler for Tileception {
    fn foreign_toplevel_list_state(&mut self) -> &mut ForeignToplevelListState {
        &mut self.toplevels.state
    }
}

delegate_foreign_toplevel_list!(Tileception);

#[cfg(test)]
mod tests {
    use smithay::reexports::wayland_server::Display;

    use super::*;

    #[test]
    fn the_list_is_built_once_then_only_when_asked() {
        let display = Display::<Tileception>::new().expect("a Wayland display");
        let mut toplevels = Toplevels::new(&display.handle());
        assert!(toplevels.take_dirty(), "the first frame builds the list");
        assert!(!toplevels.take_dirty(), "later frames leave it alone");
        toplevels.mark_dirty();
        toplevels.mark_dirty();
        assert!(toplevels.take_dirty());
        assert!(!toplevels.take_dirty());
    }
}
