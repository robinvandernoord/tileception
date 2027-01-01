use std::{fs::File, io::Write as _, os::fd::AsFd as _, os::unix::net::UnixStream, sync::Arc, time::Duration};

use smithay::{
    backend::input::ButtonState,
    input::pointer::ButtonEvent,
    output::{Mode as OutputMode, Output, PhysicalProperties, Subpixel},
    reexports::{
        calloop::EventLoop,
        rustix::fs::{MemfdFlags, memfd_create},
        wayland_server::Display,
    },
    utils::{SERIAL_COUNTER, Transform},
};
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle, WEnum,
    globals::{GlobalList, GlobalListContents, registry_queue_init},
    protocol::{
        wl_buffer, wl_callback, wl_compositor, wl_pointer, wl_registry, wl_seat, wl_shm, wl_shm_pool, wl_surface,
        wl_touch,
    },
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

use crate::{Tileception, config::Config, input::BTN_LEFT, rules::WindowRule};

/// Set in the process that runs a test, which needs a runtime directory of
/// its own for the compositor's socket.
const INSIDE: &str = "TILECEPTION_TOUCH_TEST";

/// Scroll tolerance for events quantized to 1/256 of a unit.
const ROUNDING: f64 = 0.1;

#[derive(Debug, Clone, PartialEq)]
enum Got {
    Down(i32),
    Move(i32),
    Up(i32),
    Cancel,
    Press,
    /// Down the page is positive, as the protocol has it.
    Scroll(f64),
    Stop,
}

#[derive(Default)]
pub(crate) struct Client {
    got: Vec<Got>,
    /// The serial of the last button press or release.
    pub(crate) serial: Option<u32>,
    /// The activation token asked for last.
    pub(crate) token: Option<String>,
    configured: Option<(xdg_surface::XdgSurface, u32)>,
    size: (i32, i32),
    answered: bool,
}

pub(crate) struct Desk {
    event_loop: EventLoop<'static, Tileception>,
    pub(crate) state: Tileception,
    connection: Connection,
    pub(crate) globals: GlobalList,
    pub(crate) queue: EventQueue<Client>,
    pub(crate) client: Client,
    pub(crate) seat: wl_seat::WlSeat,
    /// The windows' surfaces, in the order they opened.
    pub(crate) surfaces: Vec<wl_surface::WlSurface>,
    time: u32,
}

impl Desk {
    /// A desktop with one window, which fills it.
    pub(crate) fn new(app_id: &str, rules: Vec<WindowRule>) -> Self {
        let mut config = Config::default_config();
        config.file.rules = rules;
        Self::with_config(app_id, config)
    }

    fn with_config(app_id: &str, config: Config) -> Self {
        let mut event_loop: EventLoop<Tileception> = EventLoop::try_new().unwrap();
        let no_apps = tileception_apps::AppIndex::scan(&[], "");
        let mut state = Tileception::new(&mut event_loop, Display::new().unwrap(), config, false, no_apps);
        let output = Output::new(
            "test".into(),
            PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: "Tileception".into(),
                model: "Test".into(),
            },
        );
        let mode = OutputMode { size: (1280, 800).into(), refresh: 60_000 };
        output.change_current_state(Some(mode), Some(Transform::Normal), None, Some((0, 0).into()));
        output.set_preferred(mode);
        state.connect_output(output);

