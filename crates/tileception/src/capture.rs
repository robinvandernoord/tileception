//! Screen capture: wlr-screencopy for grim, slurp and screen sharing through
//! xdg-desktop-portal-wlr before 0.8, the screens shared through
//! ext-image-copy-capture ([`crate::image_copy`]), and
//! `tileception msg screenshot <file.png>`.
//!
//! Captures are queued and taken on the next frame. Shared memory buffers and PNG
//! files are filled by rendering the scene into an off-screen texture and reading
//! it back; a shared memory stream keeps its texture ([`Readback`]) and redraws
//! only what changed. GPU buffers (dmabufs, used for screen sharing) are rendered
//! into directly.

use std::{
    cell::Cell,
    collections::{HashMap, VecDeque},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use smithay::{
    backend::{
        allocator::{Buffer as _, Fourcc, dmabuf::Dmabuf},
        renderer::{
            Bind, Color32F, ExportMem, Offscreen,
            damage::OutputDamageTracker,
            element::{
                RenderElement, RenderElementStates,
                utils::{Relocate, RelocateRenderElement},
            },
            gles::{GlesRenderer, GlesTexture},
        },
    },
    reexports::{
        wayland_protocols_wlr::screencopy::v1::server::{
            zwlr_screencopy_frame_v1::{self, ZwlrScreencopyFrameV1},
            zwlr_screencopy_manager_v1::{self, ZwlrScreencopyManagerV1},
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
            protocol::{wl_buffer::WlBuffer, wl_shm},
        },
    },
    utils::{Buffer, Clock, Monotonic, Rectangle, Transform},
    wayland::{
        dmabuf::get_dmabuf,
        shm::{with_buffer_contents, with_buffer_contents_mut},
    },
};

use crate::{Tileception, render::OutputElement};

/// Where a finished capture goes.
pub enum CaptureTarget {
    /// A PNG file for `tileception msg screenshot`, answered by its request
    /// number once written.
    File { path: PathBuf, request: u64 },
    /// A copy into a buffer of a screen sharing or screenshot program.
    Copy(ClientCopy),
    /// The whole output without the rubber duck, for its question.
    Duck,
    /// The whole output, for the colour picker's magnifier.
    ColourPick,
    /// The whole output without the area picker, for the area screenshot.
    Shot,
    /// The recorded area, with the pointer, for the next frame of a recording.
    Recording,
    /// A picture for computer use, answered with its observation.
    Computer(crate::computer::Capture),
}

/// Completion sent back from the background PNG writer thread.
pub(crate) struct ScreenshotDone {
    request: u64,
    label: Option<String>,
    path: PathBuf,
    result: Result<(), String>,
}

/// How long `tileception msg screenshot` waits for the frame it is taken from.
pub(crate) const SCREENSHOT_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// What is on screen, ready to be rendered into each capture's buffer.
pub(crate) struct Scene<E = OutputElement> {
    pub(crate) elements: Vec<E>,
    pub(crate) size: (i32, i32),
    pub(crate) clear: [f32; 4],
}

/// The Wizard policy for a feedback still, and whether it was drawn into it.
pub(crate) struct FeedbackCapture {
    include_wizard: bool,
    drew_wizard: Cell<bool>,
}

impl FeedbackCapture {
    pub(crate) fn draw_wizard(&self) -> bool {
        if self.include_wizard {
            self.drew_wizard.set(true);
        }
        self.include_wizard
    }
}

pub struct PendingCapture {
    /// Part of the output, in pixels.
    pub region: Rectangle<i32, Buffer>,
    pub target: CaptureTarget,
}

/// A program's buffer to copy a screen into, through wlr-screencopy or
/// ext-image-copy-capture.
pub struct ClientCopy {
    pub frame: CopyFrame,
    pub buffer: ClientBuffer,
    /// Wait until the screen changes before copying (wlr's
    /// `copy_with_damage`; every ext-image-copy-capture frame).
    pub wait_for_damage: bool,
    /// With the pointer drawn in.
    pub cursor: bool,
    /// What the program was last sent, to tell it what changed since.
    pub history: ManagerDamage,
    pub output: smithay::output::WeakOutput,
}

/// A buffer a program gave to be filled.
pub enum ClientBuffer {
    Shm(WlBuffer),
    /// A GPU buffer, rendered into directly.
    Dmabuf(Dmabuf),
}

impl ClientBuffer {
    /// The buffer behind a `wl_buffer`, or nothing if it is neither kind.
    pub fn from_wl(buffer: WlBuffer) -> Option<Self> {
        if let Ok(dmabuf) = get_dmabuf(&buffer) {
            Some(Self::Dmabuf(dmabuf.clone()))
        } else if with_buffer_contents(&buffer, |_, _, _| ()).is_ok() {
            Some(Self::Shm(buffer))
        } else {
            None
        }
    }

    /// Its size in pixels.
    pub fn size(&self) -> Option<(i32, i32)> {
        match self {
            Self::Shm(buffer) => with_buffer_contents(buffer, |_, _, info| (info.width, info.height)).ok(),
            Self::Dmabuf(dmabuf) => {
                let size = dmabuf.size();
                Some((size.w, size.h))
            }
        }
    }

    /// Fills the buffer with the scene, or with `region` for shared memory.
    /// Shared memory streams read from their own `kept` [`Readback`]; without
    /// `kept`, `texture` caches the rendered scene for other shared memory
    /// copies in the same frame.
    fn fill<E: RenderElement<GlesRenderer>>(
        &mut self,
        renderer: &mut GlesRenderer,
        texture: &mut Option<Result<GlesTexture, String>>,
        kept: Option<&mut Readback>,
        scene: &Scene<E>,
        region: Rectangle<i32, Buffer>,
    ) -> Result<(), String> {
        match self {
            Self::Shm(buffer) => {
                let (width, height) = (region.size.w, region.size.h);
                match kept {
                    Some(kept) => copy_into_shm(buffer, width, height, kept.read(renderer, scene, region)?),
                    None => copy_into_shm(buffer, width, height, &pixels(renderer, texture, scene, region)?),
                }
            }
            Self::Dmabuf(dmabuf) => render_scene(renderer, dmabuf, scene),
        }
    }
}

/// Why a copy could not be made.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CopyFailure {
    Unknown,
    /// The buffer no longer fits what is captured, which has changed size.
    BufferConstraints,
    /// What is captured is gone.
    Stopped,
}

