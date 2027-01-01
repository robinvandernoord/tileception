//! Windows that ask for attention, and the tokens that let one take focus.
//!
//! A window that is already open gets focus only with a valid activation
//! token: one made from a key, click or touch Tileception sent to the client
//! that asked for it, or by Tileception itself as the user starts something.
//! A token works once, for [`TOKEN_LIFE`] after what the user did. Any other
//! request marks the window until it gets focus, as the X11 urgency hint does.

use std::{
    collections::{HashMap, VecDeque},
    time::{Duration, Instant},
};

use smithay::{
    backend::input::TouchSlot,
    reexports::{
        wayland_protocols::xdg::activation::v1::server::{
            xdg_activation_token_v1::XdgActivationTokenV1,
            xdg_activation_v1::{Request, XdgActivationV1},
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, Resource, backend::ClientId, delegate_dispatch,
            delegate_global_dispatch, protocol::wl_surface::WlSurface,
        },
    },
    utils::Serial,
    wayland::xdg_activation::{
        ActivationTokenData, XdgActivationHandler, XdgActivationState, XdgActivationToken, XdgActivationTokenData,
    },
};
use tileception_core::{WindowId, world::Navigation};

use crate::{Tileception, outputs::AreaId};

/// How long after the user's action a token made from it lets a window take
/// focus.
const TOKEN_LIFE: Duration = Duration::from_secs(10);

/// A window that asked for attention.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Mark {
    window: WindowId,
    /// Only an X11 hint asked, which takes the mark away again when unset.
    hint: bool,
}

/// The marked windows, the one that asked last at the end.
#[derive(Debug, Default)]
struct Marks(Vec<Mark>);

impl Marks {
    /// Marks a window, or moves its mark to the end when it asks again.
    fn add(&mut self, window: WindowId, hint: bool) {
        let before = self.0.iter().position(|mark| mark.window == window).map(|index| self.0.remove(index));
        self.0.push(Mark { window, hint: hint && before.is_none_or(|mark| mark.hint) });
    }

    /// Keeps the marks of the windows `keep` says to; returns whether any went.
    fn retain(&mut self, keep: impl Fn(&Mark) -> bool) -> bool {
        let before = self.0.len();
        self.0.retain(keep);
        self.0.len() != before
    }

    fn contains(&self, window: WindowId) -> bool {
        self.0.iter().any(|mark| mark.window == window)
    }
}

/// The keys, clicks and touches sent to programs lately, by the client that
/// got each.
#[derive(Debug)]
struct Inputs<C> {
    sent: VecDeque<(Serial, C, Instant)>,
}

impl<C> Default for Inputs<C> {
    fn default() -> Self {
        Self { sent: VecDeque::new() }
    }
}

impl<C: PartialEq> Inputs<C> {
    fn add(&mut self, serial: Serial, client: C, now: Instant) {
        while self.sent.front().is_some_and(|(.., when)| now.saturating_duration_since(*when) > TOKEN_LIFE) {
            self.sent.pop_front();
        }
        self.sent.push_back((serial, client, now));
    }

    /// When `client` got the input with this serial, unless that is too long
    /// ago.
    fn received(&self, serial: Serial, client: &C, now: Instant) -> Option<Instant> {
        self.sent
            .iter()
            .rev()
            .find(|(sent, receiver, _)| *sent == serial && receiver == client)
            .map(|(.., when)| *when)
            .filter(|when| now.saturating_duration_since(*when) <= TOKEN_LIFE)
    }
}

/// Where the user was before going to a window that asked.
struct Place {
    area: AreaId,
    navigation: Navigation,
    fullscreen: Option<WindowId>,
    /// The window they went to: going on from there to the next one that
    /// asked keeps this place.
    reached: Option<WindowId>,
}

/// When the user did what a token was made from.
struct Since(Instant);

#[derive(Default)]
pub struct Attention {
    marks: Marks,
    back: Option<Place>,
    inputs: Inputs<ClientId>,
    /// The client each finger on the screen went to.
    touches: HashMap<TouchSlot, ClientId>,
}

impl Attention {
    pub(crate) fn marked(&self, window: WindowId) -> bool {
        self.marks.contains(window)
    }

    pub(crate) fn any_marked(&self, windows: impl IntoIterator<Item = WindowId>) -> bool {
        !self.marks.0.is_empty() && windows.into_iter().any(|window| self.marked(window))
    }

    /// The marked windows, the one that asked last at the end.
    pub(crate) fn windows(&self) -> impl DoubleEndedIterator<Item = WindowId> + '_ {
        self.marks.0.iter().map(|mark| mark.window)
    }
}