        let (server, socket) = UnixStream::pair().unwrap();
        state.display_handle.insert_client(server, Arc::new(crate::state::ClientState::default())).unwrap();
        // The globals need an answer while the compositor runs on this thread.
        let connecting = std::thread::spawn(move || {
            let connection = Connection::from_socket(socket).unwrap();
            let (globals, queue) = registry_queue_init::<Client>(&connection).unwrap();
            (connection, globals, queue)
        });
        while !connecting.is_finished() {
            event_loop.dispatch(Some(Duration::from_millis(5)), &mut state).unwrap();
            state.display_handle.flush_clients().unwrap();
        }
        let (connection, globals, queue) = connecting.join().unwrap();
        let seat: wl_seat::WlSeat = globals.bind(&queue.handle(), 5..=8, ()).unwrap();
        seat.get_pointer(&queue.handle(), ());
        seat.get_touch(&queue.handle(), ());
        let client = Client::default();
        let surfaces = Vec::new();
        let mut desk = Desk { event_loop, state, connection, globals, queue, client, seat, surfaces, time: 1000 };
        desk.open(app_id);
        desk.client.got.clear();
        desk
    }

    /// Opens a window, beside those already there.
    pub(crate) fn open(&mut self, app_id: &str) {
        let handle = self.queue.handle();
        let compositor: wl_compositor::WlCompositor = self.globals.bind(&handle, 4..=6, ()).unwrap();
        let shell: xdg_wm_base::XdgWmBase = self.globals.bind(&handle, 1..=1, ()).unwrap();
        let shm: wl_shm::WlShm = self.globals.bind(&handle, 1..=1, ()).unwrap();
        let surface = compositor.create_surface(&handle, ());
        let toplevel = shell.get_xdg_surface(&surface, &handle, ()).get_toplevel(&handle, ());
        toplevel.set_app_id(app_id.into());
        surface.commit();
        self.settle();
        self.paint(&shm, &surface);
        // The window opens with an animation.
        self.state.world.finish_animation();
        self.state.apply_layout();
        self.settle();
        self.paint(&shm, &surface);
        self.surfaces.push(surface);
    }

    /// Draws the window at each configured size until the size stabilises.
    fn paint(&mut self, shm: &wl_shm::WlShm, surface: &wl_surface::WlSurface) {
        let handle = self.queue.handle();
        while let Some((shell_surface, serial)) = self.client.configured.take() {
            shell_surface.ack_configure(serial);
            let (width, height) = self.client.size;
            let mut file = File::from(memfd_create(c"tileception-touch-test", MemfdFlags::CLOEXEC).unwrap());
            file.write_all(&vec![0; (width * height * 4) as usize]).unwrap();
            let pool = shm.create_pool(file.as_fd(), width * height * 4, &handle, ());
            let buffer = pool.create_buffer(0, width, height, width * 4, wl_shm::Format::Xrgb8888, &handle, ());
            surface.attach(Some(&buffer), 0, 0);
            surface.commit();
            self.settle();
        }
    }

    /// Runs both sides until the client has everything sent to it so far.
    pub(crate) fn settle(&mut self) {
        // The second exchange delivers replies to requests from the first.
        for _ in 0..2 {
            self.client.answered = false;
            self.connection.display().sync(&self.queue.handle(), ());
            while !self.client.answered {
                self.connection.flush().unwrap();
                self.event_loop.dispatch(Some(Duration::from_millis(1)), &mut self.state).unwrap();
                self.state.display_handle.flush_clients().unwrap();
                if let Some(guard) = self.queue.prepare_read() {
                    // Try again on the next pass if no data is ready.
                    let _ = guard.read();
                }
                self.queue.dispatch_pending(&mut self.client).unwrap();
            }
        }
    }

    /// Returns events received since the last call.
    fn got(&mut self) -> Vec<Got> {
        self.settle();
        std::mem::take(&mut self.client.got)
    }

    /// Converts scroll events in `got` from window points to screen distance.
    /// The window is drawn slightly smaller than its logical size.
    fn scrolled(&self, got: &[Got]) -> f64 {
        let drawn = self.state.drawn_windows(self.state.now());
        scrolled(got) * drawn[0].scale.1
    }

    /// One finger, in a frame of its own.
    fn finger(&mut self, finger: u32, down: bool, position: Option<(f64, f64)>) {
        self.time += 5;
        self.state.inject_finger(finger, down, position, self.time);
    }

    /// Two fingers side by side, down in the middle of the window.
    fn two_down(&mut self) {
        self.finger(0, true, Some((600.0, 400.0)));
        self.finger(1, true, Some((680.0, 400.0)));
    }

    fn two_move(&mut self, down: f64) {
        self.finger(0, false, Some((600.0, 400.0 + down)));
        self.finger(1, false, Some((680.0, 400.0 + down)));
    }
}

/// Runs `test` in a process with a runtime directory, which CI may not have.
fn with_runtime_dir(name: &str, test: fn()) {
    test_in_runtime_dir(&format!("touch::client_tests::{name}"), test);
}

