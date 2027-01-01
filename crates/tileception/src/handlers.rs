//! Wayland protocol handlers.

use smithay::{
    backend::renderer::utils::on_commit_buffer_handler,
    backend::{allocator::dmabuf::Dmabuf, renderer::ImportDma},
    delegate_data_device, delegate_dmabuf, delegate_drm_syncobj, delegate_primary_selection, delegate_seat,
    delegate_xdg_decoration, delegate_xdg_dialog, delegate_xdg_foreign, delegate_xdg_shell,
    desktop::{PopupKind, find_popup_root_surface, get_popup_toplevel_coords},
    input::{Seat, SeatHandler, SeatState, pointer::CursorImageStatus},
    reexports::{
        calloop::Interest,
        wayland_protocols::{
            ext::data_control::v1::server::{
                ext_data_control_device_v1::ExtDataControlDeviceV1,
                ext_data_control_manager_v1::ExtDataControlManagerV1,
                ext_data_control_source_v1::ExtDataControlSourceV1,
            },
            xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode as DecorationMode,
        },
        wayland_protocols_wlr::data_control::v1::server::{
            zwlr_data_control_device_v1::ZwlrDataControlDeviceV1,
            zwlr_data_control_manager_v1::ZwlrDataControlManagerV1,
            zwlr_data_control_source_v1::ZwlrDataControlSourceV1,
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, Resource, delegate_dispatch, delegate_global_dispatch,
            protocol::{
                wl_buffer, wl_callback, wl_compositor, wl_seat, wl_subcompositor, wl_subsurface, wl_surface::WlSurface,
            },
        },
    },
    utils::{Rectangle, Serial},
    wayland::{
        buffer::BufferHandler,
        compositor::{
            BufferAssignment, CompositorClientState, CompositorHandler, CompositorState, SubsurfaceUserData,
            SurfaceAttributes, SurfaceUserData, add_blocker, add_pre_commit_hook, get_parent, is_sync_subsurface,
            with_states,
        },
        dmabuf::{DmabufGlobal, DmabufHandler, DmabufState, ImportNotifier, get_dmabuf},
        drm_syncobj::{DrmSyncobjCachedState, DrmSyncobjHandler, DrmSyncobjState},
        output::OutputHandler,
        selection::{
            SelectionHandler, SelectionSource, SelectionTarget,
            data_device::{
                ClientDndGrabHandler, DataDeviceHandler, DataDeviceState, ServerDndGrabHandler, set_data_device_focus,
            },
            ext_data_control,
            primary_selection::{PrimarySelectionHandler, PrimarySelectionState, set_primary_focus},
            wlr_data_control,
        },
        shell::xdg::{
            PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState,
            decoration::XdgDecorationHandler, dialog::XdgDialogHandler,
        },
        shm::{ShmHandler, ShmState},
        xdg_foreign::{XdgForeignHandler, XdgForeignState},
    },
};

use std::os::unix::io::OwnedFd;

use crate::state::{ClientState, Tileception};