impl Tileception {
    /// Remembers a key or click given to the program with this surface.
    pub(crate) fn user_input(&mut self, serial: Serial, surface: Option<&WlSurface>) {
        if let Some(client) = surface.and_then(Resource::client) {
            self.attention.inputs.add(serial, client.id(), Instant::now());
        }
    }

    /// Remembers a finger put down on a program.
    pub(crate) fn user_touched(&mut self, slot: TouchSlot, serial: Serial, surface: Option<&WlSurface>) {
        self.user_input(serial, surface);
        match surface.and_then(Resource::client) {
            Some(client) => self.attention.touches.insert(slot, client.id()),
            None => self.attention.touches.remove(&slot),
        };
    }

    /// Remembers a finger lifted from the program it went down on.
    pub(crate) fn user_lifted(&mut self, slot: TouchSlot, serial: Serial) {
        if let Some(client) = self.attention.touches.remove(&slot) {
            self.attention.inputs.add(serial, client, Instant::now());
        }
    }

    /// A token for a program the user starts or answers through Tileception.
    pub(crate) fn launch_token(&mut self) -> String {
        self.expire_tokens();
        self.xdg_activation_state.create_external_token(None).0.to_string()
    }

    fn expire_tokens(&mut self) {
        self.xdg_activation_state.retain_tokens(|_, data| {
            let since = data.user_data.get::<Since>().map_or(data.timestamp, |since| since.0);
            since.elapsed() <= TOKEN_LIFE
        });
    }

    /// Uses a token up. Returns whether it was still valid: invalid ones are
    /// never kept.
    pub(crate) fn use_token(&mut self, token: &str) -> bool {
        self.expire_tokens();
        self.xdg_activation_state.remove_token(&XdgActivationToken::from(token.to_string()))
    }

    /// A window asks to come forward: it gets focus if `valid`, and is marked
    /// otherwise. A new window not in the layout yet gets focus as it opens.
    pub(crate) fn window_asks(&mut self, window: WindowId, valid: bool) {
        if self.area_for_window(window).is_none() || self.attends(window) {
            return;
        }
        // Not out of a game, nor behind the lock screen.
        self.game_mode_refresh();
        if valid && !self.is_locked() && !self.game_has_keys() {
            tracing::info!(window = window.0, "activated");
            self.fly_to_window(window);
        } else {
            self.request_attention(window, false);
        }
    }

    /// Marks a window until it gets focus. `hint` says that an X11 hint asks,
    /// which can be taken back.
    pub(crate) fn request_attention(&mut self, window: WindowId, hint: bool) {
        if self.area_for_window(window).is_none() || self.attends(window) {
            return;
        }
        tracing::info!(window = window.0, "asks for attention");
        self.attention.marks.add(window, hint);
        self.schedule_render();
    }

    /// An X11 window no longer asks: takes back a mark its hint made.
    pub(crate) fn withdraw_attention(&mut self, window: WindowId) {
        if self.attention.marks.retain(|mark| mark.window != window || !mark.hint) {
            self.schedule_render();
        }
    }

    /// Forgets a window that closed or went to another machine.
    pub(crate) fn clear_attention(&mut self, window: WindowId) {
        if self.attention.marks.retain(|mark| mark.window != window) {
            self.schedule_render();
        }
    }

    /// Takes the mark off the window in use, called once the layout settled
    /// on it.
    pub(crate) fn attention_given(&mut self) {
        if self.attention.marks.0.is_empty() {
            return;
        }
        let given: Vec<WindowId> = self.attention.windows().filter(|window| self.attends(*window)).collect();
        for window in given {
            self.clear_attention(window);
        }
    }

    /// Whether the user is in this window: it has focus on the active screen,
    /// or the dialog that keeps it waiting has.
    fn attends(&self, window: WindowId) -> bool {
        let Some(focus) = self.world.focus().filter(|_| self.is_active_output()) else { return false };
        focus == window || self.modal_dialog_of(window) == Some(focus)
    }

    /// Whether a window may do what would bring it forward, such as go
    /// fullscreen: it is in use, or opening. Marks it otherwise.
    pub(crate) fn may_come_forward(&mut self, window: WindowId) -> bool {
        if self.area_for_window(window).is_none() || self.attends(window) {
            return true;
        }
        self.request_attention(window, false);
        false
    }

    /// Goes to the window that asked last, wherever it is.
    pub(crate) fn go_to_attention(&mut self) {
        let asked = self.attention.windows().rev().find(|window| self.area_for_window(*window).is_some());
        let (Some(window), Some(area)) = (asked, self.active_area()) else { return };
        let focus = self.world.focus();
        let place = self.attention.back.take().filter(|place| focus.is_some() && place.reached == focus);
        let place = place.unwrap_or_else(|| Place {
            area,
            navigation: self.world.navigation(),
            fullscreen: self.fullscreen,
            reached: None,
        });
        self.fly_to_window(window);
        // A dialog of the window may have the focus instead.
        self.attention.back = Some(Place { reached: self.world.focus(), ..place });
    }

