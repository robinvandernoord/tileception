//! The two-finger pan as a program sees it: a real Wayland client in a
//! window, which records the touch and pointer events it gets.

use std::{
    fs::File,
    os::{fd::AsFd, unix::net::UnixStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use smithay::{
    backend::input::TouchSlot,
    output::{Mode as OutputMode, Output, PhysicalProperties, Subpixel},
    reexports::{
        calloop::EventLoop,
        rustix::fs::{MemfdFlags, memfd_create},
        wayland_server::Display,
    },
    utils::{Logical, Point, Transform},
};
use wayland_client::{
    Connection, Dispatch, QueueHandle, WEnum, delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{wl_buffer, wl_compositor, wl_pointer, wl_registry, wl_seat, wl_shm, wl_shm_pool, wl_surface, wl_touch},
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

use crate::Tileception;

/// What the program got, one line per event.
type Log = Arc<Mutex<Vec<String>>>;

struct Program {
    log: Log,
    /// How many windows have been drawn.
    mapped: Arc<AtomicUsize>,
    shm: wl_shm::WlShm,
    windows: Vec<Window>,
    devices: Option<(wl_touch::WlTouch, wl_pointer::WlPointer)>,
}

struct Window {
    surface: wl_surface::WlSurface,
    size: (i32, i32),
    buffer: Option<wl_buffer::WlBuffer>,
}

impl Program {
    fn note(&self, line: String) {
        self.log.lock().expect("log").push(line);
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Program {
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

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for Program {
    fn event(
        _: &mut Self,
        base: &xdg_wm_base::XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            base.pong(serial);
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, usize> for Program {
    fn event(
        program: &mut Self,
        _: &xdg_toplevel::XdgToplevel,
        event: xdg_toplevel::Event,
        index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_toplevel::Event::Configure { width, height, .. } = event
            && width > 0
            && height > 0
        {
            program.windows[*index].size = (width, height);
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, usize> for Program {
    fn event(
        program: &mut Self,
        xdg: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        index: &usize,
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        let xdg_surface::Event::Configure { serial } = event else { return };
        xdg.ack_configure(serial);
        let shm = program.shm.clone();
        let window = &mut program.windows[*index];
        let (width, height) = window.size;
        let length = width * height * 4;
        let file = File::from(memfd_create(c"tileception-touch-test", MemfdFlags::CLOEXEC).expect("memfd"));
        file.set_len(length as u64).expect("buffer size");
        let pool = shm.create_pool(file.as_fd(), length, queue, ());
        let buffer = pool.create_buffer(0, width, height, width * 4, wl_shm::Format::Argb8888, queue, ());
        pool.destroy();
        window.surface.attach(Some(&buffer), 0, 0);
        window.surface.damage_buffer(0, 0, width, height);
        window.surface.commit();
        let first = window.buffer.is_none();
        if let Some(old) = window.buffer.replace(buffer) {
            old.destroy();
        }
        if first {
            program.mapped.fetch_add(1, Ordering::SeqCst);
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for Program {
    fn event(
        program: &mut Self,
        seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities { capabilities: WEnum::Value(capabilities) } = event
            && capabilities.contains(wl_seat::Capability::Touch)
            && capabilities.contains(wl_seat::Capability::Pointer)
            && program.devices.is_none()
        {
            program.devices = Some((seat.get_touch(queue, ()), seat.get_pointer(queue, ())));
        }
    }
}

impl Dispatch<wl_touch::WlTouch, ()> for Program {
    fn event(
        program: &mut Self,
        _: &wl_touch::WlTouch,
        event: wl_touch::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let line = match event {
            wl_touch::Event::Down { id: finger, .. } => format!("touch down {finger}"),
            wl_touch::Event::Up { id: finger, .. } => format!("touch up {finger}"),
            wl_touch::Event::Motion { id: finger, .. } => format!("touch motion {finger}"),
            wl_touch::Event::Cancel => "touch cancel".into(),
            wl_touch::Event::Frame => "touch frame".into(),
            _ => return,
        };
        program.note(line);
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for Program {
    fn event(
        program: &mut Self,
        _: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let line = match event {
            wl_pointer::Event::Enter { .. } => "pointer enter".into(),
            wl_pointer::Event::Leave { .. } => "pointer leave".into(),
            wl_pointer::Event::Button { state, .. } => format!("pointer button {state:?}"),
            wl_pointer::Event::AxisSource { axis_source: WEnum::Value(source) } => format!("axis source {source:?}"),
            wl_pointer::Event::Axis { axis: WEnum::Value(axis), value, .. } => format!("axis {axis:?} {value}"),
            wl_pointer::Event::AxisStop { axis: WEnum::Value(axis), .. } => format!("axis stop {axis:?}"),
            _ => return,
        };
        program.note(line);
    }
}

delegate_noop!(Program: ignore wl_compositor::WlCompositor);
delegate_noop!(Program: ignore wl_surface::WlSurface);
delegate_noop!(Program: ignore wl_shm::WlShm);
delegate_noop!(Program: ignore wl_shm_pool::WlShmPool);
delegate_noop!(Program: ignore wl_buffer::WlBuffer);

/// Runs a program with `count` windows until the compositor goes away.
fn run_program(stream: UnixStream, count: usize, log: Log, mapped: Arc<AtomicUsize>) {
    let connection = Connection::from_socket(stream).expect("connection");
    let (globals, mut queue) = registry_queue_init::<Program>(&connection).expect("registry");
    let handle = queue.handle();
    let compositor: wl_compositor::WlCompositor = globals.bind(&handle, 4..=6, ()).expect("wl_compositor");
    let shm: wl_shm::WlShm = globals.bind(&handle, 1..=1, ()).expect("wl_shm");
    let base: xdg_wm_base::XdgWmBase = globals.bind(&handle, 1..=1, ()).expect("xdg_wm_base");
    let _seat: wl_seat::WlSeat = globals.bind(&handle, 5..=7, ()).expect("wl_seat");
    let mut windows = Vec::new();
    let mut roles = Vec::new();
    for index in 0..count {
        let surface = compositor.create_surface(&handle, ());
        let xdg = base.get_xdg_surface(&surface, &handle, index);
        let toplevel = xdg.get_toplevel(&handle, index);
        toplevel.set_app_id("touch-test".into());
        surface.commit();
        windows.push(Window { surface, size: (640, 480), buffer: None });
        roles.push((xdg, toplevel));
    }
    let mut program = Program { log, mapped, shm, windows, devices: None };
    while queue.blocking_dispatch(&mut program).is_ok() {}
}

/// A compositor with one screen and the program's windows on it.
struct Desktop {
    event_loop: EventLoop<'static, Tileception>,
    state: Tileception,
    log: Log,
    time: u32,
}

impl Desktop {
    fn new(windows: usize) -> Option<Self> {
        if std::env::var_os("XDG_RUNTIME_DIR").is_none() {
            // CI provides one, so a pass there means the test ran.
            assert!(std::env::var_os("CI").is_none(), "the compositor needs XDG_RUNTIME_DIR for its socket");
            eprintln!("skipped: the compositor needs XDG_RUNTIME_DIR for its socket");
            return None;
        }
        let mut event_loop = EventLoop::try_new().expect("event loop");
        let display = Display::new().expect("display");
        let config = crate::config::Config::parse(crate::config::DEFAULT).expect("default config");
        let mut state = Tileception::new(&mut event_loop, display, config, false);
        let output = Output::new(
            "headless".into(),
            PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: "Test".into(),
                model: "Test".into(),
            },
        );
        let mode = OutputMode { size: (1280, 800).into(), refresh: 60_000 };
        output.change_current_state(Some(mode), Some(Transform::Normal), None, Some((0, 0).into()));
        output.set_preferred(mode);
        state.connect_output(output);
        let (ours, theirs) = UnixStream::pair().expect("socket pair");
        state.display_handle.insert_client(ours, Arc::new(crate::state::ClientState::default())).expect("client");
        let log = Log::default();
        let mapped = Arc::new(AtomicUsize::new(0));
        {
            let (log, mapped) = (log.clone(), mapped.clone());
            std::thread::spawn(move || run_program(theirs, windows, log, mapped));
        }
        let mut desktop = Self { event_loop, state, log, time: 1000 };
        let centre = desktop.centre();
        desktop.until(|desktop| {
            mapped.load(Ordering::SeqCst) == windows
                && desktop.state.windows.len() == windows
                && (windows > 1 || desktop.state.surface_under(centre).is_some())
        });
        Some(desktop)
    }

    fn centre(&self) -> Point<f64, Logical> {
        let screen = self.state.output_rect();
        (screen.x + screen.w / 2.0, screen.y + screen.h / 2.0).into()
    }

    /// Runs the compositor until `done`, or fails after a few seconds.
    fn until(&mut self, done: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done(self) {
            assert!(Instant::now() < deadline, "timed out; the program got {:?}", self.log.lock().expect("log"));
            self.event_loop.dispatch(Some(Duration::from_millis(5)), &mut self.state).expect("dispatch");
            let _ = self.state.display_handle.flush_clients();
        }
    }

    /// Lets the program read everything sent so far and returns it,
    /// starting afresh.
    fn take(&mut self) -> Vec<String> {
        let _ = self.state.display_handle.flush_clients();
        let deadline = Instant::now() + Duration::from_millis(300);
        while Instant::now() < deadline {
            self.event_loop.dispatch(Some(Duration::from_millis(5)), &mut self.state).expect("dispatch");
            let _ = self.state.display_handle.flush_clients();
        }
        std::mem::take(&mut *self.log.lock().expect("log"))
    }

    fn tick(&mut self) -> u32 {
        self.time += 16;
        self.time
    }

    fn point_at(&self, offset: (f64, f64)) -> Point<f64, Logical> {
        self.centre() + Point::from(offset)
    }

    fn down(&mut self, slot: u32, offset: (f64, f64)) {
        let (pos, time) = (self.point_at(offset), self.tick());
        self.state.touch_down(TouchSlot::from(Some(slot)), pos, time);
    }

    fn motion(&mut self, slot: u32, offset: (f64, f64)) {
        let (pos, time) = (self.point_at(offset), self.tick());
        self.state.touch_motion(TouchSlot::from(Some(slot)), pos, time);
    }

    fn lift(&mut self, slot: u32) {
        let time = self.tick();
        self.state.touch_up(TouchSlot::from(Some(slot)), time);
    }

    fn frame(&mut self) {
        self.state.touch_frame();
    }

    /// Lets the next touch count as new.
    fn pause(&mut self) {
        self.time += 2000;
    }
}

fn count(log: &[String], line: &str) -> usize {
    log.iter().filter(|candidate| *candidate == line).count()
}

fn position(log: &[String], line: &str) -> usize {
    log.iter().position(|candidate| candidate == line).unwrap_or_else(|| panic!("no {line:?} in {log:?}"))
}

/// The vertical scrolling the program got, apart from stops.
fn scrolled(log: &[String]) -> f64 {
    log.iter()
        .filter_map(|line| line.strip_prefix("axis VerticalScroll "))
        .map(|value| value.parse::<f64>().expect("value"))
        .sum()
}

#[test]
fn a_program_sees_a_two_finger_pan_as_touch_then_scrolling() {
    let Some(mut desktop) = Desktop::new(1) else { return };
    desktop.take();

    // Two fingers pan down, in frames of both fingers, as a touchscreen sends.
    desktop.down(0, (-50.0, 0.0));
    desktop.down(1, (50.0, 0.0));
    desktop.frame();
    for step in 1..=6 {
        let travel = f64::from(step) * 8.0;
        desktop.motion(0, (-50.0, travel));
        desktop.motion(1, (50.0, travel));
        desktop.frame();
    }
    let before_lift = desktop.take();
    desktop.lift(0);
    desktop.frame();
    desktop.lift(1);
    desktop.frame();
    let lift = desktop.take();

    // Both fingers reach the program as touch first.
    assert_eq!(count(&before_lift, "touch down 0"), 1, "{before_lift:?}");
    assert_eq!(count(&before_lift, "touch down 1"), 1, "{before_lift:?}");
    // Then the first finger is lifted, the other cancelled, and the rest scrolls.
    let lifted = position(&before_lift, "touch up 0");
    let cancel = position(&before_lift, "touch cancel");
    let finger = position(&before_lift, "axis source Finger");
    assert!(position(&before_lift, "touch down 1") < lifted && lifted < cancel && cancel < finger, "{before_lift:?}");
    assert!(!before_lift.iter().any(|line| line.starts_with("pointer button")), "{before_lift:?}");
    // The content follows the fingers: down on the screen scrolls up.
    assert!(scrolled(&before_lift) < -10.0, "{before_lift:?}");
    assert!(!before_lift.iter().any(|line| line.starts_with("axis stop")), "{before_lift:?}");
    // Lifting stops the scroll, and no more touch arrives.
    assert!(lift.iter().any(|line| line == "axis stop VerticalScroll"), "{lift:?}");
    assert!(!lift.iter().any(|line| line.starts_with("touch")), "{lift:?}");

    // A screen that sends each finger in a frame of its own, as a handoff
    // browser screen does, still pans.
    desktop.pause();
    desktop.down(0, (-50.0, 0.0));
    desktop.frame();
    desktop.down(1, (50.0, 0.0));
    desktop.frame();
    for step in 1..=4 {
        let travel = f64::from(step) * 16.0;
        desktop.motion(0, (-50.0 + travel, 0.0));
        desktop.frame();
        desktop.motion(1, (50.0 + travel, 0.0));
        desktop.frame();
    }
    desktop.lift(0);
    desktop.frame();
    desktop.lift(1);
    desktop.frame();
    let alternating = desktop.take();
    assert_eq!(count(&alternating, "touch cancel"), 1, "{alternating:?}");
    assert!(alternating.iter().any(|line| line == "axis stop HorizontalScroll"), "{alternating:?}");

    // On such a screen one finger may send two frames before the other
    // catches up; that is still a pan.
    desktop.pause();
    desktop.down(0, (-50.0, 0.0));
    desktop.frame();
    desktop.down(1, (50.0, 0.0));
    desktop.frame();
    desktop.motion(0, (-34.0, 0.0));
    desktop.frame();
    desktop.motion(0, (-30.0, 0.0));
    desktop.frame();
    desktop.motion(1, (70.0, 0.0));
    desktop.frame();
    desktop.lift(0);
    desktop.frame();
    desktop.lift(1);
    desktop.frame();
    let uneven = desktop.take();
    assert_eq!(count(&uneven, "touch cancel"), 1, "{uneven:?}");

    // A pan recognised in one frame and lifted right away still scrolls as
    // far as the fingers went.
    desktop.pause();
    desktop.down(0, (-50.0, 0.0));
    desktop.down(1, (50.0, 0.0));
    desktop.frame();
    desktop.motion(0, (-50.0, 24.0));
    desktop.motion(1, (50.0, 24.0));
    desktop.frame();
    desktop.lift(0);
    desktop.lift(1);
    desktop.frame();
    let quick = desktop.take();
    assert_eq!(count(&quick, "touch cancel"), 1, "{quick:?}");
    assert!((scrolled(&quick) + 24.0).abs() < 0.01, "{quick:?}");
    assert!(quick.iter().any(|line| line == "axis stop VerticalScroll"), "{quick:?}");

    // A finger that joins late plays no part: it moves nothing, and lifting
    // it does not stop the scroll.
    desktop.pause();
    desktop.down(0, (-50.0, 0.0));
    desktop.down(1, (50.0, 0.0));
    desktop.frame();
    for step in 1..=3 {
        let travel = f64::from(step) * 8.0;
        desktop.motion(0, (-50.0, travel));
        desktop.motion(1, (50.0, travel));
        desktop.frame();
    }
    desktop.take();
    desktop.time += 1000;
    desktop.down(2, (250.0, 24.0));
    desktop.frame();
    desktop.motion(2, (250.0, 120.0));
    desktop.frame();
    desktop.lift(2);
    desktop.frame();
    let late = desktop.take();
    assert_eq!(scrolled(&late), 0.0, "{late:?}");
    assert!(!late.iter().any(|line| line.starts_with("axis stop") || line.starts_with("touch")), "{late:?}");
    desktop.lift(0);
    desktop.frame();
    desktop.lift(1);
    desktop.frame();
    let lift = desktop.take();
    assert!(lift.iter().any(|line| line == "axis stop VerticalScroll"), "{lift:?}");

    // A pinch stays the program's touch, from start to end.
    desktop.pause();
    desktop.down(0, (-50.0, 0.0));
    desktop.down(1, (50.0, 0.0));
    desktop.frame();
    for step in 1..=6 {
        let travel = f64::from(step) * 8.0;
        desktop.motion(0, (-50.0 - travel, 0.0));
        desktop.motion(1, (50.0 + travel, 0.0));
        desktop.frame();
    }
    desktop.lift(0);
    desktop.lift(1);
    desktop.frame();
    let pinch = desktop.take();
    assert_eq!(count(&pinch, "touch cancel"), 0, "{pinch:?}");
    assert_eq!(count(&pinch, "touch up 0"), 1, "{pinch:?}");
    assert_eq!(count(&pinch, "touch up 1"), 1, "{pinch:?}");
    assert!(!pinch.iter().any(|line| line.starts_with("axis")), "{pinch:?}");

    // A pan that starts on the screen edge, over a fullscreen window, is not
    // an edge swipe but still a pan.
    let fullscreen = crate::commands::parse("fullscreen").expect("command");
    desktop.state.execute(fullscreen).expect("fullscreen");
    let edge = desktop.centre().x - 4.0;
    desktop.until(|desktop| desktop.state.surface_under(desktop.point_at((-edge, 0.0))).is_some());
    desktop.take();
    desktop.pause();
    desktop.down(0, (-edge, 0.0));
    desktop.down(1, (-edge + 100.0, 0.0));
    desktop.frame();
    for step in 1..=6 {
        let travel = f64::from(step) * 8.0;
        desktop.motion(0, (-edge, travel));
        desktop.motion(1, (-edge + 100.0, travel));
        desktop.frame();
    }
    desktop.lift(0);
    desktop.lift(1);
    desktop.frame();
    let from_edge = desktop.take();
    assert_eq!(count(&from_edge, "touch cancel"), 1, "{from_edge:?}");
    assert!(scrolled(&from_edge) < -10.0, "{from_edge:?}");
}

#[test]
fn two_fingers_on_different_windows_stay_touch() {
    let Some(mut desktop) = Desktop::new(2) else { return };
    let (left, right) = ((-200.0, 0.0), (200.0, 0.0));
    let window = |desktop: &Desktop, offset| {
        let (surface, _) = desktop.state.surface_under(desktop.point_at(offset))?;
        desktop.state.window_of_surface(&surface)
    };
    desktop.until(|desktop| {
        let (first, second) = (window(desktop, left), window(desktop, right));
        first.is_some() && second.is_some() && first != second
    });
    desktop.take();
    desktop.pause();
    desktop.down(0, left);
    desktop.down(1, right);
    desktop.frame();
    for step in 1..=6 {
        let travel = f64::from(step) * 8.0;
        desktop.motion(0, (left.0, travel));
        desktop.motion(1, (right.0, travel));
        desktop.frame();
    }
    desktop.lift(0);
    desktop.lift(1);
    desktop.frame();
    let apart = desktop.take();
    assert_eq!(count(&apart, "touch cancel"), 0, "{apart:?}");
    assert_eq!(count(&apart, "touch up 0"), 1, "{apart:?}");
    assert_eq!(count(&apart, "touch up 1"), 1, "{apart:?}");
    assert!(!apart.iter().any(|line| line.starts_with("axis")), "{apart:?}");
}