impl CompositorHandler for Tileception {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor_state
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        if let Some(xwayland) = client.get_data::<smithay::xwayland::XWaylandClientData>() {
            return &xwayland.compositor_state;
        }
        &client.get_data::<ClientState>().expect("clients are inserted with ClientState").compositor_state
    }

    /// Holds a client's commit back until its GPU work is done, so we never
    /// draw a half-rendered buffer. The surface learns the output's scale
    /// before it first draws.
    fn new_surface(&mut self, surface: &WlSurface) {
        let scale = self.scale;
        with_states(surface, |states| crate::scale::send_scale_state(surface, states, scale));
        add_pre_commit_hook::<Self, _>(surface, |state, _dh, surface| {
            crate::frame_timing::note_superseding_commit(surface);
            let mut acquire = None;
            let dmabuf = with_states(surface, |data| {
                acquire.clone_from(&data.cached_state.get::<DrmSyncobjCachedState>().pending().acquire_point);
                data.cached_state.get::<SurfaceAttributes>().pending().buffer.as_ref().and_then(|assignment| {
                    match assignment {
                        BufferAssignment::NewBuffer(buffer) => get_dmabuf(buffer).cloned().ok(),
                        _ => None,
                    }
                })
            });
            let Some(dmabuf) = dmabuf else { return };
            let Some(client) = surface.client() else { return };
            let release = move |state: &mut Tileception| {
                let display_handle = state.display_handle.clone();
                state.client_compositor_state(&client).blocker_cleared(state, &display_handle);
            };
            if let Some(point) = acquire
                && let Ok((blocker, source)) = point.generate_blocker()
            {
                let release = release.clone();
                if state
                    .loop_handle
                    .insert_source(source, move |_, _, state| {
                        release(state);
                        Ok(())
                    })
                    .is_ok()
                {
                    add_blocker(surface, blocker);
                    return;
                }
            }
            if let Ok((blocker, source)) = dmabuf.generate_blocker(Interest::READ)
                && state
                    .loop_handle
                    .insert_source(source, move |_, _, state| {
                        release(state);
                        Ok(())
                    })
                    .is_ok()
            {
                add_blocker(surface, blocker);
            }
        });
    }

    fn commit(&mut self, surface: &WlSurface) {
        crate::frame_timing::apply_superseded_feedback(surface);
        self.track_fifo_barrier(surface);
        if let Some(area) = self.area_for_surface(surface)
            && self.context_area().as_ref() != Some(&area)
        {
            self.with_area(&area, |state| CompositorHandler::commit(state, surface));
            return;
        }
        // Read before the buffer handler takes the damage of a new buffer.
        self.computer_commit(surface, crate::computer::damage_of(surface));
        on_commit_buffer_handler::<Self>(surface);
        if self.dashboard_commit(surface) {
            return;
        }
        // Shown in the next frame, not whenever the screen is next polled.
        self.schedule_render();
        // Not before the surface has drawn: foot crashes on an enter before
        // its first configure. The context belongs to the surface's output.
        if let Some(output) = &self.output
            && crate::scale::has_buffer(surface)
        {
            output.enter(surface);
            with_states(surface, |states| crate::scale::send_scale_state(surface, states, self.scale));
        }
        if self.drag_icon_commit(surface) {
            return;
        }
        if self.commit_layer(surface) {
            self.popups.commit(surface);
            return;
        }
        if !is_sync_subsurface(surface) {
            let mut root = surface.clone();
            while let Some(parent) = get_parent(&root) {
                root = parent;
            }
            if let Some(window_id) = self.window_id(&root) {
                let window = &self.windows[&window_id];
                window.on_commit();
                let unplaced =
                    root == *surface && window.toplevel().is_some_and(|toplevel| !toplevel.is_initial_configure_sent());
                let geo = window.geometry();
                if unplaced {
                    self.place_window(window_id);
                } else if self.child_drawn(window_id) {
                    // Placed where its parent is shown, once it has drawn.
                } else if self.world.float_needs_size(window_id) && geo.size.w > 0 && geo.size.h > 0 {
                    // A new floating window has drawn at the size it wants.
                    self.size_float(window_id, geo.size.w as f64, geo.size.h as f64);
                    self.apply_layout();
                } else if let Some(rect) = self.world.float_rect(window_id) {
                    // A floating window that grew past its rectangle (a dialog
                    // filling in) gets the room, rather than being shrunk into
                    // a preview that takes no clicks. Not while being resized.
                    let (width, height) = (geo.size.w as f64, geo.size.h as f64);
                    let resizing = self.resize_drag.is_some_and(|drag| drag.window == window_id);
                    // Fullscreen is the screen's size, not the window's own.
                    let fullscreen = self.fullscreen == Some(window_id);
                    // Settings draws at the size it is given; a frame drawn
                    // before a refit must not undo it.
                    let settings = self.is_settings_window(window_id);
                    if !resizing && !fullscreen && !settings && (width > rect.w + 0.5 || height > rect.h + 0.5) {
                        self.world.grow_float(window_id, width, height);
                        self.apply_layout();
                    }
                }
            }
        }

        self.popups.commit(surface);
        if let Some(PopupKind::Xdg(popup)) = self.popups.find_popup(surface)
            && !popup.is_initial_configure_sent()
        {
            // The initial configure is always allowed.
            let _ = popup.send_configure();
        }
    }
}