/// A frame a program asked for, in either protocol.
pub enum CopyFrame {
    Wlr(ZwlrScreencopyFrameV1),
    Ext(crate::image_copy::ExtFrame),
}

impl CopyFrame {
    pub(crate) fn is_alive(&self) -> bool {
        match self {
            Self::Wlr(frame) => frame.is_alive(),
            Self::Ext(frame) => frame.is_alive(),
        }
    }

    pub fn fail(&self, reason: CopyFailure) {
        match self {
            Self::Wlr(frame) => frame.failed(),
            Self::Ext(frame) => frame.fail(reason),
        }
    }

    /// Tells the program its buffer is filled, and what changed in it.
    pub(crate) fn ready(&self, damage: &[Rectangle<i32, Buffer>], size: (i32, i32)) {
        let now: Duration = Clock::<Monotonic>::new().now().into();
        match self {
            Self::Wlr(frame) => {
                frame.flags(zwlr_screencopy_frame_v1::Flags::empty());
                if let Some(rect) = bounding(damage) {
                    frame.damage(rect.loc.x as u32, rect.loc.y as u32, rect.size.w as u32, rect.size.h as u32);
                }
                let secs = now.as_secs();
                frame.ready((secs >> 32) as u32, secs as u32, now.subsec_nanos());
            }
            Self::Ext(frame) => frame.ready(bounding(damage), size, now),
        }
    }
}

/// What a screencopy frame was asked to capture.
pub struct FrameData {
    region: Rectangle<i32, Buffer>,
    output: smithay::output::Output,
    cursor: bool,
    damage: ManagerDamage,
}

// The protocol measures damage from the previous copy on this manager.
#[derive(Clone, Default)]
pub struct ManagerDamage(Arc<Mutex<History>>);

#[derive(Default)]
struct History {
    streams: VecDeque<DamageStream>,
    /// Cached readback state per screen, with and without the pointer. Used
    /// only for streams so a single screenshot does not hold a full screen's
    /// memory unnecessarily.
    kept: Vec<(smithay::output::WeakOutput, bool, Readback)>,
}

#[derive(Clone, PartialEq, Eq)]
struct DamageKey {
    output: smithay::output::WeakOutput,
    cursor: bool,
    region: Rectangle<i32, Buffer>,
}

struct DamageStream {
    key: DamageKey,
    scene: OutputDamageTracker,
    pointer: Option<OutputDamageTracker>,
    clear: [f32; 4],
    /// Whether this stream has been copied more than once.
    again: bool,
}

/// Cached rendered scene for a stream's shared memory copies, kept between
/// frames so each copy redraws only what changed.
#[derive(Default)]
pub(crate) struct Readback {
    drawn: Option<(GlesTexture, Redraw)>,
    rows: Vec<u8>,
}

impl Readback {
    /// Updates the cached texture with `scene` and reads back `region`.
    fn read<E: RenderElement<GlesRenderer>>(
        &mut self,
        renderer: &mut GlesRenderer,
        scene: &Scene<E>,
        region: Rectangle<i32, Buffer>,
    ) -> Result<&[u8], String> {
        let (texture, redraw) = match self.drawn.take().filter(|(_, redraw)| redraw.size() == scene.size) {
            Some(drawn) => self.drawn.insert(drawn),
            None => {
                let texture =
                    renderer.create_buffer(Fourcc::Abgr8888, scene.size.into()).map_err(|error| error.to_string())?;
                self.drawn.insert((texture, Redraw::new(scene.size)))
            }
        };
        redraw.draw(renderer, texture, &scene.elements, scene.clear)?;
        read_region_into(renderer, texture, region, &mut self.rows)?;
        Ok(&self.rows)
    }
}

impl ManagerDamage {
    /// Takes this stream's [`Readback`] for reuse; returns `None` on its first
    /// copy, which may be the only one.
    fn take_kept(&self, key: &DamageKey) -> Option<Readback> {
        let mut history = self.0.lock().expect("screencopy damage history");
        if !history.streams.iter().any(|stream| stream.key == *key && stream.again) {
            return None;
        }
        let of_key = |(output, cursor, _): &(_, bool, _)| *output == key.output && *cursor == key.cursor;
        let place = history.kept.iter().position(of_key);
        Some(place.map(|index| history.kept.swap_remove(index).2).unwrap_or_default())
    }

    /// Stores `readback` for the next copy.
    fn keep(&self, key: &DamageKey, readback: Readback) {
        let mut history = self.0.lock().expect("screencopy damage history");
        history.kept.retain(|(output, ..)| output.upgrade().is_some());
        history.kept.push((key.output.clone(), key.cursor, readback));
    }

    /// Whether this screen was copied for the program before: a stream
    /// rather than a single copy. Any region counts, so a stream whose
    /// size changed (a new resolution) is still one.
    fn streaming(&self, key: &DamageKey) -> bool {
        self.0.lock().expect("screencopy damage history").streams.iter().any(|stream| stream.key.output == key.output)
    }

    fn changes(
        &self,
        key: &DamageKey,
        scene: &Scene<&OutputElement>,
        pointer: &[OutputElement],
    ) -> Vec<Rectangle<i32, Buffer>> {
        let mut history = self.0.lock().expect("screencopy damage history");
        let streams = &mut history.streams;
        let tracker = || OutputDamageTracker::new((key.region.size.w, key.region.size.h), 1.0, Transform::Normal);
        let mut stream = streams
            .iter()
            .position(|stream| stream.key == *key)
            .and_then(|index| streams.remove(index))
            .map(|stream| DamageStream { again: true, ..stream })
            .unwrap_or_else(|| DamageStream {
                key: key.clone(),
                scene: tracker(),
                pointer: key.cursor.then(tracker),
                clear: scene.clear,
                again: false,
            });
        let age = usize::from(stream.clear == scene.clear);
        let mut damage = capture_damage(&mut stream.scene, age, key.region, scene.elements.iter().copied());
        // Cursor entry or exit must not change the scene elements' stacking indices.
        if let Some(tracker) = &mut stream.pointer {
            let cursor_damage = capture_damage(tracker, 1, key.region, pointer.iter());
            for rect in cursor_damage {
                damage.extend(rect.subtract_rects(damage.iter().copied()));
            }
        }
        stream.clear = scene.clear;
        streams.push_front(stream);
        // Bound history when one manager asks for many different regions.
        streams.truncate(16);
        damage
    }

    fn forget(&self, key: &DamageKey) {
        self.0.lock().expect("screencopy damage history").streams.retain(|stream| stream.key != *key);
    }
}