    /// Goes back to where the user was before `go_to_attention`.
    pub(crate) fn return_from_attention(&mut self) {
        let Some(place) = self.attention.back.take() else { return };
        if !self.activate_area(&place.area) {
            return;
        }
        if let Some(full) = self.fullscreen.filter(|full| Some(*full) != place.fullscreen) {
            self.set_fullscreen(full, false);
        }
        let now = self.now();
        self.world.restore_navigation(place.navigation, now);
        self.apply_layout();
        if let Some(full) = place.fullscreen.filter(|full| self.world.contains_window(*full)) {
            self.set_fullscreen(full, true);
        }
        self.persist_layout();
    }
}

impl XdgActivationHandler for Tileception {
    fn activation_state(&mut self) -> &mut XdgActivationState {
        &mut self.xdg_activation_state
    }

    /// Keeps a token made from something the user just did in the client that
    /// asks for it. The client gets any other token too, which only marks.
    fn token_created(&mut self, _token: XdgActivationToken, data: XdgActivationTokenData) -> bool {
        self.expire_tokens();
        let (Some(client), Some((serial, _))) = (&data.client_id, &data.serial) else { return false };
        let Some(since) = self.attention.inputs.received(*serial, client, Instant::now()) else { return false };
        data.user_data.insert_if_missing_threadsafe(|| Since(since));
        true
    }

    fn request_activation(&mut self, token: XdgActivationToken, _data: XdgActivationTokenData, surface: WlSurface) {
        let valid = self.use_token(&token);
        if let Some(window) = self.window_of_surface(&surface) {
            self.window_asks(window, valid);
        }
    }
}

// `delegate_xdg_activation!` without the requests, which are dispatched below.
delegate_global_dispatch!(Tileception: [XdgActivationV1: ()] => XdgActivationState);
delegate_dispatch!(Tileception: [XdgActivationTokenV1: ActivationTokenData] => XdgActivationState);

impl Dispatch<XdgActivationV1, ()> for Tileception {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &XdgActivationV1,
        request: Request,
        data: &(),
        display: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        // Smithay drops a request with a token it does not know. Here that
        // is a used, old or invalid one, which still asks for attention.
        if let Request::Activate { token, surface } = request {
            state.request_activation(token.into(), XdgActivationTokenData::default(), surface);
            return;
        }
        <XdgActivationState as Dispatch<XdgActivationV1, (), Self>>::request(
            state, client, resource, request, data, display, data_init,
        );
    }
}

#[cfg(test)]
#[path = "attention_client_tests.rs"]
#[allow(clippy::unwrap_used, reason = "test setup and assertions should fail immediately on unexpected errors")]
mod client_tests;

#[cfg(test)]
mod tests {
    use super::*;

    const ONE: WindowId = WindowId(1);
    const TWO: WindowId = WindowId(2);

    #[test]
    fn a_window_that_asks_again_asked_last() {
        let mut marks = Marks::default();
        marks.add(ONE, false);
        marks.add(TWO, false);
        marks.add(ONE, false);
        let order: Vec<WindowId> = marks.0.iter().map(|mark| mark.window).collect();
        assert_eq!(order, [TWO, ONE]);
        assert!(marks.retain(|mark| mark.window != ONE));
        assert!(!marks.contains(ONE) && marks.contains(TWO));
        assert!(!marks.retain(|mark| mark.window != ONE), "nothing left to take away");
    }

    #[test]
    fn only_a_mark_made_by_hints_alone_is_a_hints() {
        let mut marks = Marks::default();
        marks.add(ONE, true);
        marks.add(ONE, true);
        assert_eq!(marks.0, [Mark { window: ONE, hint: true }]);
        marks.add(ONE, false);
        marks.add(ONE, true);
        assert_eq!(marks.0, [Mark { window: ONE, hint: false }]);
    }

    #[test]
    fn an_input_counts_for_its_client_and_a_while() {
        let mut inputs = Inputs::default();
        let start = Instant::now();
        let (serial, other) = (Serial::from(7), Serial::from(8));
        inputs.add(serial, "browser", start);
        assert_eq!(inputs.received(serial, &"browser", start + TOKEN_LIFE), Some(start));
        assert_eq!(inputs.received(serial, &"chat", start), None, "another client's click");
        assert_eq!(inputs.received(other, &"browser", start), None, "no click or key");
        let late = start + TOKEN_LIFE + Duration::from_millis(1);
        assert_eq!(inputs.received(serial, &"browser", late), None, "too long ago");
        inputs.add(other, "browser", late);
        assert_eq!(inputs.sent.len(), 1, "old inputs are forgotten");
    }
}