impl BufferHandler for Tileception {
    fn buffer_destroyed(&mut self, buffer: &wl_buffer::WlBuffer) {
        self.dashboard_buffer_destroyed(buffer);
    }
}

impl ShmHandler for Tileception {
    fn shm_state(&self) -> &ShmState {
        &self.shm_state
    }
}

// Blur tracks the number of wl_region operations before Smithay copies a region.
delegate_global_dispatch!(Tileception: [wl_compositor::WlCompositor: ()] => CompositorState);
delegate_global_dispatch!(Tileception: [wl_subcompositor::WlSubcompositor: ()] => CompositorState);
delegate_dispatch!(Tileception: [wl_compositor::WlCompositor: ()] => CompositorState);
delegate_dispatch!(Tileception: [WlSurface: SurfaceUserData] => CompositorState);
delegate_dispatch!(Tileception: [wl_callback::WlCallback: ()] => CompositorState);
delegate_dispatch!(Tileception: [wl_subcompositor::WlSubcompositor: ()] => CompositorState);
delegate_dispatch!(Tileception: [wl_subsurface::WlSubsurface: SubsurfaceUserData] => CompositorState);
// wl_shm is dispatched in dashboard_shm, which limits the dashboard's clients.

/// Programs name a pointer shape (cursor-shape-v1) and Tileception draws it
/// from its own theme; tablets have no pointer images of their own here.
impl smithay::wayland::tablet_manager::TabletSeatHandler for Tileception {}
smithay::delegate_cursor_shape!(Tileception);

impl SeatHandler for Tileception {
    type KeyboardFocus = crate::focus::KeyboardFocus;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<Tileception> {
        &mut self.seat_state
    }

    fn cursor_image(&mut self, seat: &Seat<Self>, image: CursorImageStatus) {
        // Dashboard plugins draw inside their frames, not the pointer; the
        // agent's pointer is drawn as its own.
        if self.is_dashboard_seat(seat) || self.is_computer_seat(seat) {
            return;
        }
        self.cursor_status = image;
    }

    fn focus_changed(&mut self, seat: &Seat<Self>, focused: Option<&crate::focus::KeyboardFocus>) {
        use smithay::wayland::seat::WaylandFocus;
        let display_handle = &self.display_handle;
        let client = focused
            .and_then(|target| target.wl_surface())
            .and_then(|surface| display_handle.get_client(surface.id()).ok());
        set_data_device_focus(display_handle, seat, client.clone());
        set_primary_focus(display_handle, seat, client);
    }

    fn led_state_changed(&mut self, seat: &Seat<Self>, led_state: smithay::input::keyboard::LedState) {
        if *seat == self.seat {
            self.update_lock_lights(led_state);
        }
    }
}

delegate_seat!(Tileception);

impl SelectionHandler for Tileception {
    // Some(clip) is owned by the compositor; None bridges an X11 selection.
    type SelectionUserData = Option<crate::launcher::Clip>;

    /// A Wayland client set the clipboard: offer it to X11 programs too.
    fn new_selection(&mut self, ty: SelectionTarget, source: Option<SelectionSource>, _seat: Seat<Self>) {
        let mime_types = source.map(|offered| offered.mime_types());
        self.selection_offered(ty, mime_types.clone());
        if let Some(xwm) = self.xwm.as_mut()
            && let Err(err) = xwm.new_selection(ty, mime_types)
        {
            tracing::warn!("could not offer the selection to X11: {err:?}");
        }
    }