fn capture_damage<'a>(
    tracker: &mut OutputDamageTracker,
    age: usize,
    region: Rectangle<i32, Buffer>,
    elements: impl Iterator<Item = &'a OutputElement>,
) -> Vec<Rectangle<i32, Buffer>> {
    let elements: Vec<_> = elements
        .map(|element| RelocateRenderElement::from_element(element, (-region.loc.x, -region.loc.y), Relocate::Relative))
        .collect();
    tracker
        .damage_output(age, &elements)
        .ok()
        .and_then(|(damage, _)| damage)
        .into_iter()
        .flatten()
        .map(|rect| Rectangle::new((rect.loc.x, rect.loc.y).into(), (rect.size.w, rect.size.h).into()))
        .collect()
}

pub fn init_screencopy(display_handle: &DisplayHandle) {
    display_handle.create_global::<Tileception, ZwlrScreencopyManagerV1, _>(3, ());
}

impl Tileception {
    pub fn fail_captures(&mut self) {
        let pending = std::mem::take(&mut self.pending_captures);
        for capture in pending {
            match capture.target {
                CaptureTarget::Copy(copy) => copy.frame.fail(CopyFailure::Stopped),
                CaptureTarget::File { path, request } => {
                    tracing::warn!("output disconnected before capture to {}", path.display());
                    self.reply_later(request, Err("the screen went away before the screenshot".into()));
                }
                CaptureTarget::Computer(capture) => {
                    self.reply_later(capture.request, Err("the screen went away before the screenshot".into()));
                }
                CaptureTarget::Duck => {}
                CaptureTarget::ColourPick => self.cancel_colour_pick(),
                CaptureTarget::Shot => self.cancel_shot(),
                CaptureTarget::Recording => {}
            }
        }
    }

    /// The whole output, in pixels.
    fn output_region(&self) -> Rectangle<i32, Buffer> {
        Rectangle::from_size(self.output_pixels().into())
    }

    /// Gives up a screenshot whose command timed out: the path may already
    /// be in use for something else by the time a frame comes.
    pub(crate) fn drop_screenshot(&mut self, request: u64) {
        let other = |capture: &PendingCapture| !matches!(&capture.target, CaptureTarget::File { request: queued, .. } if *queued == request);
        // It may wait with a screen other than the one in use now.
        let before = self.pending_captures.len();
        self.pending_captures.retain(other);
        let dropped = before - self.pending_captures.len()
            + self.outputs.retain_parked_captures(other)
            + self.outputs.mirroring.drop_capture(request);
        if dropped > 0 {
            tracing::info!("screenshot dropped: its command timed out");
        }
    }

    /// Takes a screenshot of the whole output into a PNG file on the next
    /// frame, which it asks for. The command is answered once the file is
    /// written, so what a script does next is not in it.
    pub fn screenshot(&mut self, path: PathBuf) {
        let region = self.output_region();
        let request = self.ipc.next_request();
        self.defer_reply_for(request, SCREENSHOT_WAIT, "the screen was not drawn in time for the screenshot");
        self.pending_captures.push(PendingCapture { region, target: CaptureTarget::File { path, request } });
        self.schedule_render();
    }

    /// Queues a screenshot of the whole output for the rubber duck.
    pub fn duck_screenshot(&mut self) {
        let region = self.output_region();
        self.pending_captures.push(PendingCapture { region, target: CaptureTarget::Duck });
        self.schedule_render();
    }

    /// What is on screen now, ready to render into a capture.
    pub(crate) fn scene(&mut self, renderer: &mut GlesRenderer, feedback: Option<&FeedbackCapture>) -> Scene {
        self.update_settings_client(renderer);
        self.update_updates_client(renderer);
        self.update_doctor_client(renderer);
        if self.draws_lock_screen() {
            self.wallpaper_buffer();
        }
        let wallpaper = if self.is_locked() { None } else { self.wallpaper_buffer() };
        let now = self.now();
        self.begin_frost(renderer);
        let others = self.other_area_elements(renderer, now, feedback);
        let (mut elements, under) = self.render_elements(renderer, now, others, feedback);
        if let Some(drawn) = wallpaper {
            crate::render::push_wallpaper(&mut elements, renderer, &drawn, (0.0, 0.0), self.scale);
        }
        self.add_frost(renderer, &mut elements, under);
        let elements = self.zoom_elements(renderer, elements);
        Scene { elements, size: self.output_pixels(), clear: self.clear_colour() }
    }

    /// The scene with the pointer on top, for captures that asked for it.
    fn scene_with_pointer(&mut self, renderer: &mut GlesRenderer) -> Scene {
        let mut elements = self.drawn_pointer(renderer);
        let scene = self.scene(renderer, None);
        elements.extend(scene.elements);
        Scene { elements, ..scene }
    }

    /// Renders the pointer for the current output (screen, mirrors, and captures)
    /// using the shared cursor cache, or returns empty if the pointer is elsewhere.
    pub(crate) fn drawn_pointer(&mut self, renderer: &mut GlesRenderer) -> Vec<OutputElement> {
        if !self.is_active_output() {
            return Vec::new();
        }
        let mut cursors = std::mem::take(&mut self.cursors);
        let elements = self.cursor_elements(renderer, &mut cursors);
        self.cursors = cursors;
        elements
    }

