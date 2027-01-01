//! Activation as a program goes through it, over its Wayland connection.

use smithay::backend::input::ButtonState;
use tileception_core::WindowId;
use wayland_client::{Connection, Dispatch, QueueHandle};
use wayland_protocols::xdg::activation::v1::client::{xdg_activation_token_v1, xdg_activation_v1};

use crate::{
    input::BTN_LEFT,
    touch::client_tests::{Client, Desk, test_in_runtime_dir},
};

fn with_runtime_dir(name: &str, test: fn()) {
    test_in_runtime_dir(&format!("attention::client_tests::{name}"), test);
}

impl Desk {
    /// Three windows, with the last one in use.
    fn with_three_windows() -> (Self, [WindowId; 3]) {
        let mut desk = Desk::new("chat", Vec::new());
        // The client does not repaint for a new size, so windows are drawn
        // shrunk. They take clicks all the same.
        desk.state.config.file.general.min_live_scale = 0.0;
        let mut windows = vec![desk.state.world.focus().unwrap()];
        for app_id in ["browser", "mail"] {
            desk.open(app_id);
            windows.push(desk.state.world.focus().unwrap());
        }
        (desk, windows.try_into().unwrap())
    }

    /// Clicks in a window, and returns the serial its program got.
    fn click(&mut self, window: WindowId) -> u32 {
        let now = self.state.now();
        let drawn = self.state.drawn_windows(now);
        let content = drawn.iter().find(|drawn| drawn.window_id == window).unwrap().content;
        let middle = content.center();
        self.state.on_motion((middle.x, middle.y).into(), 1);
        self.client.serial = None;
        self.state.on_button(BTN_LEFT, ButtonState::Pressed, 2);
        self.state.on_button(BTN_LEFT, ButtonState::Released, 3);
        self.settle();
        assert_eq!(self.state.world.focus(), Some(window));
        self.client.serial.expect("the window gets the click")
    }

    fn activation(&self) -> xdg_activation_v1::XdgActivationV1 {
        self.globals.bind(&self.queue.handle(), 1..=1, ()).unwrap()
    }

    fn token(&mut self, serial: Option<u32>) -> String {
        let token = self.activation().get_activation_token(&self.queue.handle(), ());
        if let Some(serial) = serial {
            token.set_serial(serial, &self.seat);
        }
        token.commit();
        self.settle();
        self.client.token.take().expect("every request for a token is answered")
    }

    /// Asks for the window opened as number `index` to come forward.
    fn activate(&mut self, index: usize, token: &str) {
        self.activation().activate(token.into(), &self.surfaces[index]);
        self.settle();
    }

    fn marked(&self) -> Vec<WindowId> {
        self.state.attention.windows().collect()
    }
}

impl Dispatch<xdg_activation_token_v1::XdgActivationTokenV1, ()> for Client {
    fn event(
        client: &mut Self,
        _: &xdg_activation_token_v1::XdgActivationTokenV1,
        event: xdg_activation_token_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_activation_token_v1::Event::Done { token } = event {
            client.token = Some(token);
        }
    }
}

wayland_client::delegate_noop!(Client: ignore xdg_activation_v1::XdgActivationV1);

#[test]
fn a_click_lets_another_window_take_focus_once() {
    with_runtime_dir("a_click_lets_another_window_take_focus_once", || {
        let (mut desk, [chat, browser, _]) = Desk::with_three_windows();
        let serial = desk.click(chat);
        let token = desk.token(Some(serial));
        desk.activate(1, &token);
        assert_eq!(desk.state.world.focus(), Some(browser));
        assert_eq!(desk.marked(), []);
        // The same token does not work again.
        desk.click(chat);
        desk.activate(1, &token);
        assert_eq!(desk.state.world.focus(), Some(chat));
        assert_eq!(desk.marked(), [browser]);
        // Focus takes the mark away.
        desk.click(browser);
        assert_eq!(desk.marked(), []);
    });
}

#[test]
fn a_token_without_a_click_or_key_only_marks() {
    with_runtime_dir("a_token_without_a_click_or_key_only_marks", || {
        let (mut desk, [chat, browser, mail]) = Desk::with_three_windows();
        let serial = desk.click(mail);
        let without = desk.token(None);
        desk.activate(0, &without);
        let wrong = desk.token(Some(serial.wrapping_add(1000)));
        desk.activate(1, &wrong);
        desk.activate(0, "made up");
        assert_eq!(desk.state.world.focus(), Some(mail));
        assert_eq!(desk.marked(), [browser, chat], "the one that asked last is at the end");
        // The window in use needs no mark.
        desk.activate(2, "made up");
        assert_eq!(desk.marked(), [browser, chat]);
    });
}

#[test]
fn going_to_the_windows_that_asked_and_back() {
    with_runtime_dir("going_to_the_windows_that_asked_and_back", || {
        let (mut desk, [chat, browser, mail]) = Desk::with_three_windows();
        desk.activate(0, "none");
        desk.activate(1, "none");
        desk.state.execute(crate::commands::parse("attention").unwrap()).unwrap();
        assert_eq!((desk.state.world.focus(), desk.marked()), (Some(browser), vec![chat]));
        desk.state.execute(crate::commands::parse("attention").unwrap()).unwrap();
        assert_eq!((desk.state.world.focus(), desk.marked()), (Some(chat), vec![]));
        desk.state.execute(crate::commands::parse("attention").unwrap()).unwrap();
        assert_eq!(desk.state.world.focus(), Some(chat), "nothing else asks");
        desk.state.execute(crate::commands::parse("attention back").unwrap()).unwrap();
        assert_eq!(desk.state.world.focus(), Some(mail), "where it started, not the window in between");
        desk.state.execute(crate::commands::parse("attention back").unwrap()).unwrap();
        assert_eq!(desk.state.world.focus(), Some(mail));
    });
}

#[test]
fn a_game_keeps_the_focus() {
    with_runtime_dir("a_game_keeps_the_focus", || {
        let (mut desk, [chat, browser, _]) = Desk::with_three_windows();
        let serial = desk.click(chat);
        desk.state.execute(crate::commands::parse("game-mode on").unwrap()).unwrap();
        assert!(desk.state.game_has_keys());
        let token = desk.token(Some(serial));
        desk.activate(1, &token);
        assert_eq!(desk.state.world.focus(), Some(chat));
        assert_eq!(desk.marked(), [browser]);
    });
}