    /// A Wayland client pastes what an X11 program copied.
    fn send_selection(
        &mut self,
        ty: SelectionTarget,
        mime_type: String,
        fd: OwnedFd,
        _seat: Seat<Self>,
        clip: &Option<crate::launcher::Clip>,
    ) {
        if let Some(crate::launcher::Clip::Remote(remote)) = clip {
            self.handoff_fetch(&remote.clone(), mime_type, fd);
            return;
        }
        if let Some(clip) = clip {
            self.serve_clip(clip, &mime_type, fd);
            return;
        }
        self.send_x11_selection(ty, mime_type, fd);
    }
}

impl PrimarySelectionHandler for Tileception {
    fn primary_selection_state(&self) -> &PrimarySelectionState {
        &self.primary_selection_state
    }
}

delegate_primary_selection!(Tileception);

impl DataDeviceHandler for Tileception {
    fn data_device_state(&self) -> &DataDeviceState {
        &self.data_device_state
    }
}

impl ClientDndGrabHandler for Tileception {
    fn started(
        &mut self,
        source: Option<smithay::reexports::wayland_server::protocol::wl_data_source::WlDataSource>,
        icon: Option<WlSurface>,
        _seat: Seat<Self>,
    ) {
        self.drag_started(source, icon);
    }

    fn dropped(&mut self, _target: Option<WlSurface>, _validated: bool, _seat: Seat<Self>) {
        self.drag_ended();
    }
}

/// Tileception's own drags carry another machine's drag on here.
impl ServerDndGrabHandler for Tileception {
    fn dropped(&mut self, _seat: Seat<Self>) {
        self.handoff_drag_dropped();
    }

    fn cancelled(&mut self, _seat: Seat<Self>) {
        self.handoff_drag_finished();
    }

    fn send(&mut self, mime_type: String, fd: std::os::fd::OwnedFd, _seat: Seat<Self>) {
        self.handoff_drag_send(mime_type, fd);
    }

    fn finished(&mut self, _seat: Seat<Self>) {
        self.handoff_drag_finished();
    }
}

delegate_data_device!(Tileception);

impl wlr_data_control::DataControlHandler for Tileception {
    fn data_control_state(&self) -> &wlr_data_control::DataControlState {
        &self.wlr_data_control_state
    }
}

// `delegate_data_control!` without the device, which is dispatched below.
delegate_global_dispatch!(Tileception: [ZwlrDataControlManagerV1: wlr_data_control::DataControlManagerGlobalData] => wlr_data_control::DataControlState);
delegate_dispatch!(Tileception: [ZwlrDataControlManagerV1: wlr_data_control::DataControlManagerUserData] => wlr_data_control::DataControlState);
delegate_dispatch!(Tileception: [ZwlrDataControlSourceV1: wlr_data_control::DataControlSourceUserData] => wlr_data_control::DataControlState);

/// Whether persistence's helper is the one offering the clipboard again is
/// only known here: a `SelectionSource` does not say whose it is.
impl Dispatch<ZwlrDataControlDeviceV1, wlr_data_control::DataControlDeviceUserData> for Tileception {
    fn request(
        state: &mut Self,
        client: &Client,
        device: &ZwlrDataControlDeviceV1,
        request: <ZwlrDataControlDeviceV1 as Resource>::Request,
        data: &wlr_data_control::DataControlDeviceUserData,
        display: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        state.clipboard_requested(client, |state| {
            <wlr_data_control::DataControlState as Dispatch<_, _, Self>>::request(
                state, client, device, request, data, display, data_init,
            );
        });
    }
}

impl ext_data_control::DataControlHandler for Tileception {
    fn data_control_state(&self) -> &ext_data_control::DataControlState {
        &self.ext_data_control_state
    }
}

