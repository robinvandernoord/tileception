//! Xwayland: X11 programs run as clients of an X server that is itself a
//! Wayland client of Tileception. Their windows are arranged like any other.

use std::{
    cell::Cell,
    collections::{HashMap, VecDeque},
    os::unix::io::OwnedFd,
    process::{Command, ExitStatus, Stdio},
    rc::Rc,
    sync::mpsc,
    thread::JoinHandle,
    time::{Duration, Instant},
};

use smithay::{
    delegate_xwayland_shell,
    reexports::calloop::{
        LoopHandle, RegistrationToken, channel,
        timer::{TimeoutAction, Timer},
    },
    utils::{Logical, Point, Rectangle},
    wayland::{
        selection::{
            SelectionTarget,
            data_device::{
                clear_data_device_selection, current_data_device_selection_userdata,
                request_data_device_client_selection, set_data_device_selection,
            },
            primary_selection::{
                clear_primary_selection, current_primary_selection_userdata, request_primary_client_selection,
                set_primary_selection,
            },
        },
        xwayland_shell::{XWaylandShellHandler, XWaylandShellState},
    },
    xwayland::{
        X11Surface, X11Wm, XWayland, XWaylandEvent, XwmHandler,
        xwm::{Reorder, ResizeEdge, WmWindowProperty, XwmId},
    },
};

use crate::{Tileception, focus::KeyboardFocus};

/// How long a move asked of Xwayland counts as on its way. The X server
/// answers within milliseconds; one it never reports (it changed nothing, or
/// the window went) must not stand in for where the window is for ever.
const MOVE_WAIT: Duration = Duration::from_secs(1);

/// A place a menu was asked to move to, and when.
type Asked = (Point<i32, Logical>, Instant);

/// Where X11 menus were asked to go, by X window, until the X server reports
/// each move. Several can be on their way at once, and the reports come one
/// by one: where a menu is going is the last place asked, whichever earlier
/// move was just reported, so the next move starts from there.
#[derive(Default)]
pub struct OverlayMoves {
    asked: HashMap<u32, VecDeque<Asked>>,
}

impl OverlayMoves {
    /// A move of `window` to `place` was sent.
    pub(crate) fn asked(&mut self, window: u32, place: Point<i32, Logical>, now: Instant) {
        self.asked.entry(window).or_default().push_back((place, now));
    }

    /// The X server reported `window` at `place`: the move there arrived,
    /// and so did those asked before it. A place that was not asked for (its
    /// program moved it) leaves the moves still on their way as they are.
    pub(crate) fn reported(&mut self, window: u32, place: Point<i32, Logical>) {
        let Some(moves) = self.asked.get_mut(&window) else { return };
        if let Some(arrived) = moves.iter().position(|(asked, _)| *asked == place) {
            moves.drain(..=arrived);
        }
        if moves.is_empty() {
            self.asked.remove(&window);
        }
    }

    /// Where `window` is going: the last place asked that is still on its
    /// way.
    pub(crate) fn heading(&self, window: u32, now: Instant) -> Option<Point<i32, Logical>> {
        let (place, since) = self.asked.get(&window)?.back()?;
        (now.saturating_duration_since(*since) < MOVE_WAIT).then_some(*place)
    }

    pub(crate) fn forget(&mut self, window: u32) {
        self.asked.remove(&window);
    }
}

/// How long autostart waits for the export of DISPLAY.
const EXPORT_WAIT: Duration = Duration::from_secs(5);

/// How often the export's thread checks whether the command has ended.
const EXPORT_POLL: Duration = Duration::from_millis(20);

/// The export of DISPLAY, which may still be running. Stopping or dropping
/// it kills and reaps the command. A restart replaces the process without
/// running destructors, so it has to stop it first: the command would live
/// on, with nothing to reap it, and could name the old display after the new
/// compositor named its own.
pub struct DisplayExport {
    /// Never sent to: closing it tells the thread to end the command.
    keep: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl DisplayExport {
    /// Returns once the command is gone.
    pub fn stop(&mut self) {
        self.keep.take();
        if let Some(thread) = self.thread.take()
            && thread.join().is_err()
        {
            tracing::warn!("the export of DISPLAY panicked");
        }
    }
}

impl Drop for DisplayExport {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Runs `command` until it ends, or kills it once `keep` closes, and reaps
/// it. `None` when it was killed.
fn run_while_kept(mut command: Command, keep: &mpsc::Receiver<()>) -> std::io::Result<Option<ExitStatus>> {
    let mut child = command.spawn()?;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        if keep.recv_timeout(EXPORT_POLL) == Err(mpsc::RecvTimeoutError::Disconnected) {
            child.kill()?;
            child.wait()?;
            return Ok(None);
        }
    }
}

/// Runs `command`, the export of DISPLAY, on a thread of its own, which also
/// reaps it. Calls `done` on the event loop once: when the command ends, or
/// after `limit` if it has not by then. Never calls it when this fails. The
/// command may outlast `limit`, but not the returned `DisplayExport`.
fn export_off_loop<State: 'static>(
    loop_handle: &LoopHandle<'static, State>,
    mut command: Command,
    limit: Duration,
    done: fn(&mut State),
) -> Result<DisplayExport, Box<dyn std::error::Error>> {
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    let (sender, receiver) = channel::channel::<()>();
    let timer = Rc::new(Cell::new(None::<RegistrationToken>));
    let ended = loop_handle
        .insert_source(receiver, {
            let (loop_handle, timer) = (loop_handle.clone(), timer.clone());
            // A message and a closed channel both mean the thread is done;
            // whichever comes first takes the timer.
            move |_, (), state| {
                if let Some(timer) = timer.take() {
                    loop_handle.remove(timer);
                    done(state);
                }
            }
        })
        .map_err(|err| err.error)?;
    let limited = loop_handle.insert_source(Timer::from_duration(limit), {
        let (loop_handle, timer) = (loop_handle.clone(), timer.clone());
        move |_, (), state| {
            tracing::warn!("exporting DISPLAY to D-Bus takes longer than {limit:?}, starting autostart without it");
            timer.take();
            loop_handle.remove(ended);
            done(state);
            TimeoutAction::Drop
        }
    });
    let limited = match limited {
        Ok(limited) => limited,
        Err(err) => {
            loop_handle.remove(ended);
            return Err(err.error.into());
        }
    };
    timer.set(Some(limited));
    let (keep, kept) = mpsc::channel();
    let started = std::thread::Builder::new().name("xwayland-env".into()).spawn(move || {
        match run_while_kept(command, &kept) {
            Ok(Some(status)) if status.success() => {}
            Ok(None) => tracing::info!("stopped the export of DISPLAY to D-Bus, which was still running"),
            Ok(Some(status)) => tracing::warn!("could not export DISPLAY to D-Bus ({status})"),
            Err(err) => tracing::warn!("could not export DISPLAY to D-Bus: {err}"),
        }
        let _ = sender.send(());
    });
    match started {
        Ok(thread) => Ok(DisplayExport { keep: Some(keep), thread: Some(thread) }),
        Err(err) => {
            loop_handle.remove(ended);
            loop_handle.remove(limited);
            Err(err.into())
        }
    }
}