    /// Captures that temporarily hide shell elements must run before building the displayed scene.
    pub fn process_special_captures(&mut self, renderer: &mut GlesRenderer) {
        // The duck's own screenshot leaves the duck out, so it has a scene of its own.
        let duck = self.pending_captures.extract_if(.., |queued| matches!(queued.target, CaptureTarget::Duck)).last();
        if let Some(capture) = duck {
            self.duck.hidden = true;
            let scene = self.scene(renderer, None);
            self.duck.hidden = false;
            let region = capture.region;
            match pixels(renderer, &mut None, &scene, region) {
                Ok(rgba) => self.duck_screen_taken(rgba, (region.size.w as u32, region.size.h as u32)),
                Err(err) => tracing::warn!("duck capture failed: {err}"),
            }
        }
        // The area picker leaves itself out of its still.
        let shot = self.pending_captures.extract_if(.., |queued| matches!(queued.target, CaptureTarget::Shot)).last();
        if let Some(capture) = shot {
            let feedback = self.shot.as_ref().and_then(|shot| shot.feedback()).map(|feedback| FeedbackCapture {
                include_wizard: feedback.shows_doctor(),
                drew_wizard: Cell::new(false),
            });
            self.shot_hidden(true);
            let scene = self.scene(renderer, feedback.as_ref());
            self.shot_hidden(false);
            let region = capture.region;
            match pixels(renderer, &mut None, &scene, region) {
                Ok(rgba) => self.shot_still_taken(
                    rgba,
                    (region.size.w, region.size.h),
                    feedback.is_some_and(|capture| capture.drew_wizard.get()),
                ),
                Err(err) => {
                    tracing::warn!("area screenshot capture failed: {err}");
                    self.cancel_shot();
                }
            }
        }
        // A recording shows the pointer, but not its own Stop button.
        let frame =
            self.pending_captures.extract_if(.., |queued| matches!(queued.target, CaptureTarget::Recording)).last();
        if let Some(capture) = frame {
            self.recording_hidden(true);
            let scene = self.scene_with_pointer(renderer);
            self.recording_hidden(false);
            match pixels(renderer, &mut None, &scene, capture.region) {
                Ok(rgba) => self.recording_frame(rgba),
                Err(err) => tracing::warn!("recording capture failed: {err}"),
            }
        }
    }

    /// Shares the displayed scene for ordinary captures. Headless builds it on demand.
    pub fn process_captures(&mut self, renderer: &mut GlesRenderer, displayed: Option<&[OutputElement]>) {
        self.pending_captures.retain(|capture| match &capture.target {
            CaptureTarget::Copy(copy) => copy.frame.is_alive(),
            _ => true,
        });
        if self.pending_captures.is_empty() {
            return;
        }
        let pending = std::mem::take(&mut self.pending_captures);
        let locked = self.is_locked();
        let built = displayed.is_none().then(|| {
            if let Some(shapes) = self.shapes.get() {
                shapes.next_frame(self.output.as_ref());
            }
            self.scene(renderer, None)
        });
        let displayed = displayed.or_else(|| built.as_ref().map(|scene| scene.elements.as_slice())).unwrap_or_default();
        let scene =
            Scene { elements: displayed.iter().collect(), size: self.output_pixels(), clear: self.clear_colour() };
        let wants_pointer =
            pending.iter().any(|capture| matches!(&capture.target, CaptureTarget::Copy(copy) if copy.cursor));
        let pointer = if wants_pointer { self.drawn_pointer(renderer) } else { Vec::new() };
        let pointer_scene = (!pointer.is_empty()).then(|| Scene {
            elements: pointer.iter().chain(displayed).collect(),
            size: scene.size,
            clear: scene.clear,
        });
        // Rendered on first use, and shared by the captures read back from it.
        let mut texture = None;
        let mut pointer_texture = None;
        let mut changes: HashMap<_, Vec<_>> = HashMap::new();
        for capture in pending {
            let region = capture.region;
            let mut changed = &[][..];
            let mut tracking = None;
            if let CaptureTarget::Copy(copy) = &capture.target {
                let full = Rectangle::from_size(scene.size.into());
                let fits = match &copy.buffer {
                    ClientBuffer::Shm(_) => region.intersection(full) == Some(region),
                    ClientBuffer::Dmabuf(_) => region == full,
                };
                if !fits {
                    copy.frame.fail(CopyFailure::BufferConstraints);
                    continue;
                }
                let key = DamageKey { output: copy.output.clone(), cursor: copy.cursor, region };
                // While the screen is locked, a screen being shared sends
                // nothing new: the lock screen may show notifications. Its
                // frame waits, and the call keeps the last one from before.
                // A single copy, such as a screenshot, still goes ahead.
                if copy.wait_for_damage && locked && copy.history.streaming(&key) {
                    self.pending_captures.push(capture);
                    continue;
                }
                let coordinates = (region.loc.x, region.loc.y, region.size.w, region.size.h);
                let damage = changes
                    .entry((Arc::as_ptr(&copy.history.0), copy.cursor, coordinates))
                    .or_insert_with(|| copy.history.changes(&key, &scene, &pointer));
                if copy.wait_for_damage {
                    if damage.is_empty() {
                        self.pending_captures.push(capture);
                        continue;
                    }
                    changed = damage;
                }
                tracking = Some((copy.history.clone(), key));
            }
            match capture.target {
                CaptureTarget::File { path, request } => {
                    let (width, height) = (region.size.w as u32, region.size.h as u32);
                    match pixels(renderer, &mut texture, &scene, region) {
                        Ok(rgba) => self.write_screenshot_async(None, path, request, width, height, rgba),
                        Err(err) => {
                            tracing::warn!("screenshot failed: {err}");
                            self.reply_later(request, Err(err));
                        }
                    }
                }
                CaptureTarget::Copy(mut copy) => {
                    let stream = tracking.as_ref().filter(|_| matches!(copy.buffer, ClientBuffer::Shm(_)));
                    let mut kept = stream.and_then(|(history, key)| history.take_kept(key));
                    let copied = if let Some(shown) = pointer_scene.as_ref().filter(|_| copy.cursor) {
                        copy.buffer.fill(renderer, &mut pointer_texture, kept.as_mut(), shown, region)
                    } else {
                        copy.buffer.fill(renderer, &mut texture, kept.as_mut(), &scene, region)
                    };
                    // Only keep the readback on success; a failed copy starts
                    // fresh.
                    if let (Some((history, key)), Some(kept), Ok(())) = (stream, kept, &copied) {
                        history.keep(key, kept);
                    }
                    finish_frame(&copy.frame, changed, copied, tracking, (region.size.w, region.size.h));
                }
                CaptureTarget::ColourPick => match pixels(renderer, &mut texture, &scene, region) {
                    Ok(rgba) => self.colour_pick_taken(rgba, (region.size.w, region.size.h)),
                    Err(err) => {
                        tracing::warn!("colour pick capture failed: {err}");
                        self.cancel_colour_pick();
                    }
                },
                CaptureTarget::Computer(capture) => {
                    let (width, height) = (region.size.w as u32, region.size.h as u32);
                    let taken = pixels(renderer, &mut texture, &scene, region).map(|rgba| (rgba, width, height));
                    self.computer_captured(capture, taken);
                }
                CaptureTarget::Duck | CaptureTarget::Shot | CaptureTarget::Recording => {}
            }
        }
    }
}