// `delegate_ext_data_control!` without the device, which is dispatched below.
delegate_global_dispatch!(Tileception: [ExtDataControlManagerV1: ext_data_control::ExtDataControlManagerGlobalData] => ext_data_control::DataControlState);
delegate_dispatch!(Tileception: [ExtDataControlManagerV1: ext_data_control::ExtDataControlManagerUserData] => ext_data_control::DataControlState);
delegate_dispatch!(Tileception: [ExtDataControlSourceV1: ext_data_control::ExtDataControlSourceUserData] => ext_data_control::DataControlState);

/// As for [`ZwlrDataControlDeviceV1`].
impl Dispatch<ExtDataControlDeviceV1, ext_data_control::ExtDataControlDeviceUserData> for Tileception {
    fn request(
        state: &mut Self,
        client: &Client,
        device: &ExtDataControlDeviceV1,
        request: <ExtDataControlDeviceV1 as Resource>::Request,
        data: &ext_data_control::ExtDataControlDeviceUserData,
        display: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        state.clipboard_requested(client, |state| {
            <ext_data_control::DataControlState as Dispatch<_, _, Self>>::request(
                state, client, device, request, data, display, data_init,
            );
        });
    }
}

impl OutputHandler for Tileception {}

// smithay's `delegate_output!`, but for wl_output globals: the stand-ins
// for other machines' screens are for Xwayland alone (handoff::screens).
smithay::reexports::wayland_server::delegate_global_dispatch!(Tileception: [
    smithay::reexports::wayland_protocols::xdg::xdg_output::zv1::server::zxdg_output_manager_v1::ZxdgOutputManagerV1: ()
] => smithay::wayland::output::OutputManagerState);
smithay::reexports::wayland_server::delegate_dispatch!(Tileception: [
    smithay::reexports::wayland_server::protocol::wl_output::WlOutput: smithay::wayland::output::OutputUserData
] => smithay::wayland::output::OutputManagerState);
smithay::reexports::wayland_server::delegate_dispatch!(Tileception: [
    smithay::reexports::wayland_protocols::xdg::xdg_output::zv1::server::zxdg_output_v1::ZxdgOutputV1: smithay::wayland::output::XdgOutputUserData
] => smithay::wayland::output::OutputManagerState);
smithay::reexports::wayland_server::delegate_dispatch!(Tileception: [
    smithay::reexports::wayland_protocols::xdg::xdg_output::zv1::server::zxdg_output_manager_v1::ZxdgOutputManagerV1: ()
] => smithay::wayland::output::OutputManagerState);

impl
    smithay::reexports::wayland_server::GlobalDispatch<
        smithay::reexports::wayland_server::protocol::wl_output::WlOutput,
        smithay::wayland::output::WlOutputData,
    > for Tileception
{
    fn bind(
        state: &mut Self,
        handle: &smithay::reexports::wayland_server::DisplayHandle,
        client: &Client,
        resource: smithay::reexports::wayland_server::New<
            smithay::reexports::wayland_server::protocol::wl_output::WlOutput,
        >,
        global_data: &smithay::wayland::output::WlOutputData,
        data_init: &mut smithay::reexports::wayland_server::DataInit<'_, Self>,
    ) {
        <smithay::wayland::output::OutputManagerState as smithay::reexports::wayland_server::GlobalDispatch<
            smithay::reexports::wayland_server::protocol::wl_output::WlOutput,
            smithay::wayland::output::WlOutputData,
            Self,
        >>::bind(state, handle, client, resource, global_data, data_init);
    }

    fn can_view(client: Client, global_data: &smithay::wayland::output::WlOutputData) -> bool {
        // PROTOTYPE: smithay keeps the output in the global's data to
        // itself, but prints its name.
        let stand_in = format!("{global_data:?}").contains(crate::handoff::PEER_SCREEN);
        !stand_in || client.get_data::<smithay::xwayland::XWaylandClientData>().is_some()
    }
}