impl Tileception {
    /// Starts Xwayland; X11 programs can run once it reports ready.
    pub fn start_xwayland(&mut self) {
        let spawned = XWayland::spawn(
            &self.display_handle,
            None,
            std::iter::empty::<(String, String)>(),
            true,
            Stdio::null(),
            Stdio::null(),
            |_| (),
        );
        let (xwayland, client) = match spawned {
            Ok(started) => started,
            Err(err) => {
                tracing::warn!("Xwayland unavailable, X11 programs will not run: {err}");
                self.start_pending_autostart();
                return;
            }
        };
        let inserted = self.loop_handle.insert_source(xwayland, move |event, _, state| match event {
            XWaylandEvent::Ready { x11_socket, display_number } => {
                match X11Wm::start_wm(state.loop_handle.clone(), x11_socket, client.clone()) {
                    Ok(window_manager) => {
                        state.xwm = Some(window_manager);
                        state.xdisplay = Some(display_number);
                        state.plugins_display_ready(display_number);
                        state.listen_for_x11_requests(display_number);
                        tracing::info!("Xwayland ready on DISPLAY=:{display_number}");
                        state.export_display(display_number);
                    }
                    Err(err) => {
                        tracing::error!("could not start the X11 window manager: {err}");
                        state.start_pending_autostart();
                    }
                }
            }
            XWaylandEvent::Error => {
                tracing::warn!("Xwayland failed to start");
                state.start_pending_autostart();
            }
        });
        if let Err(err) = inserted {
            tracing::error!("could not watch Xwayland: {err}");
            self.start_pending_autostart();
        }
    }

    /// Tells D-Bus and systemd which X display their programs should use,
    /// then starts the XDG autostart entries, whose D-Bus services may need
    /// it. An export that hangs holds them up for `EXPORT_WAIT` at most.
    fn export_display(&mut self, display_number: u32) {
        // Only a real session speaks for the user's D-Bus and systemd;
        // nested and headless ones would take it over.
        if !self.session_services {
            self.start_pending_autostart();
            return;
        }
        let mut command = Command::new("dbus-update-activation-environment");
        command.env("DISPLAY", format!(":{display_number}")).args(["--systemd", "DISPLAY"]);
        match export_off_loop(&self.loop_handle, command, EXPORT_WAIT, Self::start_pending_autostart) {
            Ok(export) => self.display_export = Some(export),
            Err(err) => {
                tracing::warn!("could not export DISPLAY to D-Bus in the background: {err}");
                self.start_pending_autostart();
            }
        }
    }

    /// Drain once DISPLAY is exported or Xwayland's failure is known, so
    /// Wayland apps also start when Xwayland is unavailable.
    fn start_pending_autostart(&mut self) {
        for entry in std::mem::take(&mut self.pending_autostart) {
            tracing::info!(file = %entry.file.display(), "starting XDG autostart entry");
            let line = entry.command_line(&self.terminal_prefix());
            self.spawn_app(Some(&entry.app.desktop_id), "sh", &["-c".to_string(), line]);
        }
    }

    /// Where an X11 menu or tooltip is. A window that becomes one only as it
    /// is mapped (ImageMagick's menus do) keeps the geometry it was created
    /// with in smithay, missing any move or resize before the map. What X
    /// said at the map stands in until X reports a change.
    pub(crate) fn overlay_geometry(&self, overlay: &X11Surface) -> Rectangle<i32, Logical> {
        let known = self.x11_overlay_geometry.get(&overlay.window_id()).copied().unwrap_or_else(|| overlay.geometry());
        // On its way somewhere else, as this machine asked.
        match self.x11_overlay_moves.heading(overlay.window_id(), Instant::now()) {
            Some(place) => Rectangle::new(place, known.size),
            None => known,
        }
    }