/// Renders the scene into a texture or GPU buffer, and waits for the GPU to
/// finish so that it can be handed over.
fn render_scene<T, E>(renderer: &mut GlesRenderer, buffer: &mut T, scene: &Scene<E>) -> Result<(), String>
where
    GlesRenderer: Bind<T>,
    E: RenderElement<GlesRenderer>,
{
    let mut target = renderer.bind(buffer).map_err(|err| err.to_string())?;
    let mut damage = OutputDamageTracker::new(scene.size, 1.0, Transform::Normal);
    let result = damage
        .render_output(renderer, &mut target, 0, &scene.elements, scene.clear)
        .map_err(|err| format!("{err:?}"))?;
    result.sync.wait().map_err(|err| format!("{err:?}"))
}

/// Reads a region of the scene as RGBA rows, rendering it into `texture` the
/// first time.
pub(crate) fn pixels<E: RenderElement<GlesRenderer>>(
    renderer: &mut GlesRenderer,
    texture: &mut Option<Result<GlesTexture, String>>,
    scene: &Scene<E>,
    region: Rectangle<i32, Buffer>,
) -> Result<Vec<u8>, String> {
    let rendered = texture.get_or_insert_with(|| {
        let mut texture: GlesTexture =
            renderer.create_buffer(Fourcc::Abgr8888, scene.size.into()).map_err(|err| err.to_string())?;
        render_scene(renderer, &mut texture, scene)?;
        Ok(texture)
    });
    read_region(renderer, rendered.as_ref().map_err(Clone::clone)?, region)
}

/// The box around all of a frame's damage, sent as its only damage.
///
/// xdg-desktop-portal-wlr 0.7 hands damage on to the screen sharing app in
/// a few PipeWire slots, and when the app took fewer slots than there are
/// rectangles it merges the rest into one starting at y = x (a typo in
/// `xdpw_pwr_enqueue_buffer`). On a wide screen that rectangle lies below
/// the frame, and Chromium-based browsers crashed reading it. One
/// rectangle never takes that path.
fn bounding(damage: &[Rectangle<i32, Buffer>]) -> Option<Rectangle<i32, Buffer>> {
    damage.iter().copied().filter(|rect| !rect.is_empty()).reduce(|union, rect| union.merge(rect))
}

/// Tells a program that its buffer is filled, or that it failed.
fn finish_frame(
    frame: &CopyFrame,
    damage: &[Rectangle<i32, Buffer>],
    result: Result<(), String>,
    tracking: Option<(ManagerDamage, DamageKey)>,
    size: (i32, i32),
) {
    if let Err(err) = result {
        if let Some((history, key)) = tracking {
            history.forget(&key);
        }
        tracing::warn!("screen copy: {err}");
        frame.fail(CopyFailure::Unknown);
        return;
    }
    frame.ready(damage, size);
}

/// Fills a client buffer with `elements` (such as a shared window), drawn from
/// the top left, and returns what changed since the last copy tracked by
/// `tracker`. Returns `Ok(None)` without copying if nothing changed. `kept`
/// caches the readback state for shared memory copies.
pub(crate) fn copy_elements(
    renderer: &mut GlesRenderer,
    buffer: &mut ClientBuffer,
    tracker: &mut OutputDamageTracker,
    kept: &mut Readback,
    elements: Vec<OutputElement>,
    size: (i32, i32),
) -> Result<Option<Vec<Rectangle<i32, Buffer>>>, String> {
    let full = Rectangle::from_size(size.into());
    let damage = capture_damage(tracker, 1, full, elements.iter());
    if damage.is_empty() {
        return Ok(None);
    }
    let scene = Scene { elements, size, clear: [0.0, 0.0, 0.0, 0.0] };
    buffer.fill(renderer, &mut None, Some(kept), &scene, full)?;
    Ok(Some(damage))
}

/// Reads a region of a texture as RGBA rows, top to bottom.
pub fn read_region(
    renderer: &mut GlesRenderer,
    texture: &GlesTexture,
    region: Rectangle<i32, Buffer>,
) -> Result<Vec<u8>, String> {
    let mut rows = Vec::new();
    read_region_into(renderer, texture, region, &mut rows)?;
    Ok(rows)
}

/// Like [`read_region`], but writes into `rows`, replacing its contents. Reuses
/// `rows`'s allocation unless its capacity is much larger than the region
/// needs.
pub fn read_region_into(
    renderer: &mut GlesRenderer,
    texture: &GlesTexture,
    region: Rectangle<i32, Buffer>,
    rows: &mut Vec<u8>,
) -> Result<(), String> {
    make_room(rows, region.size.w as usize * 4 * region.size.h as usize);
    let mapping = renderer.copy_texture(texture, region, Fourcc::Abgr8888).map_err(|err| err.to_string())?;
    // Smithay draws into a texture with its top row first, so the rows come
    // back top-down as they are. (Its mapping reports every texture as
    // flipped, which describes GL's convention rather than these rows.)
    let data = renderer.map_texture(&mapping).map_err(|err| err.to_string())?;
    let length = region.size.w as usize * 4 * region.size.h as usize;
    rows.extend_from_slice(data.get(..length).ok_or("short read")?);
    Ok(())
}

/// Clears `rows` to prepare for `length` bytes, freeing oversized allocations
/// (such as a full 4K frame of 32 MiB) rather than keeping them for a blinking
/// caret.
fn make_room(rows: &mut Vec<u8>, length: usize) {
    const SMALL: usize = 1 << 20;
    rows.clear();
    if rows.capacity() > length.saturating_mul(4).max(SMALL) {
        *rows = Vec::new();
    }
}

/// Per-readback overhead expressed in pixels: two regions are merged into one
/// when their bounding box adds no more than this many extra pixels.
const READ_COST: i64 = 32 * 1024;
/// Maximum number of regions read back for one frame.
const MOST_READS: usize = 8;
/// Maximum damage rectangles before falling back to a single bounding box
/// instead of merging nearby regions.
const MOST_DAMAGE: usize = 64;