impl XdgShellHandler for Tileception {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_shell_state
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        self.new_window(surface);
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        self.remove_window(surface.wl_surface());
    }

    /// Other programs' window lists show the new title.
    fn title_changed(&mut self, _surface: ToplevelSurface) {
        self.mark_toplevels_dirty();
    }

    /// Other programs' window lists show the new app id.
    fn app_id_changed(&mut self, _surface: ToplevelSurface) {
        self.mark_toplevels_dirty();
    }

    fn parent_changed(&mut self, surface: ToplevelSurface) {
        if let Some(window_id) = self.window_id(surface.wl_surface()) {
            self.window_parent_changed(window_id);
        }
    }

    fn new_popup(&mut self, surface: PopupSurface, _positioner: PositionerState) {
        self.unconstrain_popup(&surface);
        if let Ok(root) = find_popup_root_surface(&PopupKind::Xdg(surface.clone()))
            && let Some(window) = self.window_id(&root).filter(|window| self.handoff.windows.away.contains_key(window))
        {
            let geometry = surface.with_pending_state(|state| state.geometry);
            let room = self.away_room(window);
            tracing::info!(?geometry, ?room, "handoff: a menu opens in window {} shown elsewhere", window.0);
        }
        let _ = self.popups.track_popup(PopupKind::Xdg(surface));
    }

    fn reposition_request(&mut self, surface: PopupSurface, positioner: PositionerState, token: u32) {
        surface.with_pending_state(|state| {
            state.geometry = positioner.get_geometry();
            state.positioner = positioner;
        });
        self.unconstrain_popup(&surface);
        surface.send_repositioned(token);
    }

    /// Dragging a title bar picks the window up, like Alt+drag.
    fn move_request(&mut self, surface: ToplevelSurface, seat: wl_seat::WlSeat, _serial: Serial) {
        // A drag of the agent's would move the person's pointer.
        if Seat::<Self>::from_resource(&seat).is_some_and(|seat| self.is_computer_seat(&seat)) {
            return;
        }
        if let Some(window_id) = self.window_id(surface.wl_surface()) {
            self.begin_title_drag(window_id);
        }
    }

    /// The maximize button frames the window on its own; pressing it again
    /// goes back. The window is never told it is maximized, so the button
    /// keeps asking to maximize and works as a toggle. Not before the first
    /// commit: smithay's default configures right away, and a window
    /// configured early is never placed (KeePassXC asks this way).
    fn maximize_request(&mut self, surface: ToplevelSurface) {
        if !surface.is_initial_configure_sent() {
            return;
        }
        if let Some(window_id) = self.window_id(surface.wl_surface())
            && self.may_come_forward(window_id)
        {
            self.maximize_window(window_id);
        }
        // The protocol wants an answer even when the size stays the same.
        surface.send_configure();
    }

    /// A menu takes the keyboard and pointer until it is dismissed, so a click
    /// outside closes it.
    fn fullscreen_request(
        &mut self,
        surface: ToplevelSurface,
        requested_output: Option<smithay::reexports::wayland_server::protocol::wl_output::WlOutput>,
    ) {
        match self.window_id(surface.wl_surface()) {
            Some(window_id) => {
                if !self.may_come_forward(window_id) {
                    // The protocol wants an answer even when nothing changes.
                    surface.send_configure();
                    return;
                }
                if let Some(output) = requested_output.as_ref().and_then(smithay::output::Output::from_resource)
                    && self.output_for_window(window_id).is_some()
                {
                    let _ = self.move_window_to_output(window_id, &output);
                }
                self.set_fullscreen(window_id, true);
            }
            // Not placed yet: remember it for the first configure.
            None => surface.with_pending_state(|pending| {
                pending
                    .states
                    .set(smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State::Fullscreen);
            }),
        }
    }

    /// The minimize button in a program's own title bar.
    fn minimize_request(&mut self, surface: ToplevelSurface) {
        if let Some(window_id) = self.window_id(surface.wl_surface()) {
            self.minimize_window(window_id);
            self.persist_layout();
        }
    }

    fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
        if let Some(window_id) = self.window_id(surface.wl_surface()) {
            self.set_fullscreen(window_id, false);
        }
    }

    fn grab(&mut self, surface: PopupSurface, seat: wl_seat::WlSeat, serial: Serial) {
        use smithay::{
            desktop::{PopupKeyboardGrab, PopupPointerGrab, PopupUngrabStrategy},
            input::pointer::Focus,
        };
        let Some(seat) = Seat::<Tileception>::from_resource(&seat) else { return };
        let kind = PopupKind::Xdg(surface);
        let Ok(root) = find_popup_root_surface(&kind) else { return };
        if self.window_id(&root).is_none() {
            return;
        }
        let away = self.window_id(&root).is_some_and(|window| self.handoff.windows.away.contains_key(&window));
        let root_focus = crate::focus::KeyboardFocus::Wayland(root);
        let mut grab = match self.popups.grab_popup(root_focus, kind, &seat, serial) {
            Ok(grab) => grab,
            Err(error) => {
                if away {
                    tracing::info!("handoff: a menu of a window shown elsewhere refused its grab: {error:?}");
                }
                return;
            }
        };
        if let Some(keyboard) = seat.get_keyboard() {
            if keyboard.is_grabbed()
                && !(keyboard.has_grab(serial) || keyboard.has_grab(grab.previous_serial().unwrap_or(serial)))
            {
                if away {
                    tracing::info!("handoff: a menu of a window shown elsewhere closed: the keyboard is held");
                }
                grab.ungrab(PopupUngrabStrategy::All);
                return;
            }
            keyboard.set_focus(self, grab.current_grab(), serial);
            keyboard.set_grab(self, PopupKeyboardGrab::new(&grab), serial);
        }
        if let Some(pointer) = seat.get_pointer() {
            if pointer.is_grabbed()
                && !(pointer.has_grab(serial)
                    || pointer.has_grab(grab.previous_serial().unwrap_or_else(|| grab.serial())))
            {
                if away {
                    tracing::info!("handoff: a menu of a window shown elsewhere closed: the pointer is held");
                }
                grab.ungrab(PopupUngrabStrategy::All);
                return;
            }
            if away {
                tracing::info!("handoff: a menu of a window shown elsewhere opened with its grab");
            }
            pointer.set_grab(self, PopupPointerGrab::new(&grab), serial, Focus::Keep);
        }
    }
}