    /// Place an X11 menu in the same scaled coordinates as its owning window.
    /// Unrelated overlays keep their native screen coordinates.
    pub(crate) fn overlay_transform(
        &self,
        overlay: &X11Surface,
    ) -> Option<(smithay::utils::Point<f64, Logical>, (f64, f64))> {
        let geometry = self.overlay_geometry(overlay);
        let owner = self
            .drawn_windows(self.now())
            .into_iter()
            .filter_map(|drawn| {
                let window = self.windows.get(&drawn.window_id)?;
                let x11 = window.x11_surface()?;
                let same = overlay.is_transient_for().map_or_else(
                    || {
                        self.same_x11_client(x11.window_id(), overlay.window_id())
                            .unwrap_or_else(|| overlay.pid().is_some() && overlay.pid() == x11.pid())
                    },
                    |parent| parent == x11.window_id(),
                );
                same.then_some((drawn, x11.geometry()))
            })
            .max_by_key(|(drawn, parent)| {
                (parent.contains(geometry.loc), self.world.focus() == Some(drawn.window_id), drawn.live)
            });
        match owner {
            Some((drawn, _)) if !drawn.live => None,
            Some((drawn, parent)) => {
                let offset = (geometry.loc - parent.loc).to_f64();
                Some((
                    (drawn.origin.x + offset.x * drawn.scale.0, drawn.origin.y + offset.y * drawn.scale.1).into(),
                    drawn.scale,
                ))
            }
            None => Some(((geometry.loc - self.x11_origin()).to_f64(), (1.0, 1.0))),
        }
    }

    /// Our own connection to Xwayland, made when first needed, for asking:
    /// X sends changes made through it to the window manager to decide, as
    /// it does any client's. The window manager's is smithay's, and it lets
    /// go of the server before calling us, so requests here cannot wait on
    /// it.
    fn x11_query(&mut self) -> Option<&x11rb::rust_connection::RustConnection> {
        if self.x11_query.is_none()
            && let Some(display) = self.xdisplay
        {
            match x11rb::rust_connection::RustConnection::connect(Some(&format!(":{display}"))) {
                Ok((connection, _)) => self.x11_query = Some(connection),
                Err(error) => tracing::warn!("could not connect to Xwayland: {error}"),
            }
        }
        self.x11_query.as_ref()
    }

    /// Asks Xwayland where a just-mapped menu or tooltip is.
    fn ask_overlay_geometry(&mut self, overlay: &X11Surface) {
        use x11rb::protocol::xproto::ConnectionExt as _;
        let Some(connection) = self.x11_query() else { return };
        let reply = connection.get_geometry(overlay.window_id()).map(|cookie| cookie.reply());
        match reply {
            Ok(Ok(geometry)) => {
                let rect = Rectangle::new(
                    (i32::from(geometry.x), i32::from(geometry.y)).into(),
                    (i32::from(geometry.width), i32::from(geometry.height)).into(),
                );
                if rect != overlay.geometry() {
                    self.x11_overlay_geometry.insert(overlay.window_id(), rect);
                }
            }
            // Gone already: nothing to place.
            Ok(Err(_)) => {}
            Err(error) => {
                tracing::warn!("lost the connection asking Xwayland where its menus are: {error}");
                self.x11_query = None;
            }
        }
    }

    /// Moves an X11 menu or tooltip to `place` on the X screen. The window
    /// manager's connection (smithay's) refuses to place windows that place
    /// themselves, so this goes through our own, as any client's may. What
    /// was asked stands in until X reports that move (`OverlayMoves`).
    pub(crate) fn move_overlay(&mut self, overlay: &X11Surface, place: Rectangle<i32, Logical>) {
        use x11rb::{
            connection::Connection as _,
            protocol::xproto::{ConfigureWindowAux, ConnectionExt as _},
        };
        let Some(connection) = self.x11_query() else { return };
        let aux = ConfigureWindowAux::new().x(place.loc.x).y(place.loc.y);
        let sent = connection.configure_window(overlay.window_id(), &aux).map(drop).and_then(|()| connection.flush());
        match sent {
            Ok(()) => self.x11_overlay_moves.asked(overlay.window_id(), place.loc, Instant::now()),
            Err(error) => {
                tracing::warn!("lost the connection moving a menu in Xwayland: {error}");
                self.x11_query = None;
            }
        }
    }

    /// Requests an asynchronous read of `_NET_WM_BYPASS_COMPOSITOR`. Games and
    /// fullscreen players set it to 1. Smithay's window manager does not track
    /// this property. Read it on a worker so a busy server or a client's server
    /// grab cannot block the compositor. The result arrives through the event
    /// loop (see [`crate::game::GameMode::answer_bypass`]). Returns whether the
    /// request was queued.
    pub(crate) fn ask_x11_bypass(&mut self, window: u32) -> bool {
        if self.x11_bypass_probe.is_none() {
            let Some(display) = self.xdisplay else { return false };
            let (answers, incoming) = smithay::reexports::calloop::channel::channel::<(u32, bool)>();
            let registered = self.loop_handle.insert_source(incoming, |event, _, state| {
                if let smithay::reexports::calloop::channel::Event::Msg((window, bypass)) = event {
                    state.game.answer_bypass(window, bypass);
                }
            });
            if let Err(error) = registered {
                tracing::warn!("could not register the Xwayland hint channel: {error}");
                return false;
            }
            match BypassProbe::start(display, answers) {
                Ok(probe) => self.x11_bypass_probe = Some(probe),
                Err(error) => {
                    tracing::warn!("could not start the Xwayland hint worker: {error}");
                    return false;
                }
            }
        }
        if self.x11_bypass_probe.as_ref().is_some_and(|probe| probe.ask(window)) {
            return true;
        }
        // The connection closed. Restart the worker on the next request.
        self.x11_bypass_probe = None;
        false
    }