/// The same for a test anywhere in this crate, by its full name.
pub(crate) fn test_in_runtime_dir(name: &str, test: fn()) {
    if std::env::var_os(INSIDE).is_some() {
        return test();
    }
    let runtime = std::env::temp_dir().join(format!("tileception-{}-{}", name.replace("::", "-"), std::process::id()));
    std::fs::create_dir_all(&runtime).unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--nocapture"])
        .env(INSIDE, "1")
        .env("XDG_RUNTIME_DIR", &runtime)
        .output()
        .unwrap();
    std::fs::remove_dir_all(&runtime).unwrap();
    let (said, complained) = (String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    assert!(output.status.success() && said.contains("1 passed"), "{said}\n{complained}");
}

fn scrolled(got: &[Got]) -> f64 {
    got.iter().map(|event| if let Got::Scroll(amount) = event { *amount } else { 0.0 }).sum()
}

fn rule(touch_scroll: bool) -> Vec<WindowRule> {
    vec![WindowRule { app_id: Some("*".into()), touch_scroll: Some(touch_scroll), ..Default::default() }]
}

#[test]
fn two_fingers_scroll_a_listed_window() {
    with_runtime_dir("two_fingers_scroll_a_listed_window", || {
        let mut desk = Desk::new("org.gnome.Console", Vec::new());
        desk.two_down();
        assert_eq!(desk.got(), [Got::Down(0)], "the second finger is not the program's");
        desk.two_move(100.0);
        let got = desk.got();
        assert_eq!(got.iter().filter(|event| **event == Got::Up(0)).count(), 1, "{got:?}");
        assert!(matches!(got[0], Got::Up(0)), "the press ends before the scrolling: {got:?}");
        assert!(got[1..].iter().all(|event| matches!(event, Got::Scroll(_))), "{got:?}");
        // Count the full finger travel, including motion before the threshold.
        assert!((desk.scrolled(&got) + 100.0 * 0.4).abs() < ROUNDING, "{got:?}");
        desk.finger(0, false, None);
        assert_eq!(desk.got(), [Got::Stop], "so the program can go on by itself");
        desk.finger(1, false, Some((680.0, 300.0)));
        desk.finger(1, false, None);
        assert_eq!(desk.got(), [], "the finger left over does nothing");
        desk.finger(0, true, Some((600.0, 400.0)));
        assert_eq!(desk.got(), [Got::Down(0)], "and the next touch is an ordinary one");
    });
}

#[test]
fn a_swipe_in_one_frame_scrolls_too() {
    with_runtime_dir("a_swipe_in_one_frame_scrolls_too", || {
        let mut desk = Desk::new("org.gnome.Console", Vec::new());
        desk.state.pointer = (640.0, 400.0).into();
        let gesture = crate::gestures::GestureKey::Touch(2, crate::gestures::Motion::Up);
        desk.state.inject_touch_gesture(gesture, 2000);
        let got = desk.got();
        assert!((desk.scrolled(&got) - 160.0 * 0.4).abs() < ROUNDING, "{got:?}");
        assert_eq!(got.last(), Some(&Got::Stop), "{got:?}");
        assert!(!got.contains(&Got::Press), "{got:?}");
    });
}

#[test]
fn one_finger_and_taps_stay_with_a_listed_window() {
    with_runtime_dir("one_finger_and_taps_stay_with_a_listed_window", || {
        let mut desk = Desk::new("org.gnome.Console", Vec::new());
        desk.state.inject_touch((600.0, 400.0), (600.0, 500.0), 2000);
        let got = desk.got();
        assert_eq!((got.first(), got.last()), (Some(&Got::Down(0)), Some(&Got::Up(0))), "{got:?}");
        assert!(got[1..got.len() - 1].iter().all(|event| *event == Got::Move(0)), "{got:?}");
        // Two fingers that do not move are a tap with the first.
        desk.two_down();
        desk.finger(0, false, None);
        desk.finger(1, false, None);
        assert_eq!(desk.got(), [Got::Down(0), Got::Up(0)]);
        // A second finger that only brushes the screen leaves the first alone.
        desk.two_down();
        desk.finger(1, false, None);
        desk.finger(0, false, Some((600.0, 500.0)));
        desk.finger(0, false, None);
        assert_eq!(desk.got(), [Got::Down(0), Got::Move(0), Got::Up(0)]);
    });
}

#[test]
fn a_button_no_program_holds_does_not_stop_scrolling() {
    with_runtime_dir("a_button_no_program_holds_does_not_stop_scrolling", || {
        let mut desk = Desk::new("org.gnome.Console", Vec::new());
        // What a tap on the desktop leaves when the launcher takes its release.
        let pointer = desk.state.seat.get_pointer().unwrap();
        let (serial, state) = (SERIAL_COUNTER.next_serial(), ButtonState::Pressed);
        pointer.button(&mut desk.state, &ButtonEvent { button: BTN_LEFT, state, serial, time: 1 });
        assert!(pointer.is_grabbed());
        desk.two_down();
        desk.two_move(100.0);
        let got = desk.got();
        assert!(scrolled(&got) < 0.0 && !got.contains(&Got::Press), "{got:?}");
    });
}

#[test]
fn a_third_finger_makes_it_a_gesture() {
    with_runtime_dir("a_third_finger_makes_it_a_gesture", || {
        let mut desk = Desk::new("org.gnome.Console", Vec::new());
        desk.two_down();
        desk.finger(2, true, Some((760.0, 400.0)));
        assert_eq!(desk.got(), [Got::Down(0), Got::Move(0), Got::Cancel], "lifting it would click what is under it");
        desk.two_move(30.0);
        assert_eq!(desk.got(), []);
    });
}

#[test]
fn movement_too_short_to_scroll_reaches_the_program() {
    with_runtime_dir("movement_too_short_to_scroll_reaches_the_program", || {
        let mut desk = Desk::new("org.gnome.Console", Vec::new());
        // The midpoint moves half as far as the first finger.
        for (lifted, left) in [(1, 0), (0, 1)] {
            desk.two_down();
            desk.finger(0, false, Some((600.0, 412.0)));
            assert_eq!(desk.got(), [Got::Down(0)]);
            desk.finger(lifted, false, None);
            desk.finger(left, false, None);
            assert_eq!(desk.got(), [Got::Move(0), Got::Up(0)], "finger {lifted} lifted first");
        }
    });
}

#[test]
fn the_window_that_has_the_first_finger_decides() {
    with_runtime_dir("the_window_that_has_the_first_finger_decides", || {
        let mut desk = Desk::new("firefox", Vec::new());
        desk.finger(0, true, Some((900.0, 400.0)));
        // The terminal moves under the finger, which remains bound to the browser.
        desk.open("org.gnome.Console");
        let under = desk.state.touch_window((900.0, 400.0).into()).unwrap();
        assert!(desk.state.touch_scroll_speed(under).is_some(), "the terminal is under the finger");
        desk.finger(1, true, Some((980.0, 400.0)));
        desk.finger(0, false, Some((900.0, 500.0)));
        desk.finger(1, false, Some((980.0, 500.0)));
        assert_eq!(desk.got(), [Got::Down(0), Got::Down(1), Got::Move(0), Got::Move(1)]);
    });
}

#[test]
fn a_held_divider_stays_where_it_is() {
    with_runtime_dir("a_held_divider_stays_where_it_is", || {
        let mut config = Config::default_config();
        config.file.outputs.insert("test".into(), toml::from_str("split = 2").unwrap());
        let mut desk = Desk::with_config("org.gnome.Console", config);
        let widths = |desk: &Desk| desk.state.area_clip().unwrap();
        let before = widths(&desk);
        desk.state.on_motion((640.0, 400.0).into(), 1);
        desk.state.on_button(BTN_LEFT, ButtonState::Pressed, 1);
        assert!(desk.state.outputs.boundary_drag.is_some());
        desk.client.got.clear();
        let two_fingers = |desk: &mut Desk| {
            desk.finger(0, true, Some((300.0, 400.0)));
            desk.finger(1, true, Some((380.0, 400.0)));
            desk.finger(0, false, Some((300.0, 500.0)));
            desk.finger(1, false, Some((380.0, 500.0)));
            desk.finger(0, false, None);
            desk.finger(1, false, None);
            scrolled(&desk.got())
        };
        assert_eq!(two_fingers(&mut desk), 0.0);
        assert_eq!(widths(&desk), before);
        desk.state.on_button(BTN_LEFT, ButtonState::Released, 2);
        assert!(two_fingers(&mut desk) < 0.0, "they scroll again once it is let go");
        assert_eq!(widths(&desk), before);
    });
}

#[test]
fn a_gesture_from_a_held_divider_lets_go_of_it() {
    with_runtime_dir("a_gesture_from_a_held_divider_lets_go_of_it", || {
        let mut config = Config::default_config();
        config.file.outputs.insert("test".into(), toml::from_str("split = 2").unwrap());
        let mut desk = Desk::with_config("org.gnome.Console", config);
        let before = desk.state.area_clip().unwrap();
        desk.finger(0, true, Some((640.0, 400.0)));
        assert!(desk.state.outputs.boundary_drag.is_some());
        desk.finger(1, true, Some((300.0, 400.0)));
        desk.finger(2, true, Some((380.0, 400.0)));
        assert!(desk.state.outputs.boundary_drag.is_none());
        for finger in 0..3 {
            desk.finger(finger, false, None);
        }
        desk.client.got.clear();
        desk.finger(0, true, Some((300.0, 400.0)));
        desk.finger(1, true, Some((380.0, 400.0)));
        desk.finger(0, false, Some((300.0, 500.0)));
        desk.finger(1, false, Some((380.0, 500.0)));
        assert!(scrolled(&desk.got()) < 0.0, "the next two fingers scroll");
        assert_eq!(desk.state.area_clip().unwrap(), before, "and the divider stays where it was");
    });
}

#[test]
fn a_gesture_from_a_held_slider_lets_go_of_it() {
    with_runtime_dir("a_gesture_from_a_held_slider_lets_go_of_it", || {
        let mut desk = Desk::new("org.gnome.Console", Vec::new());
        // As a finger on a slider leaves it, without a panel to press.
        desk.state.media.drag = Some((crate::media::SliderId::Mic, std::time::Instant::now(), 40));
        desk.state.touch.mode = Some(super::Mode::Pointer(Some(0).into()));
        desk.state.touch_cancel(1);
        assert!(desk.state.media.drag.is_none());
        desk.two_down();
        desk.two_move(100.0);
        assert!(scrolled(&desk.got()) < 0.0, "the next two fingers scroll");
    });
}

#[test]
fn unlisted_windows_get_every_finger() {
    with_runtime_dir("unlisted_windows_get_every_finger", || {
        let mut desk = Desk::new("firefox", Vec::new());
        desk.two_down();
        desk.two_move(100.0);
        desk.finger(0, false, None);
        desk.finger(1, false, None);
        let expected = [Got::Down(0), Got::Down(1), Got::Move(0), Got::Move(1), Got::Up(0), Got::Up(1)];
        assert_eq!(desk.got(), expected);
    });
}

#[test]
fn a_rule_overrides_the_list() {
    with_runtime_dir("a_rule_overrides_the_list", || {
        let mut desk = Desk::new("org.gnome.Console", rule(false));
        desk.two_down();
        desk.two_move(100.0);
        let got = desk.got();
        assert!(got.contains(&Got::Down(1)) && scrolled(&got) == 0.0, "{got:?}");
        let mut desk = Desk::new("firefox", rule(true));
        desk.two_down();
        desk.two_move(100.0);
        let got = desk.got();
        assert!(!got.contains(&Got::Down(1)) && scrolled(&got) < 0.0, "{got:?}");
    });
}

impl Dispatch<wl_touch::WlTouch, ()> for Client {
    fn event(
        client: &mut Self,
        _: &wl_touch::WlTouch,
        event: wl_touch::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        client.got.push(match event {
            wl_touch::Event::Down { id: finger, .. } => Got::Down(finger),
            wl_touch::Event::Motion { id: finger, .. } => Got::Move(finger),
            wl_touch::Event::Up { id: finger, .. } => Got::Up(finger),
            wl_touch::Event::Cancel => Got::Cancel,
            _ => return,
        });
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for Client {
    fn event(
        client: &mut Self,
        _: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let vertical = WEnum::Value(wl_pointer::Axis::VerticalScroll);
        client.got.push(match event {
            wl_pointer::Event::Button { serial, .. } => {
                client.serial = Some(serial);
                Got::Press
            }
            wl_pointer::Event::Axis { axis, value, .. } if axis == vertical => Got::Scroll(value),
            wl_pointer::Event::AxisStop { axis, .. } if axis == vertical => Got::Stop,
            _ => return,
        });
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for Client {
    fn event(
        client: &mut Self,
        surface: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            client.configured = Some((surface.clone(), serial));
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for Client {
    fn event(
        client: &mut Self,
        _: &xdg_toplevel::XdgToplevel,
        event: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_toplevel::Event::Configure { width, height, .. } = event {
            client.size = (width, height);
        }
    }
}

impl Dispatch<wl_callback::WlCallback, ()> for Client {
    fn event(
        client: &mut Self,
        _: &wl_callback::WlCallback,
        _: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        client.answered = true;
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Client {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

wayland_client::delegate_noop!(Client: ignore wl_compositor::WlCompositor);
wayland_client::delegate_noop!(Client: ignore wl_surface::WlSurface);
wayland_client::delegate_noop!(Client: ignore wl_seat::WlSeat);
wayland_client::delegate_noop!(Client: ignore wl_shm::WlShm);
wayland_client::delegate_noop!(Client: ignore wl_shm_pool::WlShmPool);
wayland_client::delegate_noop!(Client: ignore wl_buffer::WlBuffer);
wayland_client::delegate_noop!(Client: ignore xdg_wm_base::XdgWmBase);