delegate_xdg_shell!(Tileception);

// A program hands another one a handle to its window, so that the other's
// window can be a dialog of it: the desktop portal's file chooser, for one.
impl XdgForeignHandler for Tileception {
    fn xdg_foreign_state(&mut self) -> &mut XdgForeignState {
        &mut self.xdg_foreign_state
    }
}

delegate_xdg_foreign!(Tileception);

impl XdgDialogHandler for Tileception {
    fn modal_changed(&mut self, toplevel: ToplevelSurface, _is_modal: bool) {
        // The dialog takes the focus from its parent, or gives it up.
        if let Some(area) = self.area_for_surface(toplevel.wl_surface())
            && self.context_area().as_ref() != Some(&area)
        {
            self.with_area(&area, Self::apply_layout);
            return;
        }
        self.apply_layout();
    }
}

delegate_xdg_dialog!(Tileception);

impl Tileception {
    /// Keeps popups inside the screen, relative to their window's place on it.
    fn unconstrain_popup(&mut self, popup: &PopupSurface) {
        let Ok(root) = find_popup_root_surface(&PopupKind::Xdg(popup.clone())) else { return };
        let Some(window_id) = self.window_id(&root) else { return };
        // Shown on another machine: kept on the screen there.
        if let Some(room) = self.away_room(window_id) {
            let mut target = Rectangle::new((room.left, room.top).into(), (room.width, room.height).into());
            target.loc -= get_popup_toplevel_coords(&PopupKind::Xdg(popup.clone()));
            popup.with_pending_state(|state| {
                state.geometry = state.positioner.get_unconstrained_geometry(target);
            });
            return;
        }
        if let Some(area) = self.area_for_window(window_id)
            && self.context_area().as_ref() != Some(&area)
        {
            self.with_area(&area, |state| state.unconstrain_popup(popup));
            return;
        }
        let Some(drawn) = self.drawn_windows(self.now()).into_iter().find(|candidate| candidate.window_id == window_id)
        else {
            return;
        };
        // A floating window's menus may reach over the areas beside its own.
        let screen = self.world.room_for(drawn.role);
        let mut target = Rectangle::new(
            (
                ((screen.x - drawn.origin.x) / drawn.scale.0).floor() as i32,
                ((screen.y - drawn.origin.y) / drawn.scale.1).floor() as i32,
            )
                .into(),
            ((screen.w / drawn.scale.0) as i32, (screen.h / drawn.scale.1) as i32).into(),
        );
        target.loc -= get_popup_toplevel_coords(&PopupKind::Xdg(popup.clone()));
        popup.with_pending_state(|state| {
            state.geometry = state.positioner.get_unconstrained_geometry(target);
        });
    }
}