    /// The X server's top-level windows, the lowest first.
    pub(crate) fn x11_stacking(&mut self) -> Vec<u32> {
        use x11rb::{connection::Connection as _, protocol::xproto::ConnectionExt as _};
        let Some(connection) = self.x11_query() else { return Vec::new() };
        let Some(root) = connection.setup().roots.first().map(|screen| screen.root) else { return Vec::new() };
        match connection.query_tree(root).map(|cookie| cookie.reply()) {
            Ok(Ok(tree)) => tree.children,
            Ok(Err(_)) => Vec::new(),
            Err(error) => {
                tracing::warn!("lost the connection asking Xwayland how its windows stack: {error}");
                self.x11_query = None;
                Vec::new()
            }
        }
    }

    /// Waits until the X server has `frame` over `others`, a few
    /// milliseconds at most: a raise asked for through the window manager's
    /// connection may not have reached it yet.
    pub(crate) fn settle_x11_raise(&mut self, frame: u32, others: &[u32]) {
        for _ in 0..10 {
            let stacking = self.x11_stacking();
            let height = |window: u32| stacking.iter().position(|stacked| *stacked == window);
            let Some(top) = height(frame) else { return };
            if others.iter().all(|other| height(*other).is_none_or(|other| other < top)) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        tracing::debug!("the X server has not raised window {frame:#x} yet");
    }

    /// Raises an X11 window over the others, with the menus and tooltips
    /// open over it again, as they are drawn: the X server finds the window
    /// a click is in by this stacking, and a menu under a window would take
    /// a click in it for one beside it.
    pub(crate) fn raise_x11(&mut self, window: &X11Surface) {
        let Some(xwm) = self.xwm.as_mut() else { return };
        let _ = xwm.raise_window(window);
        for overlay in &self.x11_overlays {
            let _ = xwm.raise_window(overlay);
        }
    }

    /// Whether two X windows were made by the same X client, the program
    /// behind them: the X server hands each client its own range of ids.
    /// Unknown without our connection to ask how the ranges go.
    pub(crate) fn same_x11_client(&self, one: u32, other: u32) -> Option<bool> {
        use x11rb::connection::Connection as _;
        let mask = self.x11_query.as_ref()?.setup().resource_id_mask;
        Some(one & !mask == other & !mask)
    }

    /// Listens for X11 windows that ask to be activated, or for attention
    /// through their state. Smithay's window manager drops both, and any
    /// client may see them, so a worker reads them on its own connection.
    fn listen_for_x11_requests(&mut self, display: u32) {
        let (sender, incoming) = channel::channel::<(u32, X11Request)>();
        let registered = self.loop_handle.insert_source(incoming, |event, _, state| {
            if let channel::Event::Msg((window, request)) = event {
                state.x11_requested(window, request);
            }
        });
        if let Err(error) = registered {
            tracing::warn!("could not register the channel for X11 attention requests: {error}");
            return;
        }
        let started = std::thread::Builder::new().name("tileception-xask".into()).spawn(move || {
            if let Err(error) = read_x11_requests(display, &sender) {
                tracing::warn!("no longer listening for X11 attention requests: {error}");
            }
        });
        if let Err(error) = started {
            tracing::warn!("could not listen for X11 attention requests: {error}");
        }
    }

    fn x11_requested(&mut self, x11: u32, request: X11Request) {
        let found = self.windows.iter().find_map(|(window_id, window)| {
            let surface = window.x11_surface().filter(|surface| surface.window_id() == x11)?;
            Some((*window_id, surface.startup_id()))
        });
        let Some((window_id, startup)) = found else { return };
        match request {
            X11Request::Activate => {
                let valid = startup.is_some_and(|token| self.use_token(&token));
                self.window_asks(window_id, valid);
            }
            X11Request::Attention => self.request_attention(window_id, true),
            X11Request::Toggle if !self.attention.marked(window_id) => self.request_attention(window_id, true),
            X11Request::Toggle | X11Request::Withdraw => self.withdraw_attention(window_id),
        }
    }

    fn x11_window_id(&self, surface: &X11Surface) -> Option<tileception_core::WindowId> {
        self.windows.iter().find(|(_, window)| window.x11_surface() == Some(surface)).map(|(window_id, _)| *window_id)
    }
}

/// What an X11 window asks of the window manager.
#[derive(Debug, Clone, Copy, PartialEq)]
enum X11Request {
    /// `_NET_ACTIVE_WINDOW`: to be brought forward.
    Activate,
    /// `_NET_WM_STATE_DEMANDS_ATTENTION` set, unset or switched.
    Attention,
    Withdraw,
    Toggle,
}

/// The change a `_NET_WM_STATE` message makes to `state`, if any. It holds
/// what to do and up to two states to do it to.
fn state_request(data: [u32; 5], state: u32) -> Option<X11Request> {
    if !data[1..=2].contains(&state) {
        return None;
    }
    match data[0] {
        0 => Some(X11Request::Withdraw),
        1 => Some(X11Request::Attention),
        2 => Some(X11Request::Toggle),
        _ => None,
    }
}

/// Sends on what X11 windows ask until the connection or the channel closes.
fn read_x11_requests(
    display: u32,
    sender: &channel::Sender<(u32, X11Request)>,
) -> Result<(), Box<dyn std::error::Error>> {
    use x11rb::{
        connection::Connection as _,
        protocol::{
            Event,
            xproto::{AtomEnum, ChangeWindowAttributesAux, ConnectionExt as _, EventMask, PropMode},
        },
        wrapper::ConnectionExt as _,
    };
    let (connection, screen) = x11rb::rust_connection::RustConnection::connect(Some(&format!(":{display}")))?;
    let root = connection.setup().roots.get(screen).ok_or("Xwayland has no screen")?.root;
    let atom = |name: &[u8]| -> Result<u32, Box<dyn std::error::Error>> {
        Ok(connection.intern_atom(false, name)?.reply()?.atom)
    };
    let active = atom(b"_NET_ACTIVE_WINDOW")?;
    let state = atom(b"_NET_WM_STATE")?;
    let attention = atom(b"_NET_WM_STATE_DEMANDS_ATTENTION")?;
    // These messages go to whoever listens for changes to the root's windows.
    let listen = ChangeWindowAttributesAux::new().event_mask(EventMask::SUBSTRUCTURE_NOTIFY);
    connection.change_window_attributes(root, &listen)?.check()?;
    // Smithay does not list this one among what the window manager supports.
    let supported = atom(b"_NET_SUPPORTED")?;
    connection.change_property32(PropMode::APPEND, root, supported, AtomEnum::ATOM, &[attention])?;
    connection.flush()?;
    loop {
        let Event::ClientMessage(message) = connection.wait_for_event()? else { continue };
        let request = match message.type_ {
            kind if message.format != 32 || ![active, state].contains(&kind) => None,
            kind if kind == active => Some(X11Request::Activate),
            _ => state_request(message.data.as_data32(), attention),
        };
        if let Some(request) = request
            && sender.send((message.window, request)).is_err()
        {
            return Ok(());
        }
    }
}

/// The `_NET_WM_BYPASS_COMPOSITOR` property is a single 32-bit value.
/// 1 requests bypass, 0 expresses no preference and 2 requests compositing.
fn bypass_hint(format: u8, value: &[u8]) -> bool {
    format == 32 && value.get(..4).and_then(|bytes| bytes.try_into().ok()).map(u32::from_ne_bytes) == Some(1)
}

/// Reads `_NET_WM_BYPASS_COMPOSITOR` over a dedicated Xwayland connection on
/// a worker thread. An unresponsive server blocks only the worker.
pub struct BypassProbe {
    questions: std::sync::mpsc::Sender<u32>,
}

impl BypassProbe {
    fn start(
        display: u32,
        answers: smithay::reexports::calloop::channel::Sender<(u32, bool)>,
    ) -> std::io::Result<Self> {
        let (questions, incoming) = std::sync::mpsc::channel();
        std::thread::Builder::new().name("tileception-xhint".into()).spawn(move || {
            use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _};
            let connection = match x11rb::rust_connection::RustConnection::connect(Some(&format!(":{display}"))) {
                Ok((connection, _)) => connection,
                Err(error) => return tracing::warn!("could not connect to Xwayland for window hints: {error}"),
            };
            let atom = match connection.intern_atom(false, b"_NET_WM_BYPASS_COMPOSITOR").map(|cookie| cookie.reply()) {
                Ok(Ok(reply)) => reply.atom,
                _ => return,
            };
            answer_questions(&incoming, &answers, |window| {
                match connection
                    .get_property(false, window, atom, AtomEnum::CARDINAL, 0, 1)
                    .map(|cookie| cookie.reply())
                {
                    Ok(Ok(property)) => Some(bypass_hint(property.format, &property.value)),
                    // The window is gone.
                    Ok(Err(_)) => Some(false),
                    // The connection closed.
                    Err(_) => None,
                }
            });
        })?;
        Ok(Self { questions })
    }