/// Returns a small set of regions to read back that covers all of `damage`,
/// with each damaged rectangle contained in one.
pub fn regions_to_read(damage: &[Rectangle<i32, Buffer>]) -> Vec<Rectangle<i32, Buffer>> {
    let pixels = |rect: &Rectangle<i32, Buffer>| i64::from(rect.size.w) * i64::from(rect.size.h);
    let mut regions: Vec<_> = damage.iter().copied().filter(|rect| !rect.is_empty()).collect();
    if regions.len() > MOST_DAMAGE {
        return bounding(&regions).into_iter().collect();
    }
    loop {
        let pairs = (0..regions.len()).flat_map(|one| (0..one).map(move |other| (one, other)));
        let closest = pairs
            .map(|(one, other)| {
                let (first, second) = (&regions[one], &regions[other]);
                (pixels(&first.merge(*second)) - pixels(first) - pixels(second), one, other)
            })
            .min();
        match closest {
            Some((extra, one, other)) if extra <= READ_COST || regions.len() > MOST_READS => {
                // `one` is greater than `other`, so `swap_remove` leaves
                // `other`'s index valid.
                let merged = regions.swap_remove(one).merge(regions[other]);
                regions[other] = merged;
            }
            _ => return regions,
        }
    }
}

/// A picture drawn again and again into the same buffer: each frame draws
/// only what changed since the one before, and says where that is.
pub struct Redraw {
    size: (i32, i32),
    tracker: OutputDamageTracker,
    /// The buffer holds the frame before, so only damage needs drawing.
    drawn: bool,
    /// Which elements the last frame drew.
    states: RenderElementStates,
}

impl Redraw {
    /// For a picture of `size` pixels, drawn from elements in pixels.
    pub fn new(size: (i32, i32)) -> Self {
        Redraw {
            size,
            tracker: OutputDamageTracker::new(size, 1.0, Transform::Normal),
            drawn: false,
            states: RenderElementStates::default(),
        }
    }

    pub fn size(&self) -> (i32, i32) {
        self.size
    }

    /// Which elements the last frame drew, and how.
    pub fn states(&self) -> &RenderElementStates {
        &self.states
    }

    /// The frame drawn last did not get where it was going: the next frame
    /// draws everything again.
    pub fn forget(&mut self) {
        self.drawn = false;
    }

    /// Draws `elements` into `buffer`, the picture's, and waits for the GPU
    /// to finish. Returns the parts that changed: none when nothing did.
    pub fn draw<T, E>(
        &mut self,
        renderer: &mut GlesRenderer,
        buffer: &mut T,
        elements: &[E],
        clear: impl Into<Color32F>,
    ) -> Result<Vec<Rectangle<i32, Buffer>>, String>
    where
        GlesRenderer: Bind<T>,
        E: RenderElement<GlesRenderer>,
    {
        // A frame that fails leaves the buffer unknown: the next draws it all.
        let age = usize::from(std::mem::take(&mut self.drawn));
        let mut target = renderer.bind(buffer).map_err(|error| error.to_string())?;
        let result = self
            .tracker
            .render_output(renderer, &mut target, age, elements, clear)
            .map_err(|error| format!("{error:?}"))?;
        let damage = result.damage.cloned().unwrap_or_default();
        // What reads the picture next, another GPU or the CPU, needs it finished.
        result.sync.wait().map_err(|error| format!("{error:?}"))?;
        self.drawn = true;
        self.states = result.states;
        let whole = Rectangle::from_size(self.size.into());
        Ok(damage
            .iter()
            .map(|rect| Rectangle::new((rect.loc.x, rect.loc.y).into(), (rect.size.w, rect.size.h).into()))
            .filter_map(|rect: Rectangle<i32, Buffer>| rect.intersection(whole))
            .collect())
    }
}

/// Copies `rows` (as [`read_region`] gives them) into `rect` of a picture
/// `width` pixels wide, four bytes a pixel. Returns `false`, copying
/// nothing, when `rect` is not inside the picture or `rows` do not fill it.
pub fn patch_rows(picture: &mut [u8], width: i32, rect: Rectangle<i32, Buffer>, rows: &[u8]) -> bool {
    let stride = width.max(0) as usize * 4;
    let height = picture.len().checked_div(stride).unwrap_or(0);
    let whole = Rectangle::from_size((width.max(0), height as i32).into());
    let row = rect.size.w.max(0) as usize * 4;
    if !whole.contains_rect(rect) || row == 0 || rows.len() != row * rect.size.h as usize {
        return false;
    }
    for (line, source) in rows.chunks_exact(row).enumerate() {
        let start = (rect.loc.y as usize + line) * stride + rect.loc.x as usize * 4;
        picture[start..start + row].copy_from_slice(source);
    }
    true
}

#[cfg(test)]
mod patch_tests {
    use super::*;

    #[test]
    fn patch_rows_copies_inside_and_refuses_outside() {
        // A picture of 3 by 2 pixels, one byte value per pixel.
        let mut picture = vec![0u8; 3 * 2 * 4];
        let rect = Rectangle::new((1, 0).into(), (2, 2).into());
        assert!(patch_rows(&mut picture, 3, rect, &[7; 2 * 2 * 4]));
        let pixels: Vec<u8> = picture.chunks(4).map(|pixel| pixel[0]).collect();
        assert_eq!(pixels, [0, 7, 7, 0, 7, 7]);
        for outside in [Rectangle::new((2, 0).into(), (2, 1).into()), Rectangle::new((-1, 0).into(), (1, 1).into())] {
            assert!(!patch_rows(&mut picture, 3, outside, &[9; 2 * 4]));
        }
        assert!(!patch_rows(&mut picture, 3, rect, &[9; 4]), "too few rows");
        assert!(picture.iter().all(|byte| *byte != 9));
    }
}

/// Copies RGBA rows into a client's XRGB8888 shared memory buffer.
fn copy_into_shm(buffer: &WlBuffer, width: i32, height: i32, rgba: &[u8]) -> Result<(), String> {
    with_buffer_contents_mut(buffer, |ptr, len, info| {
        if info.width != width || info.height != height || info.stride < width * 4 {
            return Err(format!("buffer is {}x{}, expected {width}x{height}", info.width, info.height));
        }
        if !matches!(info.format, wl_shm::Format::Xrgb8888 | wl_shm::Format::Argb8888) {
            return Err(format!("unsupported format {:?}", info.format));
        }
        let needed = info.offset as usize + info.stride as usize * height as usize;
        if needed > len {
            return Err("buffer too small".into());
        }
        // SAFETY: The range was checked against the pool's length above. Smithay
        // provides exclusive access to the mapped buffer for this callback.
        #[allow(unsafe_code, reason = "Smithay exposes the client's mapped SHM buffer as a raw pointer")]
        let dst =
            unsafe { std::slice::from_raw_parts_mut(ptr.add(info.offset as usize), needed - info.offset as usize) };
        for line in 0..height as usize {
            let src = &rgba[line * width as usize * 4..(line + 1) * width as usize * 4];
            let row = &mut dst[line * info.stride as usize..line * info.stride as usize + width as usize * 4];
            // RGBA bytes to little-endian XRGB, which is B G R X in memory.
            for (dst_pixel, src_pixel) in row.as_chunks_mut::<4>().0.iter_mut().zip(src.as_chunks::<4>().0) {
                dst_pixel[0] = src_pixel[2];
                dst_pixel[1] = src_pixel[1];
                dst_pixel[2] = src_pixel[0];
                dst_pixel[3] = 255;
            }
        }
        Ok(())
    })
    .map_err(|err| format!("{err:?}"))?
}

