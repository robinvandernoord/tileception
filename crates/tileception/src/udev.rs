//! Runs Tileception as the session's compositor: DRM/KMS for output, libinput for
//! input, libseat for device access and VT switching.
//!
//! Independent scanout devices per GPU, with one primary compositor renderer.
//! Outputs on other GPUs show frames it draws; see `mirror`.

use std::{
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

use crate::frame_timing::FrameDone;
use crate::{Tileception, mirror::Mirror};
use smithay::{
    backend::{
        allocator::{
            Fourcc,
            gbm::{GbmAllocator, GbmBufferFlags, GbmDevice},
        },
        drm::{
            DrmDevice, DrmDeviceFd, DrmEvent, DrmEventMetadata, DrmEventTime, DrmNode, NodeType,
            compositor::{FrameFlags, PrimaryPlaneElement},
            exporter::gbm::GbmFramebufferExporter,
            output::{DrmOutput, DrmOutputManager, DrmOutputRenderElements},
        },
        egl::{EGLContext, EGLDisplay, context::ContextPriority},
        input::InputEvent,
        libinput::{LibinputInputBackend, LibinputSessionInterface},
        renderer::{
            ImportDma, ImportMemWl,
            gles::GlesRenderer,
            utils::{Buffer, RendererSurfaceStateUserData},
        },
        session::{
            Event as SessionEvent, Session,
            libseat::{LibSeatSession, LibSeatSessionNotifier},
        },
        udev::{UdevBackend, UdevEvent, all_gpus, primary_gpu},
    },
    desktop::layer_map_for_output,
    output::{Mode as WlMode, Output, PhysicalProperties},
    reexports::{
        calloop::{
            Dispatcher, EventLoop, LoopHandle, RegistrationToken,
            timer::{TimeoutAction, Timer},
        },
        drm::{
            Device as _,
            control::{Device as _, Mode as DrmMode, ModeTypeFlags, connector, crtc},
        },
        input::Libinput,
        rustix::fs::OFlags,
        wayland_server::protocol::wl_surface::WlSurface,
    },
    utils::DeviceFd,
    wayland::{
        compositor::SurfaceData,
        dmabuf::{DmabufFeedbackBuilder, DmabufState, get_dmabuf},
        drm_syncobj::{DrmSyncobjState, supports_syncobj_eventfd},
    },
};
use smithay::{
    desktop::utils::OutputPresentationFeedback,
    reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback,
    utils::{Clock, Monotonic},
};
use smithay_drm_extras::drm_scanner::{DrmScanEvent, DrmScanner};

type Allocator = GbmAllocator<DrmDeviceFd>;

/// The mode a display asks for, else the first it offers.
fn preferred_mode(modes: &[DrmMode]) -> Option<DrmMode> {
    modes.iter().find(|mode| mode.mode_type().contains(ModeTypeFlags::PREFERRED)).or(modes.first()).copied()
}
type Exporter = GbmFramebufferExporter<DrmDeviceFd>;
/// Each queued frame carries the presentation feedback and fifo barriers of
/// what it shows, until its page flip.
type OutputManager = DrmOutputManager<Allocator, Exporter, FrameDone, DrmDeviceFd>;
type Surface = DrmOutput<Allocator, Exporter, FrameDone, DrmDeviceFd>;

const COLOR_FORMATS: &[Fourcc] = &[Fourcc::Argb8888, Fourcc::Abgr8888];

/// How long before the next refresh a frame is drawn: time enough to build
/// it and for the GPU to finish it.
const RENDER_BUDGET: Duration = Duration::from_millis(6);

pub struct Udev {
    pub session: LibSeatSession,
    pub renderer: GlesRenderer,
    gpus: Vec<Gpu>,
    render_pending: bool,
    /// Timer for unrequested redraws: a grace frame after a change, or a
    /// scheduled update ([`Tileception::next_due`]). Unset when the screen is
    /// idle and nothing is due; redraws then wait for a request.
    poll: Option<RegistrationToken>,
    /// Tracks whether the screen has been idle, for scheduling grace frames.
    pacing: crate::redraw::Pacing,
    /// Something asked for the frame being made, rather than the poll.
    asked: bool,
    /// Whether the poll timer fired for a scheduled update
    /// ([`Tileception::next_due`]).
    due: bool,
    /// Deadline due after the last frame; a frame rendered once that deadline
    /// is reached (for example, after a page flip) also counts as due.
    next: crate::redraw::Due,
}

impl Udev {
    fn lit_mut(&mut self, node: DrmNode, crtc: crtc::Handle) -> Option<&mut Lit> {
        self.gpus
            .iter_mut()
            .find(|gpu| gpu.node == node)
            .and_then(|gpu| gpu.surfaces.iter_mut().find(|lit| lit.crtc == crtc))
    }
}

struct Gpu {
    node: DrmNode,
    gbm: GbmDevice<DrmDeviceFd>,
    manager: OutputManager,
    scanner: DrmScanner,
    surfaces: Vec<Lit>,
    _drm_token: RegistrationToken,
    /// Secondary GPUs upload completed primary-renderer frames for scanout.
    renderer: Option<GlesRenderer>,
}

/// DRM output operations for queueing frames and handling failures.
/// Tests use this trait to simulate a driver rejecting a page flip.
trait Scanout {
    /// Queues the most recently rendered frame.
    fn queue(&mut self, done: FrameDone) -> Result<(), String>;
    /// Resets buffer ages so the next frame redraws the entire output.
    fn reset_buffer_ages(&mut self);
}

impl Scanout for Surface {
    fn queue(&mut self, done: FrameDone) -> Result<(), String> {
        self.queue_frame(done).map_err(|error| error.to_string())
    }

    fn reset_buffer_ages(&mut self) {
        self.with_compositor(|compositor| compositor.reset_buffer_ages());
    }
}

struct Lit<S = Surface> {
    connector: connector::Handle,
    modes: Vec<smithay::reexports::drm::control::Mode>,
    mode: WlMode,
    enabled: bool,
    crtc: crtc::Handle,
    output: Output,
    drm_output: S,
    frame_pending: bool,
    /// Vblank pacing timer waiting until just before this output's next refresh.
    render_timer: Option<RegistrationToken>,
    /// Client buffers held until scanout completes. See `frame_buffers`.
    in_flight: Vec<Buffer>,
    lock_queued: bool,
    lock_shown: bool,
    /// Frames from the primary renderer, for an output on a secondary GPU.
    mirror: Option<Mirror>,
    /// Frames that changed nothing, waiting for the refresh that shows what
    /// was committed for them.
    unchanged: Vec<Unchanged>,
    /// Feedback of frames that changed nothing, with the vblank counter
    /// each was made at, waiting for the queued frame's flip: what was
    /// committed for them showed if a refresh came before it.
    flipping: Vec<(OutputPresentationFeedback, u32)>,
    /// Timer that sends frame callbacks at the next refresh after an unchanged
    /// frame.
    callbacks: Option<RegistrationToken>,
    /// Retry schedule after a frame fails to render or queue.
    retry: crate::redraw::Retry,
}

/// A frame that changed nothing on screen: its feedback and fifo batch
/// wait until the screen has really refreshed once (its vblank counter
/// passed `after`), unless a newer frame takes that refresh.
struct Unchanged {
    token: u64,
    feedback: Option<OutputPresentationFeedback>,
    fifo: Option<u64>,
    /// The screen's vblank counter when the frame was made.
    after: u32,
}

/// Numbers for frames that changed nothing, unique across screens and the
/// screens that replace them, so a timer finds only its own frame.
static NEXT_UNCHANGED: AtomicU64 = AtomicU64::new(1);

/// How many times a frame that changed nothing looks for its refresh
/// before giving up on it (a screen that stopped refreshing).
const UNCHANGED_TRIES: u32 = 8;

/// The screen's latest vblank: its counter and when it happened
/// (monotonic), asked of the kernel without waiting.
fn latest_vblank(manager: &OutputManager, crtc: crtc::Handle) -> Option<(u32, Duration)> {
    use smithay::reexports::drm::{Device as _, VblankWaitFlags, VblankWaitTarget, control::Device as _};
    let device = manager.device();
    let pipe = device.resource_handles().ok()?.crtcs().iter().position(|handle| *handle == crtc)?;
    let reply = device
        .wait_vblank(VblankWaitTarget::Relative(0), VblankWaitFlags::empty(), u32::try_from(pipe).ok()?, 0)
        .ok()?;
    Some((reply.frame(), reply.time()?))
}

/// When to look whether the screen has refreshed: just after the refresh
/// expected next.
fn unchanged_wait(output: &Output) -> Duration {
    let period = match crate::frame_timing::refresh_of(output) {
        smithay::wayland::presentation::Refresh::Fixed(period) => period,
        _ => Duration::from_millis(16),
    };
    period + Duration::from_millis(1)
}

/// Returns the time until the next refresh given the `latest` monotonic vblank,
/// the monotonic time `now`, and the refresh `period`, or a full `period` if
/// the kernel provides no vblank.
fn until_refresh(latest: Option<(u32, Duration)>, now: Duration, period: Duration) -> Duration {
    let period_ns = period.as_nanos().max(1);
    let left = match latest {
        Some((_, vblank)) => period_ns - now.saturating_sub(vblank).as_nanos() % period_ns,
        None => period_ns,
    };
    Duration::from_nanos(u64::try_from(left).unwrap_or(u64::MAX)).max(Duration::from_millis(1))
}

/// Reports what was committed for a frame that changed nothing as shown at
/// the first refresh after `after`, given the screen's `latest` vblank.
fn present_unchanged(
    mut feedback: OutputPresentationFeedback,
    after: u32,
    (sequence, time): (u32, Duration),
    refresh: smithay::wayland::presentation::Refresh,
) {
    // The first refresh after the frame, should several have passed.
    let later = sequence.wrapping_sub(after).saturating_sub(1);
    let time = match refresh {
        smithay::wayland::presentation::Refresh::Fixed(period) => time.saturating_sub(period * later),
        _ => time,
    };
    // The kernel's answer says not whether the time was measured, and an
    // earlier refresh's is worked out.
    let flags = wp_presentation_feedback::Kind::Vsync;
    feedback.presented::<_, Monotonic>(time, refresh, u64::from(after.wrapping_add(1)), flags);
}

/// The vblank in `latest` when it came after the counter `after`.
fn refreshed_since(latest: Option<(u32, Duration)>, after: u32) -> Option<(u32, Duration)> {
    latest.filter(|(sequence, _)| sequence.wrapping_sub(after) as i32 > 0)
}

impl<S: Scanout> Lit<S> {
    /// Records a render or queue failure and schedules a retry. Logs only the
    /// first consecutive failure as a warning so repeated failures do not flood
    /// the log.
    ///
    /// Smithay updates its scene and buffer state even if the frame never
    /// reaches the display. Without a buffer age reset, an unchanged scene
    /// can produce no damage and leave the old frame on screen. Resetting
    /// buffer ages forces a full redraw without blanking the display.
    fn failed(&mut self, now: Instant, error: &str) {
        self.drm_output.reset_buffer_ages();
        let name = self.output.name();
        if self.retry.failed(now) {
            tracing::warn!("{name}: {error}; trying again");
        } else {
            tracing::debug!("{name}: {error}; trying again");
        }
    }

    /// Queues the rendered frame on a desktop or mirror output. Returns
    /// whether queueing succeeded. On rejection, schedules a retry from
    /// `now` and clears any wait for the page flip.
    fn queue(&mut self, done: FrameDone, locked: bool, now: Instant) -> bool {
        if let Err(error) = self.drm_output.queue(done) {
            self.failed(now, &format!("queue frame: {error}"));
            self.flipped(None);
            return false;
        }
        self.frame_pending = true;
        self.lock_queued = locked;
        if self.retry.succeeded() {
            tracing::info!("{}: drawing again", self.output.name());
        }
        true
    }

    /// Marks the lock state as displayed and clears retries after an empty
    /// pass. The display is already up to date. After a failure,
    /// [`Lit::failed`] resets buffer ages so stale damage history cannot
    /// produce an empty pass.
    fn drew_nothing(&mut self, locked: bool) {
        self.lock_queued = locked;
        self.lock_shown = locked;
        self.retry.clear();
    }

    /// Handles the mirror render result in `changed`. Queues a changed
    /// frame, clears retries after an empty pass, or schedules a retry on
    /// error. Returns whether queueing succeeded.
    fn finish_mirror(&mut self, changed: Result<bool, String>, locked: bool, now: Instant) -> bool {
        match changed {
            Ok(true) => self.queue(FrameDone { feedback: None, fifo: Vec::new() }, locked, now),
            Ok(false) => {
                self.drew_nothing(locked);
                false
            }
            Err(error) => {
                self.failed(now, &error);
                false
            }
        }
    }

    /// A frame is being queued: frames that changed nothing stop waiting
    /// for a refresh of their own. One whose refresh already came by
    /// `latest` (the screen's vblank now) is reported shown; the others
    /// wait for the queued frame's flip ([`Lit::flipped`]). Returns their
    /// fifo batches, to go with that frame, and those waiting.
    fn take_unchanged(
        &mut self,
        latest: Option<(u32, Duration)>,
    ) -> (Vec<u64>, Vec<(OutputPresentationFeedback, u32)>) {
        let refresh = crate::frame_timing::refresh_of(&self.output);
        let mut fifo = Vec::new();
        let mut waiting = Vec::new();
        for unchanged in self.unchanged.drain(..) {
            if let Some(feedback) = unchanged.feedback {
                match refreshed_since(latest, unchanged.after) {
                    Some(vblank) => present_unchanged(feedback, unchanged.after, vblank, refresh),
                    None => waiting.push((feedback, unchanged.after)),
                }
            }
            fifo.extend(unchanged.fifo);
        }
        (fifo, waiting)
    }

    /// The queued frame flipped at `vblank` (counter and time), or is gone
    /// (`None`): feedback waiting for it is reported shown at the refresh
    /// after it was made, when that came before the flip, or discarded.
    fn flipped(&mut self, vblank: Option<(u32, Duration)>) {
        let refresh = crate::frame_timing::refresh_of(&self.output);
        for (mut feedback, after) in self.flipping.drain(..) {
            match vblank.filter(|(sequence, _)| sequence.wrapping_sub(after) as i32 > 1) {
                Some(vblank) => present_unchanged(feedback, after, vblank, refresh),
                None => feedback.discarded(),
            }
        }
    }

    /// The screen goes off, sleeps or wakes, or changes mode, or the session
    /// pauses or resumes: frames waiting for its refresh
    /// give up, their feedback discarded and their fifo batches left to
    /// the watchdog.
    fn drop_unchanged(&mut self) {
        let (_, waiting) = self.take_unchanged(None);
        self.flipping.extend(waiting);
        self.flipped(None);
    }

    fn cancel_render_timer(&mut self, handle: &LoopHandle<'static, Tileception>) {
        if let Some(token) = self.render_timer.take() {
            handle.remove(token);
        }
    }

    /// Forgets the frame this screen waits for, and what was kept for it,
    /// after a pause, sleep, disable or a scanout reset.
    fn retire_frame(&mut self, handle: &LoopHandle<'static, Tileception>) {
        self.cancel_render_timer(handle);
        self.frame_pending = false;
        self.in_flight.clear();
        self.lock_queued = false;
        self.lock_shown = false;
        self.drop_unchanged();
    }
}

impl Lit {
    /// Drops Smithay's queued and stale scanout state, then the frame this
    /// screen waited for: a page flip from before a suspend may never
    /// complete. The screen may blank for a frame.
    fn reset_scanout(&mut self, handle: &LoopHandle<'static, Tileception>, context: &str) {
        self.drm_output.with_compositor(|compositor| {
            if let Err(err) = compositor.clear() {
                tracing::error!("could not clear stale scanout {context}: {err}");
            }
            compositor.reset_buffers();
            if let Err(err) = compositor.reset_state() {
                tracing::error!("could not reset output {context}: {err}");
            }
        });
        self.retire_frame(handle);
    }

    /// The primary renderer's frame, shown on this secondary-GPU output.
    fn mirrored(
        &mut self,
        gbm: &GbmDevice<DrmDeviceFd>,
        primary: &mut GlesRenderer,
        secondary: &mut GlesRenderer,
        scene: &[crate::render::OutputElement],
        size: (i32, i32),
        clear: [f32; 4],
    ) -> Result<crate::render::OutputElement, String> {
        if self.mirror.as_ref().is_none_or(|mirror| mirror.size() != size) {
            self.mirror = Some(Mirror::new(gbm, primary, secondary, size)?);
        }
        let mirror = self.mirror.as_mut().ok_or("no mirror")?;
        let frame = mirror.render(primary, secondary, scene, clear);
        if frame.is_err() {
            // Its buffers may hold half a frame: start afresh next time.
            self.mirror = None;
        }
        frame
    }
}

impl Gpu {
    fn open(
        session: &mut LibSeatSession,
        path: &std::path::Path,
        handle: &LoopHandle<'static, Tileception>,
    ) -> Result<(Self, GlesRenderer, DrmDeviceFd), Box<dyn std::error::Error>> {
        let node = DrmNode::from_path(path)?;
        let node = node.node_with_type(NodeType::Primary).and_then(|result| result.ok()).unwrap_or(node);
        let card = node.dev_path().unwrap_or_else(|| path.to_path_buf());
        let opened = session.open(&card, OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOCTTY | OFlags::NONBLOCK)?;
        let device_fd = DrmDeviceFd::new(DeviceFd::from(opened));
        let (drm, notifier) = DrmDevice::new(device_fd.clone(), true)?;
        let gbm = GbmDevice::new(device_fd.clone())?;
        // SAFETY: Smithay owns this device; no other EGL display manages it.
        #[allow(unsafe_code, reason = "Smithay requires opt-in for native EGL initialization")]
        let egl = unsafe { EGLDisplay::new(gbm.clone())? };
        let context = EGLContext::new_with_priority(&egl, ContextPriority::High)?;
        // SAFETY: This renderer and context stay on the compositor event-loop thread.
        #[allow(unsafe_code, reason = "Smithay requires exclusive EGL context ownership")]
        let renderer = unsafe { GlesRenderer::new(context)? };
        let render_formats = renderer.egl_context().dmabuf_render_formats().clone();
        let allocator = GbmAllocator::new(gbm.clone(), GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT);
        let exporter = GbmFramebufferExporter::new(gbm.clone(), Some(node));
        let manager = DrmOutputManager::new(
            drm,
            allocator,
            exporter,
            Some(gbm.clone()),
            COLOR_FORMATS.iter().copied(),
            render_formats,
        );
        let token = handle.insert_source(notifier, move |event, metadata, state| match event {
            DrmEvent::VBlank(crtc) => state.on_vblank(node, crtc, metadata.take()),
            DrmEvent::Error(error) => tracing::error!("drm {node:?}: {error:?}"),
        })?;
        tracing::info!("opened GPU {}", card.display());
        Ok((
            Self {
                node,
                gbm,
                manager,
                scanner: DrmScanner::new(),
                surfaces: Vec::new(),
                _drm_token: token,
                renderer: None,
            },
            renderer,
            device_fd,
        ))
    }
}

/// How long to wait for the seat before giving up.
const SEAT_WAIT: Duration = Duration::from_secs(10);

/// Waits until the session is active. A display manager may start us before
/// its greeter has let go of the seat (LightDM does), and until then the GPU
/// cannot be taken over.
fn wait_until_active(
    session: &LibSeatSession,
    notifier: LibSeatSessionNotifier,
) -> Result<LibSeatSessionNotifier, Box<dyn std::error::Error>> {
    if session.is_active() {
        return Ok(notifier);
    }
    tracing::info!("waiting for the session to become active");
    // Only the notifier's events update `is_active`, so run it on a loop of
    // its own and hand it back for the main loop afterwards.
    let mut wait = EventLoop::<()>::try_new()?;
    let dispatcher = Dispatcher::new(notifier, |_, _, _| ());
    let token = wait.handle().register_dispatcher(dispatcher.clone())?;
    let deadline = Instant::now() + SEAT_WAIT;
    while !session.is_active() {
        let left = deadline.checked_duration_since(Instant::now()).ok_or("the session did not become active")?;
        wait.dispatch(Some(left), &mut ())?;
    }
    wait.handle().remove(token);
    tracing::info!("session active");
    Ok(dispatcher.into_source_inner())
}

/// The seat, through logind or seatd. Right after `restart`, logind may not
/// have noticed yet that the compositor before let go of it: try again for
/// a few seconds then.
fn open_seat() -> Result<(LibSeatSession, LibSeatSessionNotifier), String> {
    let restarted = std::env::args().any(|argument| argument == crate::RESTARTED);
    let mut tries = if restarted { 30 } else { 1 };
    loop {
        tries -= 1;
        match LibSeatSession::new() {
            Ok(opened) => return Ok(opened),
            Err(err) if tries == 0 => return Err(format!("no seat session: {err}")),
            Err(err) => {
                tracing::debug!("seat not free yet: {err}");
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
    }
}

pub fn init(
    event_loop: &mut EventLoop<'static, Tileception>,
    state: &mut Tileception,
) -> Result<(), Box<dyn std::error::Error>> {
    let (mut session, notifier) = open_seat()?;
    let notifier = wait_until_active(&session, notifier)?;
    let seat = session.seat();

    let gpu_path = primary_gpu(&seat)?.or_else(|| all_gpus(&seat).ok()?.into_iter().next()).ok_or("no GPU found")?;
    let (gpu, mut renderer, device_fd) = Gpu::open(&mut session, &gpu_path, &event_loop.handle())?;
    let primary = gpu.node;
    tracing::info!("using primary renderer on {}", gpu_path.display());
    state.graphics = crate::graphics::Renderer::inspect(&mut renderer, Some(primary.dev_id()));
    state.shm_state.update_formats(renderer.shm_formats());

    // Clients render into dmabufs; announce what the GPU can import.
    let formats = renderer.dmabuf_formats();
    let feedback = DmabufFeedbackBuilder::new(primary.dev_id(), formats).build()?;
    let mut dmabuf_state = DmabufState::new();
    let global = dmabuf_state.create_global_with_default_feedback::<Tileception>(&state.display_handle, &feedback);
    state.dmabuf = Some((dmabuf_state, global));
    state.dmabuf_feedback = Some(feedback);
    state.image_copy.formats = Some(crate::image_copy::CaptureFormats::new(
        primary.dev_id(),
        renderer.egl_context().dmabuf_render_formats().iter().copied(),
    ));

    // Explicit sync, which NVIDIA needs to avoid flicker in GPU clients.
    if supports_syncobj_eventfd(&device_fd) {
        state.syncobj_state = Some(DrmSyncobjState::new::<Tileception>(&state.display_handle, device_fd.clone()));
        tracing::info!("explicit sync enabled");
    }

    let mut gpus = vec![gpu];
    for path in all_gpus(&seat)? {
        if DrmNode::from_path(&path).is_ok_and(|node| node.dev_id() == primary.dev_id()) {
            continue;
        }
        match Gpu::open(&mut session, &path, &event_loop.handle()) {
            Ok((mut gpu, renderer, _)) => {
                gpu.renderer = Some(renderer);
                gpus.push(gpu);
            }
            Err(error) => tracing::warn!("could not open secondary GPU {}: {error}", path.display()),
        }
    }
    state.udev = Some(Box::new(Udev {
        session: session.clone(),
        renderer,
        gpus,
        render_pending: false,
        poll: None,
        pacing: Default::default(),
        asked: false,
        due: false,
        next: crate::redraw::Due::Never,
    }));

    // Input.
    let mut libinput = Libinput::new_with_udev::<LibinputSessionInterface<LibSeatSession>>(session.clone().into());
    libinput.udev_assign_seat(&seat).map_err(|_| "libinput could not take the seat")?;
    let input = LibinputInputBackend::new(libinput.clone());
    event_loop.handle().insert_source(input, |event, _, state| {
        match &event {
            InputEvent::DeviceAdded { device } => {
                tracing::info!("input device: {}", device.name());
                state.touchpad_added(device.clone());
                state.keyboard_added(device.clone());
            }
            InputEvent::DeviceRemoved { device } => {
                state.touchpad_removed(device);
                state.keyboards.retain(|candidate| candidate != device);
            }
            _ => {}
        }
        state.process_input_event(event);
    })?;

    // VT switches pause and resume the session.
    event_loop.handle().insert_source(notifier, move |event, _, state| match event {
        SessionEvent::PauseSession => {
            tracing::info!("session paused");
            libinput.suspend();
            if let Some(udev) = state.udev.as_mut() {
                if let Some(poll) = udev.poll.take() {
                    state.loop_handle.remove(poll);
                }
                for gpu in &mut udev.gpus {
                    gpu.manager.pause();
                    for lit in &mut gpu.surfaces {
                        lit.retire_frame(&state.loop_handle);
                    }
                }
                udev.render_pending = false;
            }
        }
        SessionEvent::ActivateSession => {
            tracing::info!("session resumed");
            if libinput.resume().is_err() {
                tracing::error!("libinput could not resume");
            }
            if let Some(udev) = state.udev.as_mut() {
                if let Some(poll) = udev.poll.take() {
                    state.loop_handle.remove(poll);
                }
                for gpu in &mut udev.gpus {
                    if let Err(err) = gpu.manager.activate(false) {
                        tracing::error!("drm could not resume: {err}");
                    }
                    for lit in &mut gpu.surfaces {
                        lit.reset_scanout(&state.loop_handle, "after resume");
                    }
                }
            }
            state.idle_activity();
            state.discover_gpus();
            state.scan_connectors();
            state.schedule_render();
        }
    })?;

    // Monitors coming and going.
    let udev_backend = UdevBackend::new(&seat)?;
    event_loop.handle().insert_source(udev_backend, |event, _, state| match event {
        UdevEvent::Changed { .. } => state.scan_connectors(),
        UdevEvent::Added { device_id, path } => state.add_gpu(device_id, &path),
        UdevEvent::Removed { device_id } => state.remove_gpu(device_id),
    })?;

    state.scan_connectors();
    Ok(())
}

impl Tileception {
    fn add_gpu(&mut self, device_id: libc::dev_t, path: &std::path::Path) {
        self.add_gpu_only(device_id, path);
        self.scan_connectors();
    }

    fn add_gpu_only(&mut self, device_id: libc::dev_t, path: &std::path::Path) {
        let Some(mut udev) = self.udev.take() else { return };
        if udev.session.is_active() && !udev.gpus.iter().any(|gpu| gpu.node.dev_id() == device_id) {
            match Gpu::open(&mut udev.session, path, &self.loop_handle) {
                Ok((mut gpu, renderer, _)) => {
                    gpu.renderer = Some(renderer);
                    udev.gpus.push(gpu);
                }
                Err(error) => tracing::warn!("could not open GPU {}: {error}", path.display()),
            }
        }
        self.udev = Some(udev);
    }

    fn discover_gpus(&mut self) {
        let Some(udev) = &self.udev else { return };
        let paths = match all_gpus(udev.session.seat()) {
            Ok(paths) => paths,
            Err(error) => {
                tracing::warn!("GPU discovery failed: {error}");
                return;
            }
        };
        for path in paths {
            if let Ok(node) = DrmNode::from_path(&path) {
                self.add_gpu_only(node.dev_id(), &path);
            }
        }
    }

    /// Recovers DRM state after waking from suspend. Unlike a VT switch,
    /// suspend often skips libseat's `ActivateSession`, and a page flip from
    /// before it may never complete, so every screen drops its scanout state
    /// and draws afresh. Displays docked or undocked meanwhile are scanned.
    pub fn wake_udev(&mut self) {
        let Some(udev) = self.udev.as_mut() else { return };
        if !udev.session.is_active() {
            return;
        }
        if let Some(poll) = udev.poll.take() {
            self.loop_handle.remove(poll);
        }
        for gpu in &mut udev.gpus {
            for lit in &mut gpu.surfaces {
                lit.reset_scanout(&self.loop_handle, "after wake");
            }
        }
        self.scan_connectors();
        self.schedule_render();
    }

    fn remove_gpu(&mut self, device_id: libc::dev_t) {
        self.cancel_output_preview();
        let Some(mut udev) = self.udev.take() else { return };
        let mut ending = false;
        if let Some(index) = udev.gpus.iter().position(|gpu| gpu.node.dev_id() == device_id) {
            let gpu = udev.gpus.remove(index);
            for mut lit in gpu.surfaces {
                lit.cancel_render_timer(&self.loop_handle);
                lit.drop_unchanged();
                self.remove_output(&lit.output);
                self.forget_connected_output(&lit.output);
            }
            self.loop_handle.remove(gpu._drm_token);
            if index == 0 {
                tracing::error!("primary rendering GPU removed; ending the session");
                self.loop_signal.stop();
                ending = true;
            }
        }
        self.udev = Some(udev);
        // Settled as for an unplugged screen: one that mirrored a screen on
        // the removed GPU gets a desktop of its own again.
        if !ending && let Err(error) = self.configure_outputs() {
            tracing::error!("output configuration rejected; retaining connected displays: {error}");
        }
        self.schedule_render();
    }

    pub fn set_output_sleep(&mut self, asleep: bool) -> bool {
        let Some(udev) = self.udev.as_mut() else { return self.headless.is_some() };
        if !udev.session.is_active() {
            return false;
        }
        if udev.gpus.iter().all(|gpu| gpu.surfaces.is_empty()) {
            return false;
        }
        let mut success = true;
        for lit in udev.gpus.iter_mut().flat_map(|gpu| &mut gpu.surfaces) {
            if !lit.enabled {
                continue;
            }
            let cleared = if asleep {
                match lit.drm_output.with_compositor(|compositor| compositor.clear()) {
                    Ok(()) => true,
                    Err(error) => {
                        tracing::warn!("could not power down {}: {error}", lit.output.name());
                        success = false;
                        false
                    }
                }
            } else {
                lit.drm_output.reset_buffers();
                true
            };
            if cleared {
                // The flip that frame waited for may never come, and a refresh
                // after waking shows nothing from before.
                lit.retire_frame(&self.loop_handle);
            }
        }
        success
    }

    fn scan_connectors(&mut self) {
        // Scanning without DRM master updates DrmScanner's cache while
        // `initialize_output` fails, leaving newly attached displays dark
        // when the session resumes.
        if !self.udev.as_ref().is_some_and(|udev| udev.session.is_active()) {
            return;
        }
        // Revert any active display preview while `self.udev` is still
        // installed so `configure_drm_output` restores KMS mode/enable state.
        self.cancel_output_preview();
        let Some(mut udev) = self.udev.take() else { return };
        for gpu in &mut udev.gpus {
            let events = match gpu.scanner.scan_connectors(gpu.manager.device()) {
                Ok(events) => events.into_iter().collect::<Vec<_>>(),
                Err(err) => {
                    tracing::warn!("connector scan failed: {err}");
                    Vec::new()
                }
            };
            for event in events {
                match event {
                    DrmScanEvent::Connected { connector, crtc: Some(crtc) } => {
                        if !gpu.surfaces.iter().any(|lit| lit.crtc == crtc) {
                            let renderer = gpu.renderer.as_mut().unwrap_or(&mut udev.renderer);
                            self.light(&mut gpu.manager, renderer, &mut gpu.surfaces, connector, crtc);
                        }
                    }
                    DrmScanEvent::Disconnected { crtc: Some(crtc), .. } => {
                        if let Some(index) = gpu.surfaces.iter().position(|lit| lit.crtc == crtc) {
                            let mut lit = gpu.surfaces.remove(index);
                            lit.cancel_render_timer(&self.loop_handle);
                            lit.drop_unchanged();
                            self.remove_output(&lit.output);
                            self.forget_connected_output(&lit.output);
                        }
                    }
                    _ => {}
                }
            }
        }
        // A display that stays connected can change what it offers, as a
        // virtual machine's screen does when its window is resized. Keeping
        // its modes current lets configure_outputs follow the new preferred
        // mode when none is configured.
        for gpu in &mut udev.gpus {
            for lit in &mut gpu.surfaces {
                let Ok(info) = gpu.manager.device().get_connector(lit.connector, false) else { continue };
                if info.state() != connector::State::Connected || info.modes() == lit.modes.as_slice() {
                    continue;
                }
                let Some(preferred) = preferred_mode(info.modes()) else { continue };
                for mode in &lit.modes {
                    lit.output.delete_mode(WlMode::from(*mode));
                }
                for mode in info.modes() {
                    lit.output.add_mode(WlMode::from(*mode));
                }
                lit.output.set_preferred(WlMode::from(preferred));
                lit.modes = info.modes().to_vec();
                let size = WlMode::from(preferred).size;
                tracing::info!("{} now prefers {}x{}", lit.output.name(), size.w, size.h);
            }
        }
        self.udev = Some(udev);
        if let Err(error) = self.configure_outputs() {
            tracing::error!("output configuration rejected; retaining connected displays: {error}");
        }
        self.schedule_render();
    }

    fn light(
        &mut self,
        manager: &mut OutputManager,
        renderer: &mut GlesRenderer,
        surfaces: &mut Vec<Lit>,
        connector: connector::Info,
        crtc: crtc::Handle,
    ) {
        let name = format!("{}-{}", connector.interface().as_str(), connector.interface_id());
        let Some(mode) = preferred_mode(connector.modes()) else {
            return;
        };
        let wl_mode = WlMode::from(mode);
        let (width_mm, height_mm) = connector.size().unwrap_or((0, 0));
        let identity = crate::edid::for_connector(manager.device(), connector.handle());
        let output = Output::new(
            name.clone(),
            PhysicalProperties {
                size: (width_mm as i32, height_mm as i32).into(),
                subpixel: connector.subpixel().into(),
                make: identity.as_ref().map_or_else(|| "Unknown".into(), |identity| identity.make.clone()),
                model: identity.as_ref().map_or_else(|| "Unknown".into(), |identity| identity.model.clone()),
            },
        );
        if let Some(identity) = &identity {
            tracing::info!("{name}: monitor {:?}", identity.key());
        }
        crate::edid::remember(&output, identity.as_ref());
        output.set_preferred(wl_mode);
        for mode in connector.modes() {
            output.add_mode(WlMode::from(*mode));
        }
        output.change_current_state(Some(wl_mode), None, None, Some((0, 0).into()));

        let mut planes = match manager.device().planes(&crtc) {
            Ok(planes) => planes,
            Err(err) => {
                tracing::warn!("no planes for {name}: {err}");
                return;
            }
        };
        // Overlay planes misbehave on NVIDIA.
        let nvidia = manager
            .device()
            .get_driver()
            .map(|driver| driver.name().to_string_lossy().to_lowercase().contains("nvidia"))
            .unwrap_or(false);
        if nvidia {
            planes.overlay.clear();
        }

        let drm_output = match manager.initialize_output::<_, crate::render::OutputElement>(
            crtc,
            mode,
            &[connector.handle()],
            // Render elements are made in physical pixels, so the
            // compositor works at scale 1 whatever the output's scale.
            smithay::output::OutputModeSource::Static {
                size: wl_mode.size,
                scale: 1.0.into(),
                transform: smithay::utils::Transform::Normal,
            },
            Some(planes),
            renderer,
            &DrmOutputRenderElements::default(),
        ) {
            Ok(initialized) => initialized,
            Err(err) => {
                tracing::error!("could not light {name}: {err}");
                return;
            }
        };
        let size = wl_mode.size;
        tracing::info!("lit {name} at {}x{}@{:.2}", size.w, size.h, wl_mode.refresh as f64 / 1000.0);
        self.connect_output(output.clone());
        surfaces.push(Lit {
            connector: connector.handle(),
            modes: connector.modes().to_vec(),
            mode: wl_mode,
            enabled: true,
            crtc,
            output,
            drm_output,
            frame_pending: false,
            render_timer: None,
            in_flight: Vec::new(),
            lock_queued: false,
            lock_shown: false,
            mirror: None,
            unchanged: Vec::new(),
            flipping: Vec::new(),
            callbacks: None,
            retry: Default::default(),
        });
    }

    /// Changes the KMS mode as well as Smithay's rendering transform. Disabled
    /// connectors retain their surface and mode list for later re-enabling.
    pub fn configure_drm_output(
        &mut self,
        output: &Output,
        mode: WlMode,
        transform: smithay::utils::Transform,
        enabled: bool,
    ) -> Result<(), String> {
        let Some(udev) = self.udev.as_mut() else { return Ok(()) };
        for gpu in &mut udev.gpus {
            let Some(lit) = gpu.surfaces.iter_mut().find(|lit| &lit.output == output) else { continue };
            if !enabled {
                lit.drm_output
                    .with_compositor(|compositor| compositor.clear())
                    .map_err(|error| format!("could not disable {}: {error}", output.name()))?;
                lit.enabled = false;
                // Their fifo batches go with the watchdog.
                lit.retire_frame(&self.loop_handle);
                return Ok(());
            }
            let drm_mode = lit
                .modes
                .iter()
                .find(|candidate| WlMode::from(**candidate) == mode)
                .copied()
                .ok_or_else(|| format!("{} does not support the requested mode", output.name()))?;
            let mode_changed = lit.mode != mode;
            if mode_changed {
                let renderer = gpu.renderer.as_mut().unwrap_or(&mut udev.renderer);
                lit.drm_output
                    .use_mode::<_, crate::render::OutputElement>(
                        drm_mode,
                        renderer,
                        &DrmOutputRenderElements::default(),
                    )
                    .map_err(|error| format!("could not set mode on {}: {error}", output.name()))?;
                lit.mode = mode;
                // Frames waiting for a refresh of the old mode give up.
                lit.drop_unchanged();
            }
            lit.drm_output.with_compositor(|compositor| {
                compositor.set_output_mode_source(smithay::output::OutputModeSource::Static {
                    size: mode.size,
                    scale: 1.0.into(),
                    transform,
                })
            });
            if !lit.enabled || mode_changed || output.current_transform() != transform {
                // An enabled screen keeps waiting for a page flip in flight:
                // the kernel delivers its event whatever `use_mode` does. When
                // the mode fails its test, Smithay lowers bandwidth by
                // committing frames that ask for no event of their own and
                // forget the pending frame; the flip's event still arrives,
                // and `frame_submitted` then simply has nothing to report.
                lit.drm_output.reset_buffers();
                if !lit.enabled {
                    lit.retire_frame(&self.loop_handle);
                } else {
                    lit.cancel_render_timer(&self.loop_handle);
                    lit.lock_queued = false;
                    lit.lock_shown = false;
                    lit.drop_unchanged();
                }
                lit.mirror = None;
                // The new mode may succeed where the old one failed.
                lit.retry = Default::default();
            }
            lit.enabled = true;
            return Ok(());
        }
        Err(format!("{} is no longer connected to DRM", output.name()))
    }

    /// Asks for a frame soon, unless one is already on its way.
    pub fn schedule_render(&mut self) {
        self.render_asked = true;
        if let Some(udev) = self.udev.as_mut() {
            udev.asked = true;
        }
        self.request_render();
    }

    fn request_render(&mut self) {
        let Some(udev) = self.udev.as_mut() else { return };
        if udev.render_pending
            || udev
                .gpus
                .iter()
                .flat_map(|gpu| &gpu.surfaces)
                .all(|lit| !lit.enabled || lit.frame_pending || lit.render_timer.is_some())
        {
            return;
        }
        udev.render_pending = true;
        self.loop_handle.insert_idle(|state| state.render_udev());
    }

    /// The dmabufs of every surface on screen. Smithay signals a buffer's
    /// explicit-sync release point from the CPU as soon as nothing refers to
    /// it, which can be while the GPU still draws a queued frame from it. A
    /// client that reuses the buffer then draws into what is being composited:
    /// Chromium on NVIDIA showed black patches. Holding the buffers until the
    /// frame is on screen closes that gap, since KMS flips only once the
    /// frame's GPU work is done.
    fn frame_buffers(&self, output: &Output) -> Vec<Buffer> {
        let mut buffers = Vec::new();
        let mut hold = |_: &WlSurface, data: &SurfaceData| {
            if let Some(state) = data.data_map.get::<RendererSurfaceStateUserData>()
                && let Ok(state) = state.lock()
                && let Some(buffer) = state.buffer()
                && get_dmabuf(buffer).is_ok()
            {
                buffers.push(buffer.clone());
            }
        };
        for (_, window) in self.windows.iter().filter(|(window_id, _)| self.screen_shows(**window_id)) {
            window.with_surfaces(&mut hold);
        }
        for layer in layer_map_for_output(output).layers() {
            layer.with_surfaces(&mut hold);
        }
        self.with_dashboard_surfaces(&mut hold);
        buffers
    }

    fn on_vblank(&mut self, node: DrmNode, crtc: crtc::Handle, metadata: Option<DrmEventMetadata>) {
        let Some(udev) = self.udev.as_mut() else { return };
        let Some(lit) = udev.lit_mut(node, crtc) else { return };
        if !lit.frame_pending {
            // Still retire any pending flip inside Smithay so `queue_frame`
            // never stalls behind an already-completed flip.
            let fifo = match lit.drm_output.frame_submitted() {
                Ok(Some(done)) => {
                    if let Some(mut feedback) = done.feedback {
                        feedback.discarded();
                    }
                    done.fifo
                }
                Ok(None) | Err(_) => Vec::new(),
            };
            for frame in fifo {
                self.release_fifo_frame(frame);
            }
            return;
        }
        lit.frame_pending = false;
        // The flip waited for the frame's GPU work, so clients may have
        // these buffers back.
        lit.in_flight.clear();
        lit.lock_shown = lit.lock_queued;
        let flip = match metadata {
            Some(DrmEventMetadata { time: DrmEventTime::Monotonic(time), sequence }) => Some((sequence, time)),
            _ => None,
        };
        lit.flipped(flip);
        let fifo = match lit.drm_output.frame_submitted() {
            Ok(Some(done)) => {
                if let Some(mut feedback) = done.feedback {
                    let refresh = crate::frame_timing::refresh_of(&lit.output);
                    match metadata {
                        Some(DrmEventMetadata { time: DrmEventTime::Monotonic(time), sequence }) => {
                            let flags = wp_presentation_feedback::Kind::Vsync
                                | wp_presentation_feedback::Kind::HwClock
                                | wp_presentation_feedback::Kind::HwCompletion;
                            feedback.presented::<_, Monotonic>(time, refresh, u64::from(sequence), flags);
                        }
                        _ => crate::frame_timing::presented_now(feedback, refresh),
                    }
                }
                done.fifo
            }
            Ok(None) => Vec::new(),
            Err(err) => {
                tracing::warn!("frame submit: {err}");
                Vec::new()
            }
        };
        // The sleep inhibitor must cover every output, not just the first
        // monitor whose page flip completes.
        let refresh = lit.output.current_mode().map_or(60_000, |mode| mode.refresh);
        let locked_everywhere =
            udev.gpus.iter().flat_map(|gpu| &gpu.surfaces).filter(|lit| lit.enabled).all(|lit| lit.lock_shown);
        if locked_everywhere {
            self.sleep_frame_shown();
        }
        // The next frame for this output is drawn just before it is due rather
        // than right away, so what clients commit in the meantime still makes
        // it, without stalling other outputs' refresh cadence. The timer is
        // set before fifo programs are let go, so their commits wait for it.
        let mut fallback_render = false;
        if let Some(udev) = self.udev.as_mut()
            && let Some(lit) = udev.lit_mut(node, crtc)
            && lit.enabled
        {
            lit.cancel_render_timer(&self.loop_handle);
            let period = Duration::from_secs_f64(1000.0 / f64::from(refresh.max(1_000)));
            match self.loop_handle.insert_source(
                Timer::from_duration(period.saturating_sub(RENDER_BUDGET)),
                move |_, _, state| {
                    if let Some(udev) = state.udev.as_mut()
                        && let Some(lit) = udev.lit_mut(node, crtc)
                    {
                        lit.render_timer = None;
                    }
                    state.request_render();
                    TimeoutAction::Drop
                },
            ) {
                Ok(token) => lit.render_timer = Some(token),
                Err(_) => fallback_render = true,
            }
        }
        if fallback_render {
            self.request_render();
        }
        for frame in fifo {
            self.release_fifo_frame(frame);
        }
    }

    /// Looks whether the screen has refreshed since a frame that changed
    /// nothing was made: if so, what was committed for it showed at the
    /// first refresh after, reported with that refresh's counter and time;
    /// if not yet, it looks again a refresh later. It is discarded when the
    /// screen stopped showing frames, a newer frame took the refresh (it is
    /// gone then), or no refresh came after [`UNCHANGED_TRIES`] looks.
    fn resolve_unchanged(&mut self, node: DrmNode, crtc: crtc::Handle, token: u64, tries: u32) {
        let Some(udev) = self.udev.as_mut() else { return };
        let showing = udev.session.is_active() && !self.idle.off;
        let Some(gpu) = udev.gpus.iter_mut().find(|gpu| gpu.node == node) else { return };
        let latest = latest_vblank(&gpu.manager, crtc);
        let Some(lit) = gpu.surfaces.iter_mut().find(|lit| lit.crtc == crtc) else { return };
        let Some(index) = lit.unchanged.iter().position(|unchanged| unchanged.token == token) else { return };
        let after = lit.unchanged[index].after;
        let refreshed = refreshed_since(latest, after);
        if refreshed.is_none() && showing && lit.enabled && tries < UNCHANGED_TRIES {
            let wait = unchanged_wait(&lit.output);
            let retry = self.loop_handle.insert_source(Timer::from_duration(wait), move |_, _, state| {
                state.resolve_unchanged(node, crtc, token, tries + 1);
                TimeoutAction::Drop
            });
            if retry.is_ok() {
                return;
            }
        }
        let unchanged = lit.unchanged.remove(index);
        let refresh = crate::frame_timing::refresh_of(&lit.output);
        if let Some(mut feedback) = unchanged.feedback {
            match refreshed.filter(|_| showing && lit.enabled) {
                Some(vblank) => present_unchanged(feedback, after, vblank, refresh),
                None => feedback.discarded(),
            }
        }
        if let Some(frame) = unchanged.fifo {
            self.release_fifo_frame(frame);
        }
    }

    fn render_udev(&mut self) {
        let Some(mut udev) = self.udev.take() else { return };
        udev.render_pending = false;
        if let Some(poll) = udev.poll.take() {
            self.loop_handle.remove(poll);
        }
        if !udev.session.is_active() || self.idle.off {
            self.udev = Some(udev);
            // No frame is coming to let them through.
            self.release_all_fifo();
            return;
        }
        let now = self.now();
        // Updates due from this point on, including changes arriving while this
        // frame renders, are drawn on the next frame.
        let drawn_at = Instant::now();
        // The duck moves on before drawing, so a frame drawn for its next
        // step shows that step.
        self.update_duck();
        let mut queued = false;
        // The screens that queued a frame, for the log.
        let mut changed: Vec<String> = Vec::new();
        // Fifo barriers of frames that will not flip, let go at the end.
        let mut release_now = Vec::new();
        let mut gpus = std::mem::take(&mut udev.gpus);
        let Some(gbm) = gpus.first().map(|primary| primary.gbm.clone()) else {
            self.udev = Some(udev);
            return;
        };
        self.process_streams(&mut udev.renderer);
        self.process_window_copies(&mut udev.renderer);
        // Screens with a desktop first, then the mirrors, which show what
        // their sources just drew.
        for mirrors in [false, true] {
            for gpu in &mut gpus {
                for lit in &mut gpu.surfaces {
                    if !lit.enabled
                        || lit.frame_pending
                        || lit.render_timer.is_some()
                        // A failed screen is retried when its retry is due, not
                        // whenever another screen draws.
                        || lit.retry.waiting(drawn_at)
                        || self.mirror_source(&lit.output).is_some() != mirrors
                    {
                        continue;
                    }
                    if mirrors {
                        queued |= self.render_mirror(lit, &gbm, &mut udev.renderer, gpu.renderer.as_mut(), drawn_at);
                        continue;
                    }
                    let output = lit.output.clone();
                    let secondary = gpu.renderer.is_some();
                    let node = gpu.node;
                    self.with_output(&output, |state| {
                        state.update_bar();
                        state.process_special_captures(&mut udev.renderer);
                        let clear = state.clear_colour();
                        let scene = state.frame_elements(&mut udev.renderer, now);
                        state.process_captures(&mut udev.renderer, Some(&scene));
                        state.draw_for_mirrors(&mut udev.renderer, &scene);
                        let renderer = gpu.renderer.as_mut().unwrap_or(&mut udev.renderer);
                        let mut elements =
                            if state.is_active_output() { state.drawn_pointer(renderer) } else { Vec::new() };
                        let elements = if let Some(secondary) = gpu.renderer.as_mut() {
                            let size = state.output_pixels();
                            // The pointer is drawn by the secondary GPU itself, so
                            // moving it needs nothing new from the primary.
                            lit.mirrored(&gbm, &mut udev.renderer, secondary, &scene, size, clear).map(|frame| {
                                elements.push(frame);
                                elements
                            })
                        } else {
                            elements.extend(scene);
                            Ok(elements)
                        };
                        let renderer = gpu.renderer.as_mut().unwrap_or(&mut udev.renderer);
                        let mut unchanged = false;
                        let rendered = match &elements {
                            Ok(elements) => lit
                                .drm_output
                                .render_frame(renderer, elements, clear, FrameFlags::DEFAULT)
                                .map_err(|error| format!("render: {error:?}")),
                            Err(error) => Err(format!("secondary GPU frame: {error}")),
                        };
                        match rendered {
                            Ok(result) if !result.is_empty => {
                                // A picture made on the primary GPU holds the
                                // surfaces its own pass drew.
                                let states = if secondary {
                                    lit.mirror.as_ref().map(|mirror| mirror.states())
                                } else {
                                    Some(&result.states)
                                };
                                let feedback = state.presentation_feedback(states);
                                let batch = state.take_fifo_barriers();
                                let mut fifo: Vec<u64> = state.fifo_in_flight(batch).into_iter().collect();
                                // If KMS cannot wait on the render fence, finish GPU work
                                // before scanout rather than displaying an unfinished frame.
                                let unfinished = match &result.primary_element {
                                    PrimaryPlaneElement::Swapchain(element) if result.needs_sync() => {
                                        element.sync.wait().err().map(|err| format!("render sync: {err:?}"))
                                    }
                                    _ => None,
                                };
                                // Looked at once that wait is over, as the
                                // screen may have refreshed during it.
                                let latest =
                                    if lit.unchanged.is_empty() { None } else { latest_vblank(&gpu.manager, lit.crtc) };
                                let (unchanged_fifo, waiting) = lit.take_unchanged(latest);
                                fifo.extend(unchanged_fifo);
                                lit.flipping.extend(waiting);
                                let done = FrameDone { feedback, fifo: fifo.clone() };
                                if let Some(error) = unfinished {
                                    lit.failed(drawn_at, &error);
                                    lit.flipped(None);
                                    release_now.extend(fifo);
                                } else if lit.queue(done, state.is_locked(), drawn_at) {
                                    queued = true;
                                    changed.push(lit.output.name());
                                    lit.in_flight = state.frame_buffers(&lit.output);
                                } else {
                                    release_now.extend(fifo);
                                }
                            }
                            Ok(result) => {
                                unchanged = true;
                                lit.drew_nothing(state.is_locked());
                                let states = if secondary {
                                    lit.mirror.as_ref().map(|mirror| mirror.states())
                                } else {
                                    Some(&result.states)
                                };
                                let feedback = state.presentation_feedback(states);
                                let batch = state.take_fifo_barriers();
                                let fifo = state.fifo_in_flight(batch);
                                if feedback.is_some() || fifo.is_some() {
                                    match latest_vblank(&gpu.manager, lit.crtc) {
                                        None => {
                                            // The kernel cannot say when the screen
                                            // refreshes: shown as of now.
                                            if let Some(feedback) = feedback {
                                                let refresh = crate::frame_timing::refresh_of(&lit.output);
                                                crate::frame_timing::presented_now(feedback, refresh);
                                            }
                                            release_now.extend(fifo);
                                        }
                                        Some((after, _)) => {
                                            let token = NEXT_UNCHANGED.fetch_add(1, Ordering::Relaxed);
                                            lit.unchanged.push(Unchanged { token, feedback, fifo, after });
                                            let crtc = lit.crtc;
                                            let timer = Timer::from_duration(unchanged_wait(&lit.output));
                                            let registered =
                                                state.loop_handle.insert_source(timer, move |_, _, state| {
                                                    state.resolve_unchanged(node, crtc, token, 0);
                                                    TimeoutAction::Drop
                                                });
                                            if let Err(error) = registered {
                                                tracing::warn!("presentation timer: {error}");
                                            }
                                        }
                                    }
                                }
                            }
                            Err(error) => {
                                lit.failed(drawn_at, &error);
                                let batch = state.take_fifo_barriers();
                                release_now.extend(state.fifo_in_flight(batch));
                            }
                        }
                        if unchanged {
                            // Programs that committed without changes redraw at
                            // the screen's refresh rate instead of immediately
                            // in a loop.
                            if lit.callbacks.is_none() {
                                let now = Duration::from(Clock::<Monotonic>::new().now());
                                let period = match crate::frame_timing::refresh_of(&lit.output) {
                                    smithay::wayland::presentation::Refresh::Fixed(period) => period,
                                    _ => Duration::from_millis(16),
                                };
                                let wait = until_refresh(latest_vblank(&gpu.manager, lit.crtc), now, period);
                                let crtc = lit.crtc;
                                lit.callbacks = state
                                    .loop_handle
                                    .insert_source(Timer::from_duration(wait), move |_, _, state| {
                                        state.send_paced_callbacks(node, crtc);
                                        TimeoutAction::Drop
                                    })
                                    .inspect_err(|error| tracing::warn!("frame callback timer: {error}"))
                                    .ok();
                                if lit.callbacks.is_none() {
                                    state.send_frame_callbacks(&lit.output);
                                }
                            }
                        } else {
                            if let Some(token) = lit.callbacks.take() {
                                state.loop_handle.remove(token);
                            }
                            state.send_frame_callbacks(&lit.output);
                        }
                    });
                }
            }
        }
        udev.gpus = gpus;
        let asked = std::mem::take(&mut udev.asked);
        // The duck's steps are scheduled by `duck_due` rather than polled every
        // frame; like other due updates, they do not start grace frames.
        let due = std::mem::take(&mut udev.due) | self.take_duck_changed() | udev.next.reached(Instant::now());
        if queued && !asked && !due && udev.pacing.still() {
            tracing::warn!(
                screens = changed.join(", "),
                "a still screen changed without a requested or due redraw: call schedule_render when it changes, \
                 or report when it is due in next_due"
            );
        }
        udev.pacing.passed(queued, asked, due);
        let all_locked_shown = self.is_locked()
            && udev.gpus.iter().flat_map(|gpu| &gpu.surfaces).filter(|lit| lit.enabled).all(|lit| lit.lock_shown);
        self.udev = Some(udev);
        // Let go once the renderer is back, so the commits they free are
        // drawn in the next frame.
        for frame in release_now {
            self.release_fifo_frame(frame);
        }
        self.sleep_frame_queued(queued || !all_locked_shown);
        self.after_frame();
        // Arm polling after post-frame housekeeping, which may have started an
        // update.
        self.arm_poll(drawn_at);
    }

    /// Sends a screen's frame callbacks at its refresh after an unchanged
    /// frame.
    fn send_paced_callbacks(&mut self, node: DrmNode, crtc: crtc::Handle) {
        let Some(udev) = self.udev.as_mut() else { return };
        let showing = udev.session.is_active() && !self.idle.off;
        let Some(lit) = udev.lit_mut(node, crtc) else { return };
        lit.callbacks = None;
        if !lit.enabled || !showing {
            return;
        }
        let output = lit.output.clone();
        self.with_output(&output, |state| state.send_frame_callbacks(&output));
        let _ = self.display_handle.flush_clients();
    }

    /// Schedules an unrequested render pass for a grace frame after a change,
    /// or when drawn content is due to update after `drawn_at`. Screens waiting
    /// for a page flip redraw after the flip anyway.
    fn arm_poll(&mut self, drawn_at: Instant) {
        let due = self.next_due(drawn_at);
        let now = Instant::now();
        let Some(udev) = self.udev.as_mut() else { return };
        // Retry a failed screen even when the display is idle.
        let due = udev
            .gpus
            .iter()
            .flat_map(|gpu| &gpu.surfaces)
            .filter(|lit| lit.enabled)
            .fold(due, |due, lit| due.min(lit.retry.due()));
        udev.next = due;
        let waiting = udev
            .gpus
            .iter()
            .flat_map(|gpu| &gpu.surfaces)
            .any(|lit| lit.enabled && !lit.frame_pending && lit.render_timer.is_none());
        if udev.poll.is_some() || !waiting {
            return;
        }
        let Some((wait, due)) = udev.pacing.next(due, now) else { return };
        udev.poll = self
            .loop_handle
            .insert_source(Timer::from_duration(wait), move |_, _, state| {
                if let Some(udev) = state.udev.as_mut() {
                    udev.poll = None;
                    udev.due = due;
                }
                state.request_render();
                TimeoutAction::Drop
            })
            .ok();
    }

    /// Draws a mirroring screen with its source's last frame, scaled to fit.
    /// Programs are paced by the source's frames, so it reports no presentation
    /// feedback and sends no frame callbacks. Returns whether a frame was
    /// queued; on a render or queue failure, records a retry at `now`.
    fn render_mirror(
        &mut self,
        lit: &mut Lit,
        gbm: &GbmDevice<DrmDeviceFd>,
        primary: &mut GlesRenderer,
        secondary: Option<&mut GlesRenderer>,
        now: Instant,
    ) -> bool {
        let black = [0.0, 0.0, 0.0, 1.0];
        let scene = self.mirror_elements(&lit.output);
        self.process_mirror_captures(primary, &lit.output, &scene);
        let (elements, renderer) = match secondary {
            Some(secondary) => {
                let size = lit.output.current_transform().transform_size(lit.mode.size);
                match lit.mirrored(gbm, primary, secondary, &scene, (size.w, size.h), black) {
                    Ok(frame) => (vec![frame], secondary),
                    Err(error) => {
                        lit.failed(now, &format!("secondary GPU frame: {error}"));
                        return false;
                    }
                }
            }
            None => (scene, primary),
        };
        let changed = match lit.drm_output.render_frame(renderer, &elements, black, FrameFlags::DEFAULT) {
            Ok(result) => match &result.primary_element {
                PrimaryPlaneElement::Swapchain(element) if !result.is_empty && result.needs_sync() => {
                    element.sync.wait().map(|()| true).map_err(|error| format!("render sync: {error:?}"))
                }
                _ => Ok(!result.is_empty),
            },
            Err(error) => Err(format!("render: {error:?}")),
        };
        lit.finish_mirror(changed, self.is_locked(), now)
    }

    /// Opens a device for a VT switch, from the keyboard shortcut.
    pub fn change_vt(&mut self, vt_number: i32) {
        if let Some(udev) = self.udev.as_mut()
            && let Err(err) = udev.session.change_vt(vt_number)
        {
            tracing::warn!("could not switch to VT {vt_number}: {err}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use smithay::{
        backend::{
            allocator::{Allocator, Buffer, Format, Modifier, Slot, Swapchain},
            renderer::{
                damage::OutputDamageTracker,
                element::{Id, Kind, solid::SolidColorRenderElement},
                utils::CommitCounter,
            },
        },
        utils::{Buffer as BufferCoords, Physical, Rectangle, Size, Transform},
    };

    const SCREEN: (i32, i32) = (1920, 1080);

    /// Allocates test buffers with no pixel storage.
    struct NoMemory;
    struct NoMemoryBuffer(Size<i32, BufferCoords>, Format);

    impl Buffer for NoMemoryBuffer {
        fn size(&self) -> Size<i32, BufferCoords> {
            self.0
        }
        fn format(&self) -> Format {
            self.1
        }
    }

    impl Allocator for NoMemory {
        type Buffer = NoMemoryBuffer;
        type Error = std::convert::Infallible;

        fn create_buffer(
            &mut self,
            width: u32,
            height: u32,
            code: Fourcc,
            _: &[Modifier],
        ) -> Result<NoMemoryBuffer, Self::Error> {
            let format = Format { code, modifier: Modifier::Linear };
            Ok(NoMemoryBuffer((width as i32, height as i32).into(), format))
        }
    }

    /// Simulates DRM output with a driver that can reject frames. Uses
    /// the same damage tracking and buffer submission order as Smithay's
    /// `DrmCompositor`.
    struct Screen {
        swapchain: Swapchain<NoMemory>,
        tracker: OutputDamageTracker,
        /// Rendered frame awaiting submission.
        next: Option<Slot<NoMemoryBuffer>>,
        /// Displayed frame. Holds the buffer while it is on screen.
        shown: Option<Slot<NoMemoryBuffer>>,
        /// Whether the simulated driver rejects page flips.
        rejects: bool,
        /// Whether to reset buffer ages. Disabling resets reproduces the stale frame.
        resets: bool,
    }

    impl Scanout for Screen {
        fn queue(&mut self, _: FrameDone) -> Result<(), String> {
            let slot = self.next.take().expect("a drawn frame");
            // Smithay marks the swapchain buffer submitted before the page flip.
            self.swapchain.submitted(&slot);
            if self.rejects {
                return Err("rejected".into());
            }
            self.shown = Some(slot);
            Ok(())
        }

        fn reset_buffer_ages(&mut self) {
            if self.resets {
                self.swapchain.reset_buffer_ages();
            }
        }
    }

    type Damage = Option<Vec<Rectangle<i32, Physical>>>;

    fn lit(resets: bool) -> Lit<Screen> {
        let (width, height) = SCREEN;
        let properties = PhysicalProperties {
            size: (0, 0).into(),
            subpixel: smithay::output::Subpixel::Unknown,
            make: String::new(),
            model: String::new(),
        };
        let handle = std::num::NonZeroU32::MIN;
        Lit {
            connector: handle.into(),
            modes: Vec::new(),
            mode: WlMode { size: SCREEN.into(), refresh: 60_000 },
            enabled: true,
            crtc: handle.into(),
            output: Output::new("TEST-1".into(), properties),
            drm_output: Screen {
                swapchain: Swapchain::new(NoMemory, width as u32, height as u32, Fourcc::Argb8888, Vec::new()),
                tracker: OutputDamageTracker::new(SCREEN, 1.0, Transform::Normal),
                next: None,
                shown: None,
                rejects: false,
                resets,
            },
            frame_pending: false,
            render_timer: None,
            in_flight: Vec::new(),
            lock_queued: false,
            lock_shown: false,
            mirror: None,
            unchanged: Vec::new(),
            flipping: Vec::new(),
            callbacks: None,
            retry: Default::default(),
        }
    }

    impl Lit<Screen> {
        /// Simulates `render_frame` and returns the output damage.
        fn render(&mut self, scene: &[SolidColorRenderElement]) -> Damage {
            let screen = &mut self.drm_output;
            // Smithay keeps an unqueued frame until the next pass.
            screen.next = None;
            let slot = screen.swapchain.acquire().unwrap().expect("a free buffer");
            let (damage, _) = screen.tracker.damage_output(slot.age().into(), scene).expect("an output mode");
            let damage = damage.cloned();
            screen.next = Some(slot);
            damage
        }

        /// Finishes the pass as `render_udev` does for desktops and
        /// `render_mirror` does for mirrors.
        fn finish(&mut self, mirrors: bool, changed: bool, now: Instant) -> bool {
            if mirrors {
                self.finish_mirror(Ok(changed), true, now)
            } else if changed {
                self.queue(FrameDone { feedback: None, fifo: Vec::new() }, true, now)
            } else {
                self.drew_nothing(true);
                false
            }
        }

        /// Renders `scene` and finishes the pass. Returns the output damage
        /// and whether a frame was queued.
        fn pass(&mut self, mirrors: bool, scene: &[SolidColorRenderElement], now: Instant) -> (Damage, bool) {
            let damage = self.render(scene);
            let queued = self.finish(mirrors, damage.is_some(), now);
            (damage, queued)
        }

        /// Simulates page flip completion.
        fn vblank(&mut self) {
            self.frame_pending = false;
            self.lock_shown = self.lock_queued;
        }

        /// Retries the unchanged `scene` after a failure. Checks for a
        /// full redraw after resetting buffer ages. With resets disabled,
        /// Smithay reports no damage and the old frame stays on screen.
        fn assert_retried(&mut self, mirrors: bool, scene: &[SolidColorRenderElement], now: Instant) {
            assert!(!self.frame_pending);
            assert!(self.retry.waiting(now), "a failed frame is tried again");
            assert!(!self.lock_shown, "what failed does not count as shown");
            self.drm_output.rejects = false;
            let resets = self.drm_output.resets;
            let expected = if resets { whole_screen() } else { None };
            assert_eq!(self.pass(mirrors, scene, now), (expected, resets), "mirrors: {mirrors}");
            assert_eq!(self.frame_pending, resets);
            assert!(self.lock_queued);
            assert!(!self.retry.waiting(now));
        }
    }

    fn rect(element: &Id, left: i32, size: (i32, i32), commit: CommitCounter) -> SolidColorRenderElement {
        let geometry = Rectangle::new((left, 0).into(), size.into());
        SolidColorRenderElement::new(element.clone(), geometry, commit, [0.2, 0.4, 0.6, 1.0], Kind::Unspecified)
    }

    /// Returns before-and-after scenes with a flag for mirror output.
    /// The desktop scene moves a window. The mirror scene redraws its
    /// full-screen image.
    fn scenes() -> [(bool, [Vec<SolidColorRenderElement>; 2]); 2] {
        let (window, wallpaper, picture) = (Id::new(), Id::new(), Id::new());
        let first = CommitCounter::default();
        let mut second = first;
        second.increment();
        let desktop = |left| vec![rect(&window, left, (400, 300), first), rect(&wallpaper, 0, SCREEN, first)];
        let mirror = |commit| vec![rect(&picture, 0, SCREEN, commit)];
        [(false, [desktop(0), desktop(500)]), (true, [mirror(first), mirror(second)])]
    }

    fn whole_screen() -> Damage {
        Some(vec![Rectangle::from_size(SCREEN.into())])
    }

    #[test]
    fn a_still_scene_is_queued_again_after_a_rejected_frame() {
        let now = Instant::now();
        for (mirrors, [before, after]) in scenes() {
            for resets in [false, true] {
                let mut lit = lit(resets);
                assert!(lit.pass(mirrors, &before, now).1);
                lit.vblank();
                lit.lock_shown = false;

                lit.drm_output.rejects = true;
                let (damage, queued) = lit.pass(mirrors, &after, now);
                assert!(damage.is_some() && !queued);
                lit.assert_retried(mirrors, &after, now);
            }
        }
    }

    #[test]
    fn a_still_scene_is_queued_again_after_a_rejected_first_frame() {
        let now = Instant::now();
        for (mirrors, [scene, _]) in scenes() {
            for resets in [false, true] {
                let mut lit = lit(resets);
                lit.drm_output.rejects = true;
                assert_eq!(lit.pass(mirrors, &scene, now), (whole_screen(), false));
                lit.assert_retried(mirrors, &scene, now);
            }
        }
    }

    #[test]
    fn a_still_scene_is_queued_again_after_a_failed_fence_wait() {
        let now = Instant::now();
        for (mirrors, [before, after]) in scenes() {
            for resets in [false, true] {
                let mut lit = lit(resets);
                assert!(lit.pass(mirrors, &before, now).1);
                lit.vblank();
                lit.lock_shown = false;
                // The newest buffer is free again.
                lit.drm_output.shown = None;

                // Render the frame without queueing it.
                assert!(lit.render(&after).is_some());
                if mirrors {
                    assert!(!lit.finish_mirror(Err("render sync".into()), true, now));
                } else {
                    lit.failed(now, "render sync");
                }
                lit.assert_retried(mirrors, &after, now);
            }
        }
    }

    #[test]
    fn frame_callbacks_wait_for_the_next_refresh() {
        let millis = Duration::from_millis;
        let period = millis(16);
        // 5 ms after a vblank, the next comes 11 ms later.
        assert_eq!(until_refresh(Some((7, millis(100))), millis(105), period), millis(11));
        // Several refreshes later, still aligned to the vblank schedule.
        assert_eq!(until_refresh(Some((7, millis(100))), millis(140), period), millis(8));
        // On a vblank: wait for the next refresh.
        assert_eq!(until_refresh(Some((7, millis(100))), millis(100), period), period);
        // No vblank from the kernel: wait a full refresh.
        assert_eq!(until_refresh(None, millis(100), period), period);
    }
}