    /// Queues a read request. Returns `false` if the worker has exited.
    fn ask(&self, window: u32) -> bool {
        self.questions.send(window).is_ok()
    }
}

/// Reads each requested window with `read` until it returns `None` or
/// either channel closes.
fn answer_questions(
    questions: &std::sync::mpsc::Receiver<u32>,
    answers: &smithay::reexports::calloop::channel::Sender<(u32, bool)>,
    mut read: impl FnMut(u32) -> Option<bool>,
) {
    for window in questions {
        let Some(bypass) = read(window) else { return };
        if answers.send((window, bypass)).is_err() {
            return;
        }
    }
}

impl XWaylandShellHandler for Tileception {
    fn xwayland_shell_state(&mut self) -> &mut XWaylandShellState {
        &mut self.xwayland_shell_state
    }
}

delegate_xwayland_shell!(Tileception);

impl XwmHandler for Tileception {
    fn xwm_state(&mut self, _xwm: XwmId) -> &mut X11Wm {
        self.xwm.as_mut().expect("X11 events only arrive once the window manager runs")
    }

    fn new_window(&mut self, _xwm: XwmId, _window: X11Surface) {}

    fn new_override_redirect_window(&mut self, _xwm: XwmId, _window: X11Surface) {}

    fn map_window_request(&mut self, _xwm: XwmId, window: X11Surface) {
        if let Some(geo) = self.x11_refused_configure.remove(&window.window_id()) {
            let _ = window.configure(geo);
        }
        if let Err(err) = window.set_mapped(true) {
            tracing::warn!("could not map X11 window: {err}");
            return;
        }
        self.new_x11_window(window.clone());
        // It took focus as it opened, which its token was for.
        if let Some(token) = window.startup_id() {
            self.use_token(&token);
        }
        if window.hints().is_some_and(|hints| hints.urgent)
            && let Some(window_id) = self.x11_window_id(&window)
        {
            self.request_attention(window_id, true);
        }
    }

    /// Menus and tooltips place themselves; they are drawn above everything.
    fn mapped_override_redirect_window(&mut self, _xwm: XwmId, window: X11Surface) {
        self.ask_overlay_geometry(&window);
        self.claim_overlay(&window);
        self.x11_overlays.push(window);
    }