impl Tileception {
    /// Encodes and writes a screenshot on a background thread, then answers
    /// its deferred IPC request on the event loop.
    pub(crate) fn write_screenshot_async(
        &mut self,
        label: Option<String>,
        path: PathBuf,
        request: u64,
        width: u32,
        height: u32,
        mut rgba: Vec<u8>,
    ) {
        let sender = match &self.ipc.screenshot_done {
            Some(sender) => sender.clone(),
            None => {
                let (send, receive) = smithay::reexports::calloop::channel::channel::<ScreenshotDone>();
                match self.loop_handle.insert_source(receive, |event, _, state| {
                    let smithay::reexports::calloop::channel::Event::Msg(done) = event else { return };
                    let subject = done
                        .label
                        .as_deref()
                        .map_or_else(|| "screenshot".to_string(), |name| format!("screenshot of {name}"));
                    match &done.result {
                        Ok(()) => tracing::info!("{subject} saved to {}", done.path.display()),
                        Err(err) => tracing::warn!("{subject} failed: {err}"),
                    }
                    state.reply_later(done.request, done.result.map(|()| "ok\n".to_string()));
                }) {
                    Ok(_) => {
                        self.ipc.screenshot_done = Some(send.clone());
                        send
                    }
                    Err(err) => {
                        tracing::warn!("could not watch screenshot writer: {err}");
                        let result = write_png(&path, width, height, &mut rgba)
                            .map_err(|write_err| format!("could not write {}: {write_err}", path.display()));
                        self.reply_later(request, result.map(|()| "ok\n".to_string()));
                        return;
                    }
                }
            }
        };
        let spawned = std::thread::Builder::new().name("tileception-screenshot".into()).spawn(move || {
            let result = write_png(&path, width, height, &mut rgba)
                .map_err(|err| format!("could not write {}: {err}", path.display()));
            let _ = sender.send(ScreenshotDone { request, label, path, result });
        });
        if let Err(err) = spawned {
            tracing::warn!("could not spawn screenshot writer: {err}");
            self.reply_later(request, Err(format!("could not start screenshot writer: {err}")));
        }
    }
}

pub(crate) fn write_png(path: &std::path::Path, width: u32, height: u32, rgba: &mut [u8]) -> Result<(), String> {
    use std::io::Write as _;
    let file = std::fs::File::create(path).map_err(|err| err.to_string())?;
    let mut out = std::io::BufWriter::new(file);
    let mut encoder = png::Encoder::new(&mut out, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().map_err(|err| err.to_string())?;
    // Opaque: the scene has no meaningful alpha.
    for pixel in rgba.as_chunks_mut::<4>().0 {
        pixel[3] = 255;
    }
    writer.write_image_data(rgba).map_err(|err| err.to_string())?;
    // The end of the file and what is still buffered: dropping them would
    // hide a full disk.
    writer.finish().map_err(|err| err.to_string())?;
    out.flush().map_err(|err| err.to_string())?;
    out.into_inner().map_err(|err| err.to_string())?.sync_all().map_err(|err| err.to_string())
}

impl GlobalDispatch<ZwlrScreencopyManagerV1, ()> for Tileception {
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<ZwlrScreencopyManagerV1>,
        _data: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(resource, ManagerDamage::default());
    }
}

impl Dispatch<ZwlrScreencopyManagerV1, ManagerDamage> for Tileception {
    fn request(
        state: &mut Self,
        _client: &Client,
        _manager: &ZwlrScreencopyManagerV1,
        request: zwlr_screencopy_manager_v1::Request,
        damage: &ManagerDamage,
        _dh: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        let (frame, wl_output, overlay_cursor, requested) = match request {
            zwlr_screencopy_manager_v1::Request::CaptureOutput { frame, overlay_cursor, output } => {
                (frame, output, overlay_cursor, None)
            }
            zwlr_screencopy_manager_v1::Request::CaptureOutputRegion {
                frame,
                overlay_cursor,
                output,
                x: left,
                y: top,
                width,
                height,
            } => (frame, output, overlay_cursor, Some((left, top, width, height))),
            _ => return,
        };
        let cursor = overlay_cursor != 0;
        let Some(output) = smithay::output::Output::from_resource(&wl_output)
            .filter(|output| state.output_named(&output.name()).is_some())
        else {
            // The resource still needs initializing before reporting failure.
            let Some(output) = state.output.clone() else { return };
            let frame =
                init.init(frame, FrameData { region: state.output_region(), output, cursor, damage: damage.clone() });
            frame.failed();
            return;
        };
        let full = state.with_output(&output, |state| state.output_region()).expect("connected output");
        let region = if let Some((left, top, width, height)) = requested {
            // Asked for in logical pixels (slurp's), copied in physical ones.
            let rect = crate::render::physical(
                &tileception_core::Rect::new(left as f64, top as f64, width as f64, height as f64),
                output.current_scale().fractional_scale(),
            );
            let asked =
                Rectangle::<i32, Buffer>::new((rect.loc.x, rect.loc.y).into(), (rect.size.w, rect.size.h).into());
            asked.intersection(full).unwrap_or(full)
        } else {
            full
        };
        let frame = init.init(frame, FrameData { region, output, cursor, damage: damage.clone() });
        let size = region.size;
        frame.buffer(wl_shm::Format::Xrgb8888, size.w as u32, size.h as u32, size.w as u32 * 4);
        if frame.version() >= 3 {
            // Screen sharing through xdg-desktop-portal-wlr requires a GPU
            // buffer on offer. Only whole outputs are rendered into one.
            if region == full {
                frame.linux_dmabuf(Fourcc::Xrgb8888 as u32, size.w as u32, size.h as u32);
            }
            frame.buffer_done();
        }
    }
}