/// Windows tile, so ask clients not to draw their own title bars and shadows.
impl XdgDecorationHandler for Tileception {
    fn new_decoration(&mut self, toplevel: ToplevelSurface) {
        toplevel.with_pending_state(|state| state.decoration_mode = Some(DecorationMode::ServerSide));
    }

    fn request_mode(&mut self, toplevel: ToplevelSurface, _mode: DecorationMode) {
        toplevel.with_pending_state(|state| state.decoration_mode = Some(DecorationMode::ServerSide));
        if toplevel.is_initial_configure_sent() {
            toplevel.send_pending_configure();
        }
    }

    fn unset_mode(&mut self, toplevel: ToplevelSurface) {
        self.request_mode(toplevel, DecorationMode::ServerSide);
    }
}

delegate_xdg_decoration!(Tileception);

impl DmabufHandler for Tileception {
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self.dmabuf.as_mut().expect("dmabuf global exists when clients use it").0
    }

    fn dmabuf_imported(&mut self, _global: &DmabufGlobal, dmabuf: Dmabuf, notifier: ImportNotifier) {
        // A dashboard plugin's buffers are limited in size and number
        // before anything is imported for them, as its shm buffers are.
        let dashboard = notifier.client().and_then(|client| crate::dashboard_shm::shared_of(&client));
        if let Some(shared) = &dashboard {
            let size = smithay::backend::allocator::Buffer::size(&dmabuf);
            let largest = crate::dashboard_surface::LARGEST_BUFFER;
            if size.w > largest || size.h > largest {
                return notifier.invalid_dimensions();
            }
            if !shared.lock().is_ok_and(|mut counted| counted.shared.buffer().is_ok()) {
                tracing::warn!("a dashboard plugin has too many buffers; its dmabuf is refused");
                return notifier.failed();
            }
        }
        let renderer = match (self.udev.as_mut(), self.headless.as_mut()) {
            (Some(udev), _) => Some(&mut udev.renderer),
            (None, Some(headless)) => Some(&mut headless.renderer),
            _ => None,
        };
        let imported = renderer.is_some_and(|gles| gles.import_dmabuf(&dmabuf, None).is_ok());
        let buffer = if imported {
            notifier.successful::<Tileception>().ok()
        } else {
            notifier.failed();
            None
        };
        match (dashboard, buffer) {
            (Some(shared), Some(buffer)) => self.dashboard_dmabuf(&buffer, shared),
            // Counted above, and never made.
            (Some(shared), None) => {
                if let Ok(mut counted) = shared.lock() {
                    counted.shared.buffer_destroyed();
                }
            }
            _ => {}
        }
    }
}

delegate_dmabuf!(Tileception);

impl DrmSyncobjHandler for Tileception {
    fn drm_syncobj_state(&mut self) -> Option<&mut DrmSyncobjState> {
        self.syncobj_state.as_mut()
    }
}

delegate_drm_syncobj!(Tileception);