    fn unmapped_window(&mut self, _xwm: XwmId, window: X11Surface) {
        self.x11_overlays.retain(|overlay| overlay != &window);
        self.x11_overlay_geometry.remove(&window.window_id());
        self.x11_overlay_moves.forget(window.window_id());
        self.handoff.windows.overlay_gone(&window);
        if let Some(window_id) = self.x11_window_id(&window) {
            self.forget_window(window_id);
        }
        if !window.is_override_redirect() {
            let _ = window.set_mapped(false);
        }
    }

    fn destroyed_window(&mut self, _xwm: XwmId, window: X11Surface) {
        self.x11_overlays.retain(|overlay| overlay != &window);
        self.x11_overlay_geometry.remove(&window.window_id());
        self.x11_overlay_moves.forget(window.window_id());
        self.x11_refused_configure.remove(&window.window_id());
        self.handoff.windows.overlay_gone(&window);
        if let Some(window_id) = self.x11_window_id(&window) {
            self.forget_window(window_id);
        }
    }

    /// Refreshes foreign toplevel metadata when X11 title or class properties
    /// change, and follows the urgency hint and activation tokens.
    fn property_notify(&mut self, _xwm: XwmId, window: X11Surface, property: WmWindowProperty) {
        match property {
            WmWindowProperty::Title | WmWindowProperty::Class => self.mark_toplevels_dirty(),
            WmWindowProperty::Hints => {
                let Some(window_id) = self.x11_window_id(&window) else { return };
                if window.hints().is_some_and(|hints| hints.urgent) {
                    self.request_attention(window_id, true);
                } else {
                    self.withdraw_attention(window_id);
                }
            }
            // Only a valid token asks for something here. A program that
            // wants more follows up with `_NET_ACTIVE_WINDOW`.
            WmWindowProperty::StartupId => {
                if let Some(window_id) = self.x11_window_id(&window)
                    && let Some(token) = window.startup_id()
                    && self.use_token(&token)
                {
                    self.window_asks(window_id, true);
                }
            }
            _ => {}
        }
    }

    /// Managed windows get the size of their tile whatever they ask for;
    /// windows shown elsewhere keep the size given there; windows we do not
    /// manage yet get what they ask.
    fn configure_request(
        &mut self,
        _xwm: XwmId,
        window: X11Surface,
        x: Option<i32>,
        y: Option<i32>,
        w: Option<u32>,
        h: Option<u32>,
        _reorder: Option<Reorder>,
    ) {
        if let Some(window_id) = self.x11_window_id(&window)
            && self.output_for_window(window_id).is_some()
        {
            self.apply_layout();
            return;
        }
        if let Some(window_id) = self.x11_window_id(&window)
            && self.away_configure_request(window_id, w, h)
        {
            return;
        }
        // Building on what it asked before, if smithay refused that.
        let mut geo = self.x11_refused_configure.get(&window.window_id()).copied().unwrap_or_else(|| window.geometry());
        if let Some(left) = x {
            geo.loc.x = left;
        }
        if let Some(top) = y {
            geo.loc.y = top;
        }
        if let Some(width) = w {
            geo.size.w = width as i32;
        }
        if let Some(height) = h {
            geo.size.h = height as i32;
        }
        if let Err(smithay::xwayland::xwm::X11SurfaceError::UnsupportedForOverrideRedirect) = window.configure(geo) {
            // Smithay only learns that a window stopped being a menu once it
            // is mapped (ImageMagick reuses its menu window for dialogs), and
            // refuses to place menus until then. It gets this when mapped.
            self.x11_refused_configure.insert(window.window_id(), geo);
        }
    }

    /// Once a menu is one, smithay follows its changes itself.
    fn configure_notify(
        &mut self,
        _xwm: XwmId,
        window: X11Surface,
        geometry: Rectangle<i32, Logical>,
        _above: Option<u32>,
    ) {
        if window.is_override_redirect() {
            self.x11_overlay_geometry.remove(&window.window_id());
            self.x11_overlay_moves.reported(window.window_id(), geometry.loc);
        }
    }