impl Dispatch<ZwlrScreencopyFrameV1, FrameData> for Tileception {
    fn request(
        state: &mut Self,
        _client: &Client,
        frame: &ZwlrScreencopyFrameV1,
        request: zwlr_screencopy_frame_v1::Request,
        data: &FrameData,
        _dh: &DisplayHandle,
        _init: &mut DataInit<'_, Self>,
    ) {
        let (buffer, damage) = match request {
            zwlr_screencopy_frame_v1::Request::Copy { buffer } => (buffer, false),
            zwlr_screencopy_frame_v1::Request::CopyWithDamage { buffer } => (buffer, true),
            _ => return,
        };
        let Some(buffer) = ClientBuffer::from_wl(buffer) else {
            frame.failed();
            return;
        };
        if matches!(buffer, ClientBuffer::Dmabuf(_)) && buffer.size() != Some((data.region.size.w, data.region.size.h))
        {
            frame.failed();
            return;
        }
        // A stream of frames (portals, OBS) is sharing; one copy is a screenshot.
        let sharing = damage || matches!(buffer, ClientBuffer::Dmabuf(_));
        let copy = ClientCopy {
            frame: CopyFrame::Wlr(frame.clone()),
            buffer,
            wait_for_damage: damage,
            cursor: data.cursor,
            history: data.damage.clone(),
            output: data.output.downgrade(),
        };
        // With damage, the copy waits for the screen to change; without, it
        // is taken right away.
        state.queue_copy(&data.output, data.region, copy, sharing, !damage);
    }
}

impl Tileception {
    /// Queues a copy of part of a screen for its next frame, or fails it
    /// when the screen is gone. `now` draws a frame for it right away.
    pub(crate) fn queue_copy(
        &mut self,
        output: &smithay::output::Output,
        region: Rectangle<i32, Buffer>,
        copy: ClientCopy,
        sharing: bool,
        now: bool,
    ) {
        if self.output_named(&output.name()).as_ref() != Some(output) {
            copy.frame.fail(CopyFailure::Stopped);
            return;
        }
        // Headless, nobody is watching to be warned; recordings stay clean.
        let warn = self.headless.is_none();
        self.with_output(output, |state| {
            if warn {
                state.bar.capture = Some((std::time::Instant::now(), sharing));
            }
            state.pending_captures.push(PendingCapture { region, target: CaptureTarget::Copy(copy) });
        });
        if now {
            self.schedule_render();
        }
    }

    /// The whole of a connected screen, in pixels.
    pub(crate) fn screen_region(&mut self, output: &smithay::output::Output) -> Option<Rectangle<i32, Buffer>> {
        self.output_named(&output.name()).filter(|named| named == output)?;
        self.with_output(output, |state| state.output_region())
    }
}

#[cfg(test)]
mod damage_tests {
    use super::*;

    #[test]
    fn memory_is_used_again_unless_far_too_large() {
        let mut rows = vec![1; 32 << 20];
        make_room(&mut rows, 16 << 20);
        assert!(rows.is_empty() && rows.capacity() >= 32 << 20);
        make_room(&mut rows, 100);
        assert_eq!(rows.capacity(), 0);
        rows = vec![1; 1000];
        make_room(&mut rows, 100);
        assert!(rows.is_empty() && rows.capacity() >= 1000);
    }

    #[test]
    fn only_a_stream_keeps_what_it_reads_from() {
        let mode = smithay::output::PhysicalProperties {
            size: (0, 0).into(),
            subpixel: smithay::output::Subpixel::Unknown,
            make: String::new(),
            model: String::new(),
        };
        let output = smithay::output::Output::new("test".into(), mode);
        let key = |cursor, region| DamageKey { output: output.downgrade(), cursor, region };
        let scene = Scene { elements: Vec::new(), size: (100, 100), clear: [0.0; 4] };
        let history = ManagerDamage::default();
        let whole = key(false, rect(0, 0, 100, 100));
        assert!(!history.changes(&whole, &scene, &[]).is_empty());
        assert!(history.take_kept(&whole).is_none(), "a single screenshot");
        history.changes(&whole, &scene, &[]);
        let mut kept = history.take_kept(&whole).expect("a stream");
        kept.rows = vec![1];
        history.keep(&whole, kept);
        // Another region of the same screen shares the cached readback;
        // capturing with the pointer uses a separate one.
        for (cursor, rows) in [(false, vec![1]), (true, Vec::new())] {
            let part = key(cursor, rect(10, 10, 20, 20));
            history.changes(&part, &scene, &[]);
            assert!(history.take_kept(&part).is_none());
            history.changes(&part, &scene, &[]);
            let kept = history.take_kept(&part).expect("a stream");
            assert_eq!(kept.rows, rows);
            history.keep(&part, kept);
        }
        // A failed copy starts over.
        history.forget(&whole);
        assert!(history.take_kept(&whole).is_none());
    }

    #[test]
    fn close_damage_is_read_together() {
        // A caret and the letter beside it, and a clock far away.
        let damage = [rect(100, 100, 2, 20), rect(110, 100, 10, 20), rect(3700, 2000, 120, 30)];
        let mut regions = regions_to_read(&damage);
        regions.sort_by_key(|region| region.loc.x);
        assert_eq!(regions, [rect(100, 100, 20, 20), rect(3700, 2000, 120, 30)]);
        assert!(regions_to_read(&[]).is_empty());
        assert!(regions_to_read(&[rect(5, 5, 0, 10)]).is_empty());
    }

    #[test]
    fn scattered_damage_is_read_in_a_few_regions_that_cover_it() {
        for count in [MOST_READS as i32 + 5, MOST_DAMAGE as i32 + 5] {
            let damage: Vec<_> = (0..count).map(|index| rect(index * 977 % 3800, index * 631 % 2100, 30, 20)).collect();
            let regions = regions_to_read(&damage);
            assert!(regions.len() <= MOST_READS, "{}", regions.len());
            for damaged in &damage {
                assert!(regions.iter().any(|region| region.contains_rect(*damaged)), "{damaged:?}");
            }
        }
    }

    fn rect(left: i32, top: i32, width: i32, height: i32) -> Rectangle<i32, Buffer> {
        Rectangle::new((left, top).into(), (width, height).into())
    }

    #[test]
    fn damage_is_sent_as_one_box() {
        // The bar's clock at the right and a window at the left of a 4K screen.
        let damage = [rect(3700, 0, 120, 30), rect(10, 400, 800, 600), rect(0, 0, 0, 0)];
        assert_eq!(bounding(&damage), Some(rect(10, 0, 3810, 1000)));
        assert_eq!(bounding(&[]), None);
    }
}