    fn maximize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        if let Some(window_id) = self.x11_window_id(&window)
            && self.may_come_forward(window_id)
        {
            self.maximize_window(window_id);
        }
    }

    fn unmaximize_request(&mut self, _xwm: XwmId, _window: X11Surface) {}

    fn fullscreen_request(&mut self, _xwm: XwmId, window: X11Surface) {
        if let Some(window_id) = self.x11_window_id(&window)
            && self.may_come_forward(window_id)
        {
            self.set_fullscreen(window_id, true);
        }
    }

    fn unfullscreen_request(&mut self, _xwm: XwmId, window: X11Surface) {
        if let Some(window_id) = self.x11_window_id(&window) {
            self.set_fullscreen(window_id, false);
        }
    }

    fn minimize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        if let Some(window_id) = self.x11_window_id(&window) {
            self.minimize_window(window_id);
            self.persist_layout();
        }
    }

    fn unminimize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        if let Some(window_id) = self.x11_window_id(&window)
            && self.may_come_forward(window_id)
            && let Some(area) = self.area_for_window(window_id)
        {
            self.with_area(&area, |state| {
                let now = state.now();
                if state.world.restore(window_id, now) {
                    state.apply_layout();
                    state.persist_layout();
                }
            });
        }
    }

    fn resize_request(&mut self, _xwm: XwmId, _window: X11Surface, _button: u32, _edges: ResizeEdge) {}

    /// Dragging an X11 title bar picks the window up, like Mod+drag.
    fn move_request(&mut self, _xwm: XwmId, window: X11Surface, _button: u32) {
        if let Some(window_id) = self.x11_window_id(&window) {
            self.begin_title_drag(window_id);
        }
    }

    fn allow_selection_access(&mut self, xwm: XwmId, _selection: SelectionTarget) -> bool {
        let focus = self.seat.get_keyboard().and_then(|keyboard| keyboard.current_focus());
        matches!(focus, Some(KeyboardFocus::X11(surface)) if surface.xwm_id() == Some(xwm))
    }

    fn send_selection(&mut self, _xwm: XwmId, selection: SelectionTarget, mime_type: String, fd: OwnedFd) {
        let result = match selection {
            SelectionTarget::Clipboard => {
                let clip = current_data_device_selection_userdata(&self.seat).and_then(|data| data.clone());
                if let Some(crate::launcher::Clip::Remote(remote)) = clip {
                    self.handoff_fetch(&remote, mime_type, fd);
                    return;
                }
                if let Some(clip) = clip {
                    self.serve_clip(&clip, &mime_type, fd);
                    return;
                }
                request_data_device_client_selection(&self.seat, mime_type, fd).map_err(|err| format!("{err:?}"))
            }
            SelectionTarget::Primary => {
                let clip = current_primary_selection_userdata(&self.seat).and_then(|data| data.clone());
                if let Some(crate::launcher::Clip::Remote(remote)) = clip {
                    self.handoff_fetch(&remote, mime_type, fd);
                    return;
                }
                // Text selected in one of the compositor's own fields.
                if let Some(clip) = clip {
                    clip.send(&mime_type, fd);
                    return;
                }
                request_primary_client_selection(&self.seat, mime_type, fd).map_err(|err| format!("{err:?}"))
            }
        };
        if let Err(err) = result {
            tracing::warn!("could not hand the Wayland selection to X11: {err}");
        }
    }

    fn new_selection(&mut self, _xwm: XwmId, selection: SelectionTarget, mime_types: Vec<String>) {
        self.selection_offered(selection, Some(mime_types.clone()));
        match selection {
            SelectionTarget::Clipboard => set_data_device_selection(&self.display_handle, &self.seat, mime_types, None),
            SelectionTarget::Primary => set_primary_selection(&self.display_handle, &self.seat, mime_types, None),
        }
    }

    fn cleared_selection(&mut self, _xwm: XwmId, selection: SelectionTarget) {
        match selection {
            SelectionTarget::Clipboard => {
                if current_data_device_selection_userdata(&self.seat).is_some_and(|data| data.is_none()) {
                    clear_data_device_selection(&self.display_handle, &self.seat);
                    self.selection_offered(selection, None);
                }
            }
            SelectionTarget::Primary => {
                // Only what X11 offered goes: not text selected since in one
                // of the compositor's own fields.
                if current_primary_selection_userdata(&self.seat).is_some_and(|data| data.is_none()) {
                    clear_primary_selection(&self.display_handle, &self.seat)
                }
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test setup and assertions should fail immediately on unexpected errors")]
mod tests {
    use smithay::reexports::calloop::{EventLoop, channel};

    use super::*;

    const MENU: u32 = 0x40_0100;

    fn place(left: i32, top: i32) -> Point<i32, Logical> {
        (left, top).into()
    }

    /// How often `done` was called, and when first, for an export that runs
    /// `script` with `limit`, after watching the loop for `watch`.
    fn export(script: &str, limit: Duration, watch: Duration) -> (usize, Option<Duration>) {
        struct Seen {
            started: Instant,
            calls: usize,
            first: Option<Duration>,
        }
        let mut event_loop = EventLoop::<Seen>::try_new().expect("an event loop");
        let mut seen = Seen { started: Instant::now(), calls: 0, first: None };
        let mut command = Command::new("sh");
        command.args(["-c", script]);
        let _export = export_off_loop(&event_loop.handle(), command, limit, |seen: &mut Seen| {
            seen.calls += 1;
            seen.first.get_or_insert(seen.started.elapsed());
        })
        .expect("start the export");
        assert!(seen.started.elapsed() < Duration::from_millis(500), "starting the export waited for it");
        while seen.started.elapsed() < watch {
            event_loop.dispatch(Duration::from_millis(20), &mut seen).expect("dispatch");
        }
        (seen.calls, seen.first)
    }

    #[test]
    fn autostart_follows_the_export_once() {
        let limit = Duration::from_millis(1500);
        for script in ["sleep 0.2", "sleep 0.2; exit 1"] {
            let (calls, first) = export(script, limit, Duration::from_secs(2));
            assert_eq!(calls, 1, "{script}");
            let first = first.expect("autostart ran");
            assert!(first >= Duration::from_millis(200) && first < limit, "{script}: {first:?}");
        }
    }

    #[test]
    fn a_hung_export_holds_autostart_up_to_the_limit() {
        let limit = Duration::from_millis(200);
        // It ends after the limit, which must not start autostart again.
        let (calls, first) = export("sleep 0.8", limit, Duration::from_millis(1300));
        assert_eq!(calls, 1);
        let first = first.expect("autostart ran");
        assert!(first >= limit && first < Duration::from_millis(800), "{first:?}");
    }

    #[test]
    fn stopping_a_hung_export_kills_and_reaps_it() {
        let event_loop = EventLoop::<()>::try_new().expect("an event loop");
        let mut command = Command::new("sleep");
        command.arg("30");
        let (keep, kept) = mpsc::channel();
        let started = Instant::now();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            drop(keep);
        });
        // `None` comes only after the command was killed and waited for.
        assert_eq!(run_while_kept(command, &kept).expect("run the export"), None);
        assert!(started.elapsed() < Duration::from_secs(5));

        let mut command = Command::new("sleep");
        command.arg("30");
        let limit = Duration::from_millis(1);
        let mut export = export_off_loop(&event_loop.handle(), command, limit, |()| {}).expect("start the export");
        let started = Instant::now();
        export.stop();
        assert!(started.elapsed() < Duration::from_secs(5), "stopping waited for the command to end by itself");
    }

    #[test]
    fn a_late_report_of_an_earlier_move_does_not_lose_a_later_one() {
        let mut moves = OverlayMoves::default();
        let now = Instant::now();
        assert_eq!(moves.heading(MENU, now), None);
        // Its window moves twice before the X server reports anything.
        moves.asked(MENU, place(700, 300), now);
        moves.asked(MENU, place(700, 500), now);
        // The first move is reported: the menu is still going to the second
        // place, and a third move starts from there, not from the first.
        moves.reported(MENU, place(700, 300));
        assert_eq!(moves.heading(MENU, now), Some(place(700, 500)));
        moves.asked(MENU, place(100, 500), now);
        moves.reported(MENU, place(700, 500));
        assert_eq!(moves.heading(MENU, now), Some(place(100, 500)));
        // With the last report, the X server's word is the menu's place.
        moves.reported(MENU, place(100, 500));
        assert_eq!(moves.heading(MENU, now), None);
    }

    #[test]
    fn a_report_of_a_later_move_covers_the_ones_before_it() {
        let mut moves = OverlayMoves::default();
        let now = Instant::now();
        moves.asked(MENU, place(10, 10), now);
        moves.asked(MENU, place(20, 10), now);
        moves.asked(MENU, place(30, 10), now);
        moves.reported(MENU, place(20, 10));
        assert_eq!(moves.heading(MENU, now), Some(place(30, 10)));
    }

    #[test]
    fn a_place_nobody_asked_for_leaves_moves_on_their_way() {
        let mut moves = OverlayMoves::default();
        let now = Instant::now();
        moves.asked(MENU, place(10, 10), now);
        // The program moved its own menu meanwhile, or another menu moved.
        moves.reported(MENU, place(55, 66));
        moves.reported(MENU + 1, place(10, 10));
        assert_eq!(moves.heading(MENU, now), Some(place(10, 10)));
        assert_eq!(moves.heading(MENU + 1, now), None);
    }

    #[test]
    fn a_move_never_reported_is_given_up_and_a_closed_menu_forgotten() {
        let mut moves = OverlayMoves::default();
        let now = Instant::now();
        moves.asked(MENU, place(10, 10), now);
        assert_eq!(moves.heading(MENU, now + MOVE_WAIT - Duration::from_millis(1)), Some(place(10, 10)));
        assert_eq!(moves.heading(MENU, now + MOVE_WAIT), None);
        moves.asked(MENU, place(20, 10), now);
        moves.forget(MENU);
        assert_eq!(moves.heading(MENU, now), None);
    }

    #[test]
    fn a_server_that_does_not_answer_holds_up_the_reader_only() {
        let (questions, incoming) = mpsc::channel();
        let (answers, replies) = channel::channel();
        let (stuck, release) = mpsc::channel::<()>();
        let reader = std::thread::spawn(move || {
            answer_questions(&incoming, &answers, |window| {
                // A server under a grab: the first window waits for it.
                if window == 1 {
                    let _ = release.recv();
                }
                Some(window == 2)
            });
        });
        // Queue requests without waiting for Xwayland.
        let started = Instant::now();
        questions.send(1).unwrap();
        questions.send(2).unwrap();
        assert!(started.elapsed() < Duration::from_millis(500));
        stuck.send(()).unwrap();
        drop(questions);
        reader.join().unwrap();
        let mut said = Vec::new();
        let mut event_loop = EventLoop::<Vec<(u32, bool)>>::try_new().unwrap();
        event_loop
            .handle()
            .insert_source(replies, |event, _, said| {
                if let channel::Event::Msg(answer) = event {
                    said.push(answer);
                }
            })
            .unwrap();
        event_loop.dispatch(Duration::from_millis(100), &mut said).unwrap();
        assert_eq!(said, [(1, false), (2, true)]);
    }

    #[test]
    fn a_reader_stops_when_the_connection_is_lost() {
        let (questions, incoming) = mpsc::channel();
        let (answers, _replies) = channel::channel();
        questions.send(1).unwrap();
        questions.send(2).unwrap();
        let mut asked = Vec::new();
        answer_questions(&incoming, &answers, |window| {
            asked.push(window);
            None
        });
        assert_eq!(asked, [1]);
    }

    #[test]
    fn state_messages_ask_for_attention() {
        let attention = 300;
        assert_eq!(state_request([1, attention, 0, 1, 0], attention), Some(X11Request::Attention));
        assert_eq!(state_request([1, 200, attention, 1, 0], attention), Some(X11Request::Attention));
        assert_eq!(state_request([0, attention, 0, 1, 0], attention), Some(X11Request::Withdraw));
        assert_eq!(state_request([2, attention, 0, 1, 0], attention), Some(X11Request::Toggle));
        assert_eq!(state_request([1, 200, 0, attention, 0], attention), None, "only two are states");
        assert_eq!(state_request([7, attention, 0, 1, 0], attention), None);
    }

    #[test]
    fn only_a_one_asks_to_bypass_the_compositor() {
        assert!(bypass_hint(32, &1u32.to_ne_bytes()));
        // No preference, and asking to stay composited.
        assert!(!bypass_hint(32, &0u32.to_ne_bytes()));
        assert!(!bypass_hint(32, &2u32.to_ne_bytes()));
        // Not set, or not a number.
        assert!(!bypass_hint(0, &[]));
        assert!(!bypass_hint(8, b"1"));
        assert!(!bypass_hint(32, &[1, 0]));
    }
}
