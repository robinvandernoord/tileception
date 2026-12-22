//! Windows on another machine.
//!
//! A window dragged past an edge shared with another machine goes with the
//! pointer. Its program keeps running here, on its owner, which draws it off
//! screen and sends pictures of what changed (see `stream.rs`). The other
//! machine shows those in a tile of its own and sends back pointer and
//! keyboard input and the size its tile has. Its menus and other popups
//! come along in the same pictures, drawn over whatever is next to it.
//! Dragging the window back or the owner reclaiming it brings it home;
//! closing it there closes it.
//!
//! When the connection is lost the window stays where it was: hidden on its
//! owner, an unavailable tile on the other machine. Once the two link again
//! it picks up where it was, unless its owner reclaimed it in the meantime.

use std::{
    cell::RefCell,
    collections::{BTreeSet, HashMap},
    convert::Infallible,
};

use smithay::{
    backend::{
        allocator::Fourcc,
        input::{AxisSource, ButtonState, KeyState},
        renderer::{
            ImportMem, Renderer,
            element::{
                Kind,
                memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
            },
            gles::GlesRenderer,
        },
    },
    desktop::WindowSurfaceType,
    input::{
        keyboard::{FilterResult, Keycode},
        pointer::{ButtonEvent, CursorImageStatus, MotionEvent},
    },
    utils::{Buffer, Logical, Point, Rectangle, SERIAL_COUNTER, Size, Transform},
    xwayland::X11Surface,
};
use tileception_core::{Placement, Rect, WindowId};
use tileception_handoff::{
    Area, Canvas, MIRROR, Message, PeerId, Picture, PointerImage, Resumed, Room, Scroll, Source, VideoPart,
    unpack_pointer, video,
};

use super::stream::Stream;
use crate::{
    Tileception,
    focus::KeyboardFocus,
    input::AxisInput,
    render::{OutputElement, physical, physical_point, push_image, solid},
    state::{app_id, window_title},
};

/// evdev key codes are xkb's less eight.
const XKB_OFFSET: u32 = 8;
/// The left mouse button's evdev code.
const BTN_LEFT: u32 = 0x110;

#[derive(Default)]
pub(crate) struct Windows {
    /// This machine's windows shown on another.
    pub(crate) away: HashMap<WindowId, Away>,
    /// Other machines' windows shown here.
    pub(crate) remote: HashMap<WindowId, Remote>,
    /// The machines this user asked to show their screen here.
    pub(crate) screens_asked: BTreeSet<PeerId>,
    /// A window that came with a drag, picked up once the pointer arrives.
    arriving: Option<Arriving>,
    /// The other machine's window under the pointer here.
    hovered: Option<WindowId>,
    /// The other machine's window a button went down on, and how many are
    /// down: it gets the pointer until the last comes up.
    pressed: Option<(WindowId, u32)>,
    /// The other machine's window that has the keyboard here.
    remote_keyboard: Option<WindowId>,
    /// This machine's window that has the keyboard where it is shown.
    away_keyboard: Option<WindowId>,
    /// This machine's window that another machine typed into while this
    /// machine's own input stayed here. It keeps the keyboard until this
    /// machine's own keyboard or pointer is used.
    typing: Option<WindowId>,
    /// This machine's window the pointer is over where it is shown.
    pub(crate) pointed: Option<WindowId>,
    /// What that machine was last told the pointer looks like over it.
    pub(crate) cursor: super::stream::CursorCapture,
    /// The notification about this machine's windows waiting on a machine
    /// that went away, per machine.
    notices: HashMap<PeerId, u32>,
    /// Keys the keyboard here holds because another machine pressed them in
    /// one of this machine's windows, by evdev code, with that machine. Let
    /// go of when the window loses the keyboard there, comes home, or the
    /// machine goes, so none can stay stuck (a stuck Super turns every
    /// click into a window drag).
    away_keys: std::collections::BTreeMap<u32, PeerId>,
    /// The button another machine holds down in one of this machine's
    /// windows, for a drag a program starts with it.
    away_button: Option<u32>,
    /// Keys sent to the owners of other machines' windows here, by evdev
    /// code, with the window: their releases go there too, even when the
    /// keyboard moved on in between.
    keys_sent: std::collections::BTreeMap<u32, WindowId>,
    /// New dialogs of this machine's windows shown elsewhere, going there
    /// once they have drawn and so know their size.
    unsent_children: HashMap<WindowId, PeerId>,
    /// X11 menus and tooltips of this machine's windows shown elsewhere,
    /// with their window: drawn into its picture there, not on a screen
    /// here.
    overlays: Vec<Claimed>,
    /// Stand-ins for the screens of machines showing this machine's
    /// windows.
    pub(crate) screens: super::screens::PeerScreens,
}

pub(crate) struct Away {
    pub(crate) peer: PeerId,
    /// None while the connection to `peer` is lost.
    pub(crate) stream: Option<Stream>,
    /// What `peer` is called, also once it is gone.
    machine: String,
    title: String,
    app_id: String,
    /// The screen around it there, from its top left.
    room: Option<Room>,
    /// The size that machine last gave it.
    size: Option<Size<i32, Logical>>,
}

pub(crate) struct Remote {
    pub(crate) peer: PeerId,
    /// The owner's number for it.
    window: u64,
    pub(crate) title: String,
    app_id: String,
    /// What its owner is called, for when it cannot be reached.
    owner: String,
    canvas: Canvas,
    /// What was painted into `canvas` and is not in `buffer`, or not on the
    /// GPU, yet.
    unshown: Unshown,
    /// Pixels per logical pixel on the owner.
    scale: f64,
    /// Where the window itself and its popups are in the picture.
    body: Area,
    popups: Vec<Area>,
    buffer: Option<MemoryRenderBuffer>,
    /// The logical size it had when it came, until a picture says otherwise.
    shown: (u32, u32),
    /// The size last asked of its owner, with the screen around it.
    asked: Option<((u32, u32), Room)>,
    /// What the pointer looks like over it; the usual arrow when None.
    cursor: Option<RemoteCursor>,
    /// The connection to its owner was lost; it waits for it to come back.
    lost: bool,
    /// One of its X11 menus is open and holds the pointer.
    grab: bool,
    /// Decodes the part of it its owner sends as video, once it does.
    video: Option<video::Receiver>,
    /// How many video frames were put in its picture.
    video_frames: u64,
}

impl Remote {
    /// Its size in logical pixels.
    fn size(&self) -> Size<i32, Logical> {
        if self.buffer.is_none() || self.body.width == 0 || self.scale <= 0.0 {
            return (self.shown.0 as i32, self.shown.1 as i32).into();
        }
        (
            (f64::from(self.body.width) / self.scale).round() as i32,
            (f64::from(self.body.height) / self.scale).round() as i32,
        )
            .into()
    }

    /// Its picture, with what changed of it uploaded for drawing.
    fn uploaded(&self, renderer: &mut GlesRenderer) -> Option<&MemoryRenderBuffer> {
        let buffer = self.buffer.as_ref()?;
        self.unshown.upload(renderer, buffer);
        Some(buffer)
    }

    /// Forgets its picture: the next one is a whole one.
    fn clear(&mut self) {
        self.size_now();
        self.canvas = Canvas::default();
        self.unshown = Unshown::default();
        self.buffer = None;
        self.popups.clear();
        self.grab = false;
        self.asked = None;
        self.cursor = None;
        self.video = None;
    }

    /// Where a screen's picture shows in a window drawn at `content`: as
    /// large as it fits with its shape kept, centred.
    fn screen_rect(&self, content: &Rect) -> Rect {
        if self.body.width == 0 || self.body.height == 0 {
            return *content;
        }
        crate::zoom::shown(*content, Rect::new(0.0, 0.0, f64::from(self.body.width), f64::from(self.body.height)))
    }

    /// Keeps its current size for while it has no picture.
    fn size_now(&mut self) {
        let size = self.size();
        self.shown = (size.w.max(1) as u32, size.h.max(1) as u32);
    }

    /// Where its popups are drawn when the window itself is drawn at
    /// `content`, `scale` times its size, and which part of the picture
    /// each shows.
    fn popup_rects(&self, content: &Rect, scale: (f64, f64)) -> Vec<(Rect, Area)> {
        if self.scale <= 0.0 {
            return Vec::new();
        }
        let logical = |pixels: u32, from: u32| (f64::from(pixels) - f64::from(from)) / self.scale;
        self.popups
            .iter()
            .map(|popup| {
                let rect = Rect::new(
                    content.x + logical(popup.left, self.body.left) * scale.0,
                    content.y + logical(popup.top, self.body.top) * scale.1,
                    logical(popup.width, 0) * scale.0,
                    logical(popup.height, 0) * scale.1,
                );
                (rect, *popup)
            })
            .collect()
    }
}

/// A few boxes that together cover everything added to them. What lies far
/// apart stays apart, so that it is not copied with all that is between.
#[derive(Debug, Default)]
struct Boxes(Vec<Rectangle<i32, Buffer>>);

impl Boxes {
    /// Each box is uploaded as a commit of its own, and Smithay keeps the
    /// damage of a buffer's last four commits. With more, the whole window
    /// would be drawn again.
    const MOST: usize = 4;

    fn add(&mut self, added: Rectangle<i32, Buffer>) {
        let pixels = |rect: &Rectangle<i32, Buffer>| i64::from(rect.size.w) * i64::from(rect.size.h);
        self.0.push(added);
        loop {
            let pairs = (0..self.0.len()).flat_map(|one| (0..one).map(move |other| (one, other)));
            let closest = pairs
                .map(|(one, other)| {
                    let (first, second) = (&self.0[one], &self.0[other]);
                    (pixels(&first.merge(*second)) - pixels(first) - pixels(second), one, other)
                })
                .min();
            match closest {
                Some((extra, one, other)) if extra <= 0 || self.0.len() > Self::MOST => {
                    // `one` comes after `other`, which keeps its place.
                    let removed = self.0.swap_remove(one);
                    self.0[other] = self.0[other].merge(removed);
                }
                _ => return,
            }
        }
    }
}

/// The parts of a remote window's canvas its render buffer does not have yet,
/// and those of the buffer that are not on the GPU yet, so that a small
/// change copies and uploads little more than itself.
#[derive(Debug, Default)]
struct Unshown {
    /// The canvas's size when they were painted.
    size: (u32, u32),
    /// The size of the buffer last filled.
    buffered: (u32, u32),
    areas: Boxes,
    /// What is in the buffer, but not said to be damaged yet: see `upload`.
    uploads: RefCell<Boxes>,
}

impl Unshown {
    /// Notes what was just painted into `canvas`. To be called even when
    /// nothing was: a message that is refused may still have resized it.
    fn add(&mut self, canvas: &Canvas, painted: impl IntoIterator<Item = Area>) {
        let full = Rectangle::from_size((canvas.width as i32, canvas.height as i32).into());
        let size = (canvas.width, canvas.height);
        if size != self.size {
            // A resized canvas starts empty.
            self.size = size;
            self.areas = Boxes(vec![full]);
            return;
        }
        for area in painted {
            // A pixel wider on every side: drawn at another scale, a pixel is
            // blended into the ones beside it.
            let corner = (area.left as i32 - 1, area.top as i32 - 1);
            let size = (area.width as i32 + 2, area.height as i32 + 2);
            if let Some(grown) = Rectangle::new(corner.into(), size.into()).intersection(full) {
                self.areas.add(grown);
            }
        }
    }

    /// Brings `buffer` up to date with `canvas`, in place unless it is new or
    /// the size changed.
    fn show(&mut self, canvas: &Canvas, buffer: &mut Option<MemoryRenderBuffer>) {
        let areas = std::mem::take(&mut self.areas).0;
        let uploads = self.uploads.get_mut();
        let Some(buffer) = buffer.as_mut().filter(|_| self.buffered == self.size) else {
            let size = (canvas.width as i32, canvas.height as i32);
            *buffer = Some(MemoryRenderBuffer::from_slice(
                &canvas.pixels,
                Fourcc::Abgr8888,
                size,
                1,
                Transform::Normal,
                None,
            ));
            self.buffered = self.size;
            *uploads = Boxes::default();
            return;
        };
        if areas.is_empty() {
            return;
        }
        let Ok(()) = buffer.render().draw(|pixels| {
            let stride = canvas.width as usize * 4;
            for area in &areas {
                let row = area.size.w as usize * 4;
                for line in area.loc.y as usize..(area.loc.y + area.size.h) as usize {
                    let start = line * stride + area.loc.x as usize * 4;
                    pixels[start..start + row].copy_from_slice(&canvas.pixels[start..start + row]);
                }
            }
            // `upload` tells of the damage.
            Ok::<_, Infallible>(Vec::new())
        });
        for area in areas {
            uploads.add(area);
        }
    }

    /// Uploads what changed in `buffer` since it was last drawn. Smithay
    /// uploads one box around all damage it has not uploaded yet: for a caret
    /// and a clock in opposite corners, that is the whole window. So each box
    /// is made known, and uploaded, before the next.
    fn upload<R>(&self, renderer: &mut R, buffer: &MemoryRenderBuffer)
    where
        R: Renderer + ImportMem,
        R::TextureId: Send + Clone + 'static,
    {
        for area in self.uploads.take().0 {
            let Ok(()) = buffer.clone().render().draw(|_| Ok::<_, Infallible>(vec![area]));
            // Making an element uploads. If that fails, Smithay tries this
            // box again with the next. The element is let go at once: while
            // one lives, writing to the buffer would copy all of it.
            let uploaded = MemoryRenderBufferRenderElement::from_buffer(
                renderer,
                (0.0, 0.0),
                buffer,
                None,
                None,
                None,
                Kind::Unspecified,
            );
            if let Err(error) = uploaded {
                tracing::debug!("handoff: could not upload part of a picture: {error}");
            }
        }
    }
}

/// What the pointer looks like over another machine's window.
enum RemoteCursor {
    Hidden,
    Picture {
        buffer: MemoryRenderBuffer,
        size: (u32, u32),
        hotspot: (u32, u32),
        /// Pixels per logical pixel on the owner.
        scale: f64,
    },
}

impl RemoteCursor {
    fn from_image(image: PointerImage) -> Option<RemoteCursor> {
        match image {
            PointerImage::Default => None,
            PointerImage::Hidden => Some(RemoteCursor::Hidden),
            PointerImage::Picture { width, height, hotspot, scale, pixels } => {
                let pixels = unpack_pointer(width, height, scale, &pixels)?;
                let size = (width as i32, height as i32);
                let buffer =
                    MemoryRenderBuffer::from_slice(&pixels, Fourcc::Abgr8888, size, 1, Transform::Normal, None);
                Some(RemoteCursor::Picture { buffer, size: (width, height), hotspot, scale })
            }
        }
    }
}

/// An X11 menu or tooltip of a window shown elsewhere.
struct Claimed {
    overlay: X11Surface,
    /// The window whose picture it is drawn into.
    owner: WindowId,
    /// Whether it moves when `owner` does. Not when it names a parent that
    /// could not be found: `owner` is then only the likeliest of its
    /// program's windows, good enough to draw it with and not to move it.
    follows: bool,
}

/// One of a program's X11 windows shown on another machine.
#[derive(Debug, Clone, Copy)]
struct Shown {
    window: WindowId,
    /// Its X window, which a menu names as its parent.
    client: u32,
    /// Its frame's place in the X stacking, the lowest first.
    height: Option<usize>,
}

/// Which of a program's windows shown on a machine a new X11 menu or tooltip
/// belongs to, and whether it moves with it. The parent it names
/// (`WM_TRANSIENT_FOR`) decides: one of the windows, or a menu already
/// claimed, as a submenu's is. Only a menu that names none goes to the
/// program's highest window, which is where menus open. One that names a
/// parent not found is drawn with that window too, and left where it is when
/// the window moves: it may belong to another.
fn overlay_owner(named: Option<u32>, shown: &[Shown], claimed: &[(u32, WindowId, bool)]) -> Option<(WindowId, bool)> {
    let highest = shown.iter().max_by_key(|shown| (shown.height, shown.window.0)).map(|shown| shown.window)?;
    let Some(parent) = named else { return Some((highest, true)) };
    if let Some(shown) = shown.iter().find(|shown| shown.client == parent) {
        return Some((shown.window, true));
    }
    if let Some((_, owner, follows)) = claimed.iter().find(|(overlay, _, _)| *overlay == parent) {
        return Some((*owner, *follows));
    }
    Some((highest, false))
}

/// Where a menu at `overlay` on the X screen goes when its window moves by
/// `delta`: it keeps its place from the window's corner. None when the
/// window stayed.
fn moved_along(overlay: Rectangle<i32, Logical>, delta: Point<i32, Logical>) -> Option<Rectangle<i32, Logical>> {
    (delta != Point::default()).then(|| Rectangle::new(overlay.loc + delta, overlay.size))
}

/// All of a canvas.
fn whole(canvas: &Canvas) -> Area {
    Area { left: 0, top: 0, width: canvas.width, height: canvas.height }
}

/// An area of a canvas, when it lies within it.
fn within(area: Area, canvas: &Canvas) -> bool {
    area.width > 0
        && area.height > 0
        && area.left.checked_add(area.width).is_some_and(|right| right <= canvas.width)
        && area.top.checked_add(area.height).is_some_and(|bottom| bottom <= canvas.height)
}

/// A window that came with a drag from `peer`, held at `grab` (fractions of
/// its size) with `button` down there.
#[derive(Debug, Clone, Copy)]
struct Arriving {
    peer: PeerId,
    window: WindowId,
    grab: (f64, f64),
    button: u32,
}

impl Windows {
    fn remote_id(&self, peer: PeerId, window: u64) -> Option<WindowId> {
        self.remote.iter().find(|(_, remote)| remote.peer == peer && remote.window == window).map(|(local, _)| *local)
    }

    /// Stops sending the pointer to the owner of the window a button of this
    /// machine went down on, when that is `peer`'s: a drag its program
    /// started is this machine's pointer's now. False when it was not.
    pub(crate) fn let_go_of_pressed(&mut self, peer: PeerId) -> bool {
        let from_peer =
            self.pressed.is_some_and(|(window, _)| self.remote.get(&window).is_some_and(|remote| remote.peer == peer));
        if from_peer {
            self.pressed = None;
        }
        from_peer
    }

    /// The machine whose pointer is over one of this machine's windows with
    /// a button down, and that button: a drag started now is that pointer's.
    pub(crate) fn dragging_from_away(&self) -> Option<(PeerId, u32)> {
        let away = self.away.get(&self.pointed?).filter(|away| away.stream.is_some())?;
        Some((away.peer, self.away_button?))
    }

    pub(crate) fn forget_away_button(&mut self) {
        self.away_button = None;
    }

    /// Whether an X11 menu or tooltip belongs to a window shown elsewhere.
    pub(crate) fn overlay_is_away(&self, overlay: &X11Surface) -> bool {
        self.overlays.iter().any(|claimed| &claimed.overlay == overlay)
    }

    /// The X11 menus and tooltips of a window shown elsewhere, lowest first.
    pub(crate) fn overlays_of(&self, window: WindowId) -> Vec<X11Surface> {
        self.overlays.iter().filter(|claimed| claimed.owner == window).map(|claimed| claimed.overlay.clone()).collect()
    }

    /// Those of them that move when the window does.
    fn overlays_following(&self, window: WindowId) -> Vec<X11Surface> {
        self.overlays
            .iter()
            .filter(|claimed| claimed.owner == window && claimed.follows)
            .map(|claimed| claimed.overlay.clone())
            .collect()
    }

    pub(crate) fn overlay_gone(&mut self, overlay: &X11Surface) {
        self.overlays.retain(|claimed| &claimed.overlay != overlay);
    }

    /// The machines that went away with windows of this one: what each is
    /// called and how many it has.
    pub(crate) fn waiting(&self) -> std::collections::BTreeMap<PeerId, (String, usize)> {
        let mut waiting = std::collections::BTreeMap::new();
        for away in self.away.values().filter(|away| away.stream.is_none()) {
            waiting.entry(away.peer).or_insert_with(|| (away.machine.clone(), 0)).1 += 1;
        }
        waiting
    }

    /// The machines this machine's windows are shown on.
    pub(crate) fn shown_on(&self) -> BTreeSet<PeerId> {
        self.away.values().filter(|away| away.stream.is_some()).map(|away| away.peer).collect()
    }

    pub(crate) fn away_id(&self, peer: PeerId, window: u64) -> Option<WindowId> {
        let local = WindowId(window);
        self.away.get(&local).is_some_and(|away| away.peer == peer).then_some(local)
    }

    /// Whether a window is another machine's, shown here.
    pub(crate) fn is_remote(&self, window: WindowId) -> bool {
        self.remote.contains_key(&window)
    }

    pub(crate) fn remote_title(&self, window: WindowId) -> Option<String> {
        self.remote.get(&window).map(|remote| remote.title.clone())
    }

    pub(crate) fn remote_app(&self, window: WindowId) -> Option<String> {
        self.remote.get(&window).map(|remote| remote.app_id.clone())
    }

    /// The window here showing `peer`'s screen.
    pub(crate) fn mirror_of(&self, peer: PeerId) -> Option<WindowId> {
        self.remote_id(peer, MIRROR)
    }

    /// The machines whose screens are shown here.
    pub(crate) fn mirrored_peers(&self) -> Vec<PeerId> {
        self.remote.values().filter(|remote| remote.window == MIRROR).map(|remote| remote.peer).collect()
    }
}

impl super::Handoff {
    /// Whether another machine's window `window` may be shown and used here
    /// now: while linked with it, or for its screen, once this user asked
    /// for it. A browser has no windows of its own to show.
    pub(crate) fn shows(&self, peer: PeerId, window: u64) -> bool {
        if self.peers.get(&peer).is_none_or(|entry| entry.browser) {
            return false;
        }
        if window == MIRROR { self.windows.screens_asked.contains(&peer) } else { self.active_edge(peer).is_some() }
    }
}

impl Tileception {
    pub(crate) fn window_message(&mut self, peer: PeerId, message: Message) {
        match message {
            // As the machine a window is shown on.
            Message::WindowShown { window, title, app_id, width, height, grab, button, float } => {
                self.window_shown(peer, window, (title, app_id), (width, height), (grab, button), float);
            }
            Message::WindowInfo { window, title, app_id } => {
                if let Some(remote) = self
                    .handoff
                    .windows
                    .remote_id(peer, window)
                    .and_then(|local| self.handoff.windows.remote.get_mut(&local))
                {
                    remote.title = title;
                    remote.app_id = app_id;
                    self.schedule_render();
                }
            }
            Message::WindowPicture(picture) => self.window_picture(peer, &picture),
            Message::WindowVideo(part) => self.window_video(peer, &part),
            Message::WindowGone { window } => {
                if let Some(local) = self.handoff.windows.remote_id(peer, window) {
                    self.drop_remote(local);
                }
            }
            Message::WindowMove { window } => {
                if let Some(local) = self.handoff.windows.remote_id(peer, window) {
                    self.move_remote(local);
                }
            }
            Message::WindowCursor { window, image } => {
                if let Some(remote) = self
                    .handoff
                    .windows
                    .remote_id(peer, window)
                    .and_then(|local| self.handoff.windows.remote.get_mut(&local))
                {
                    remote.cursor = RemoteCursor::from_image(image);
                    self.schedule_render();
                }
            }
            // As the owner.
            Message::WindowVideoLost { window } => {
                if let Some(away) =
                    self.handoff.windows.away_id(peer, window).and_then(|local| self.handoff.windows.away.get(&local))
                    && let Some(stream) = away.stream.as_ref()
                {
                    stream.video_lost();
                }
            }
            Message::WindowAck { window, serial } => {
                if let Some(away) = self
                    .handoff
                    .windows
                    .away_id(peer, window)
                    .and_then(|local| self.handoff.windows.away.get_mut(&local))
                    && let Some(stream) = away.stream.as_mut()
                {
                    stream.acked(serial);
                    self.schedule_render();
                }
            }
            Message::WindowBack { window, grab, button } => {
                if let Some(local) = self.handoff.windows.away_id(peer, window) {
                    let arriving = (button != 0).then_some(Arriving { peer, window: local, grab, button });
                    self.take_back(local, arriving);
                }
            }
            Message::WindowClose { window } => {
                if let Some(local) = self.handoff.windows.away_id(peer, window) {
                    self.close_window(local);
                }
            }
            Message::WindowsResumed { windows } => self.windows_resumed(peer, windows),
            message => {
                let Some(local) = self.away_input(peer, &message) else { return };
                match message {
                    Message::WindowSize { width, height, room, .. } => self.resize_away(local, width, height, room),
                    Message::WindowPointer { across, down, .. } => self.away_pointer(local, across, down),
                    Message::WindowButton { button, pressed, .. } => self.away_button(button, pressed),
                    Message::WindowScroll { scroll, .. } => self.away_scroll(scroll),
                    Message::WindowLeave { .. } => {
                        self.drag_left_window(peer);
                        self.away_leave();
                    }
                    Message::WindowFocus { focused, .. } => self.away_focus(local, focused),
                    Message::WindowKey { key, pressed, .. } => self.away_key(peer, local, key, pressed),
                    _ => {}
                }
            }
        }
    }

    /// The window input from another machine is for, when it may be used.
    fn away_input(&self, peer: PeerId, message: &Message) -> Option<WindowId> {
        let window = match message {
            Message::WindowSize { window, .. }
            | Message::WindowPointer { window, .. }
            | Message::WindowButton { window, .. }
            | Message::WindowScroll { window, .. }
            | Message::WindowLeave { window }
            | Message::WindowFocus { window, .. }
            | Message::WindowKey { window, .. } => *window,
            _ => return None,
        };
        let local = self.handoff.windows.away_id(peer, window)?;
        // A drag a program here started with that machine's pointer is
        // carried on there now: pointer input still on its way would aim it
        // at this machine's own windows.
        let pointing = matches!(message, Message::WindowPointer { .. } | Message::WindowButton { .. });
        if pointing && self.handoff.drags.holding_for(peer) {
            return None;
        }
        (self.handoff.active_edge(peer).is_some() && !self.is_locked() && self.windows.contains_key(&local))
            .then_some(local)
    }

    /// Offers what this machine copied to the owner of a window that is
    /// about to be typed or clicked into, so pasting there works: input to
    /// its windows never crosses an edge, where selections are offered too.
    fn share_with_owner(&mut self, window: WindowId) {
        let Some((peer, owned)) = self.handoff.windows.remote.get(&window).map(|remote| (remote.peer, remote.window))
        else {
            return;
        };
        if self.handoff.shows(peer, owned) && !self.is_locked() {
            self.share_selections(peer);
        }
    }

    /// Sends a message about another machine's window to its owner.
    fn send_to_owner(&self, local: WindowId, message: impl FnOnce(u64) -> Message) -> bool {
        let Some(remote) = self.handoff.windows.remote.get(&local) else { return false };
        self.handoff.shows(remote.peer, remote.window) && self.handoff.send(remote.peer, message(remote.window))
    }

    /// The window being dragged past an edge goes to the machine there, or
    /// home if it came from there. False when it may not go.
    pub(crate) fn carry_window(&mut self, peer: PeerId, source: Source) -> bool {
        let Some(drag) = self.move_drag else { return true };
        let window = drag.window;
        if let Some(remote) = self.handoff.windows.remote.get(&window) {
            // Another machine's window goes nowhere but home.
            if remote.peer != peer {
                return false;
            }
        } else if !self.windows.contains_key(&window) {
            return false;
        }
        self.move_drag = None;
        // The drag's button goes over with it: let go of it here.
        let buttons = self.handoff.held.release_buttons(source);
        let button = buttons.first().copied().unwrap_or(0);
        self.release_buttons_here(&buttons);
        if let Some(remote) = self.handoff.windows.remote.get(&window) {
            let message = Message::WindowBack { window: remote.window, grab: drag.grab, button };
            self.handoff.send(peer, message);
            self.drop_remote(window);
            return true;
        }
        self.send_window(peer, window, drag.grab, button, false)
    }

    /// Tells programs here that buttons went up.
    fn release_buttons_here(&mut self, buttons: &[u32]) {
        let pointer = self.seat.get_pointer().expect("seat has a pointer");
        let time = self.input_time();
        for button in buttons {
            let event = ButtonEvent {
                button: *button,
                state: ButtonState::Released,
                serial: SERIAL_COUNTER.next_serial(),
                time,
            };
            pointer.button(self, &event);
        }
        pointer.frame(self);
    }

    /// A new window here whose parent is shown on another machine opens
    /// there, beside it. True when it went, or goes once it has drawn.
    pub(crate) fn send_child_away(&mut self, window: WindowId) -> bool {
        let Some(placed) = self.windows.get(&window).cloned() else { return false };
        let parent = self.parent_window(window);
        let away = parent.and_then(|parent| self.handoff.windows.away.get(&parent));
        let Some(peer) = away.filter(|away| away.stream.is_some()).map(|away| away.peer) else { return false };
        if self.handoff.active_edge(peer).is_none() || self.is_locked() {
            return false;
        }
        if let Some(toplevel) = placed.toplevel()
            && !toplevel.is_initial_configure_sent()
        {
            // Its size is its own choice, known once it draws.
            toplevel.send_configure();
            self.handoff.windows.unsent_children.insert(window, peer);
            return true;
        }
        tracing::info!(window = window.0, "handoff: a dialog opens beside its parent on {peer:016x}");
        self.send_window(peer, window, (0.5, 0.5), 0, true)
    }

    /// A dialog waiting to go to where its parent is shown drew: it goes, or
    /// opens here when it no longer can. True when it was waiting.
    pub(crate) fn child_drawn(&mut self, window: WindowId) -> bool {
        let Some(&peer) = self.handoff.windows.unsent_children.get(&window) else { return false };
        let drawn = self.windows.get(&window).is_some_and(|placed| {
            let size = placed.geometry().size;
            size.w > 0 && size.h > 0
        });
        if !drawn {
            return true;
        }
        self.handoff.windows.unsent_children.remove(&window);
        let parent_there = self.handoff.active_edge(peer).is_some() && !self.is_locked();
        if !(parent_there && self.send_window(peer, window, (0.5, 0.5), 0, true)) {
            self.place_window(window);
        }
        true
    }

    /// Shows one of this machine's windows on another.
    fn send_window(&mut self, peer: PeerId, window: WindowId, grab: (f64, f64), button: u32, float: bool) -> bool {
        if self.fullscreen == Some(window) {
            self.set_fullscreen(window, false);
        }
        let Some(placed) = self.windows.get(&window).cloned() else { return false };
        let Some(messenger) = self.handoff.messenger() else { return false };
        let geometry = placed.geometry();
        let (title, app) = (window_title(&placed), app_id(&placed));
        let message = Message::WindowShown {
            window: window.0,
            title: title.clone(),
            app_id: app.clone(),
            width: geometry.size.w.max(1) as u32,
            height: geometry.size.h.max(1) as u32,
            grab,
            button,
            float,
        };
        if !self.handoff.send(peer, message) {
            return false;
        }
        let Some(stream) = Stream::start(peer, window.0, messenger, self.handoff.video_with(peer)) else {
            self.handoff.send(peer, Message::WindowGone { window: window.0 });
            return false;
        };
        tracing::info!(window = window.0, "handoff: window shown on {peer:016x}");
        let machine = self.handoff.peers.get(&peer).map(|entry| entry.name.clone()).unwrap_or_default();
        let away = Away { peer, stream: Some(stream), machine, title, app_id: app, room: None, size: None };
        self.handoff.windows.away.insert(window, away);
        self.selection.windows.remove(&window);
        let now = self.now();
        self.world.remove_window(window, now);
        // Shown elsewhere, it leaves this machine's window list.
        self.mark_toplevels_dirty();
        placed.set_activated(false);
        self.apply_layout();
        self.persist_layout();
        true
    }

    /// Brings one of this machine's windows back from another machine.
    fn take_back(&mut self, window: WindowId, arriving: Option<Arriving>) {
        let Some(away) = self.handoff.windows.away.remove(&window) else { return };
        self.drop_peer_screens();
        self.release_away_keys(away.peer);
        let windows = &mut self.handoff.windows;
        // Its open menus are drawn here again.
        windows.overlays.retain(|claimed| claimed.owner != window);
        if windows.away_keyboard == Some(window) {
            windows.away_keyboard = None;
        }
        if windows.typing == Some(window) {
            windows.typing = None;
        }
        if windows.pointed == Some(window) {
            windows.pointed = None;
        }
        if !self.windows.contains_key(&window) {
            return;
        }
        tracing::info!(window = window.0, "handoff: window back");
        let float = self.windows.get(&window).is_some_and(crate::state::wants_float);
        let now = self.now();
        self.world.add_window(window, if float { Placement::Float } else { Placement::Dock }, now);
        self.mark_toplevels_dirty();
        self.world.focus_window(window, now);
        self.handoff.windows.arriving = arriving;
        self.apply_layout();
        self.force_keyboard_focus_sync();
        self.persist_layout();
        self.schedule_render();
    }

    /// `handoff reclaim`: every window shown elsewhere comes home, or every
    /// one shown on `machine` (by name, any case, or hex id).
    pub(crate) fn reclaim_windows(&mut self, machine: Option<&str>) -> usize {
        let matches_machine = |away: &Away| {
            machine.is_none_or(|machine| {
                away.machine.eq_ignore_ascii_case(machine) || format!("{:016x}", away.peer) == machine
            })
        };
        let away: Vec<(WindowId, PeerId)> = self
            .handoff
            .windows
            .away
            .iter()
            .filter(|(_, away)| matches_machine(away))
            .map(|(window, away)| (*window, away.peer))
            .collect();
        for (window, peer) in &away {
            self.handoff.send(*peer, Message::WindowGone { window: window.0 });
            self.take_back(*window, None);
        }
        let peers: std::collections::BTreeSet<PeerId> = away.iter().map(|(_, peer)| *peer).collect();
        for peer in peers {
            self.settle_notice(peer);
        }
        away.len()
    }

    /// Closes the notification about windows waiting on `peer` once none do.
    fn settle_notice(&mut self, peer: PeerId) {
        let waiting = self.handoff.windows.away.values().any(|away| away.peer == peer && away.stream.is_none());
        if !waiting && let Some(notice) = self.handoff.windows.notices.remove(&peer) {
            self.close_local_notification(notice);
        }
    }

    /// The connection to a machine was lost. This machine's windows there
    /// stay hidden until it links again or they are reclaimed; its windows
    /// here become unavailable tiles until then.
    pub(crate) fn windows_peer_lost(&mut self, peer: PeerId) {
        let windows = &mut self.handoff.windows;
        windows.screens_asked.remove(&peer);
        let mut stranded = 0;
        for (window, away) in &mut windows.away {
            if away.peer != peer {
                continue;
            }
            away.stream = None;
            stranded += 1;
            if windows.pointed == Some(*window) {
                windows.pointed = None;
            }
            if windows.away_keyboard == Some(*window) {
                windows.away_keyboard = None;
            }
            if windows.typing == Some(*window) {
                windows.typing = None;
            }
        }
        if windows.arriving.is_some_and(|arriving| arriving.peer == peer) {
            windows.arriving = None;
        }
        let mut lost = Vec::new();
        let mut screens = Vec::new();
        for (window, remote) in &mut windows.remote {
            if remote.peer == peer && remote.window == MIRROR {
                // A screen is asked for again, not waited for.
                screens.push(*window);
            } else if remote.peer == peer {
                remote.lost = true;
                remote.clear();
                lost.push(*window);
            }
        }
        for window in lost {
            if windows.hovered == Some(window) {
                windows.hovered = None;
            }
            if windows.pressed.is_some_and(|(pressed, _)| pressed == window) {
                windows.pressed = None;
            }
            if windows.remote_keyboard == Some(window) {
                windows.remote_keyboard = None;
            }
        }
        for window in screens {
            self.drop_remote(window);
        }
        if stranded > 0 {
            let name =
                self.handoff.peers.get(&peer).map_or_else(|| "the other machine".into(), |entry| entry.name.clone());
            let summary = if stranded == 1 {
                format!("A window is still on {name}")
            } else {
                format!("{stranded} windows are still on {name}")
            };
            let them = if stranded == 1 { "it" } else { "them" };
            let body = format!(
                "Connection to {name} lost. Bring {them} back now, or leave {them} until {name} reconnects. \
                 You can also do this later in Settings > Sharing."
            );
            tracing::info!("handoff: {stranded} windows wait for {name}");
            let reclaim = crate::handoff::HandoffCommand::Reclaim(Some(format!("{peer:016x}")));
            let buttons = vec![("Bring back", Some(crate::commands::Command::Handoff(reclaim))), ("Keep there", None)];
            let notice = self.notify_locally_with(&summary, &body, tileception_notify::Urgency::Normal, buttons);
            if let Some(previous) = self.handoff.windows.notices.insert(peer, notice) {
                self.close_local_notification(previous);
            }
        }
        self.schedule_render();
    }

    /// The machines linked: windows shown on `peer` before the connection
    /// was lost go on there.
    pub(crate) fn resume_windows(&mut self, peer: PeerId) {
        let Some(messenger) = self.handoff.messenger() else { return };
        let codec = self.handoff.video_with(peer);
        let mut resumed = Vec::new();
        let mut failed = Vec::new();
        for (window, away) in &mut self.handoff.windows.away {
            if away.peer != peer || away.stream.is_some() {
                continue;
            }
            match Stream::start(peer, window.0, messenger.clone(), codec.clone()) {
                Some(stream) => {
                    away.stream = Some(stream);
                    resumed.push(Resumed { window: window.0, title: away.title.clone(), app_id: away.app_id.clone() });
                }
                None => failed.push(*window),
            }
        }
        for window in failed {
            self.take_back(window, None);
        }
        if !resumed.is_empty() {
            tracing::info!("handoff: {} windows resume on {peer:016x}", resumed.len());
        }
        // Always sent: it also tells the other machine which of this one's
        // windows it was waiting for are gone.
        self.handoff.send(peer, Message::WindowsResumed { windows: resumed });
        self.settle_notice(peer);
    }

    /// The other machine's windows that go on here after a lost connection.
    fn windows_resumed(&mut self, peer: PeerId, windows: Vec<Resumed>) {
        let mut waiting: Vec<WindowId> = self
            .handoff
            .windows
            .remote
            .iter()
            .filter(|(_, remote)| remote.peer == peer && remote.lost)
            .map(|(window, _)| *window)
            .collect();
        for resumed in windows {
            let Some(local) = self.handoff.windows.remote_id(peer, resumed.window) else {
                // Closed here while it was away: it goes home.
                self.handoff.send(peer, Message::WindowBack { window: resumed.window, grab: (0.5, 0.5), button: 0 });
                continue;
            };
            waiting.retain(|window| *window != local);
            if let Some(remote) = self.handoff.windows.remote.get_mut(&local) {
                remote.lost = false;
                remote.title = resumed.title;
                remote.app_id = resumed.app_id;
                remote.clear();
            }
        }
        // Reclaimed by their owner in the meantime.
        for window in waiting {
            self.drop_remote(window);
        }
        self.apply_layout();
        self.schedule_render();
    }

    /// A machine went away or stopped sharing: its windows here go, and this
    /// machine's windows there come home.
    pub(crate) fn windows_peer_gone(&mut self, peer: PeerId) {
        let away: Vec<WindowId> =
            self.handoff.windows.away.iter().filter(|(_, away)| away.peer == peer).map(|(window, _)| *window).collect();
        for window in away {
            self.take_back(window, None);
        }
        self.settle_notice(peer);
        let remote: Vec<WindowId> = self
            .handoff
            .windows
            .remote
            .iter()
            .filter(|(_, remote)| remote.peer == peer)
            .map(|(window, _)| *window)
            .collect();
        for window in remote {
            // Its screen is shown apart from the edges: it goes when asked,
            // or when the connection does.
            if self.handoff.windows.remote.get(&window).is_some_and(|remote| remote.window == MIRROR) {
                continue;
            }
            self.drop_remote(window);
        }
        if self.handoff.windows.arriving.is_some_and(|arriving| arriving.peer == peer) {
            self.handoff.windows.arriving = None;
        }
    }

    /// One of this machine's windows closed.
    pub(crate) fn window_forgotten(&mut self, window: WindowId) {
        self.handoff.windows.unsent_children.remove(&window);
        self.handoff.windows.overlays.retain(|claimed| claimed.owner != window);
        if let Some(away) = self.handoff.windows.away.remove(&window) {
            self.handoff.send(away.peer, Message::WindowGone { window: window.0 });
            self.drop_peer_screens();
            // Keys typed into it from there would wait for releases that
            // now have nowhere to go: Super held for Super-C would stay
            // down, and typing here would turn into shortcuts.
            self.release_away_keys(away.peer);
        }
        let windows = &mut self.handoff.windows;
        if windows.away_keyboard == Some(window) {
            windows.away_keyboard = None;
        }
        if windows.typing == Some(window) {
            windows.typing = None;
        }
        if windows.pointed == Some(window) {
            windows.pointed = None;
        }
    }

    /// Another machine's window comes here, with the pointer dragging it,
    /// or opens here as a dialog of one of its windows here.
    fn window_shown(
        &mut self,
        peer: PeerId,
        window: u64,
        (title, app_id): (String, String),
        shown: (u32, u32),
        (grab, button): ((f64, f64), u32),
        float: bool,
    ) {
        if !self.handoff.shows(peer, window) || self.is_locked() {
            // Not now: it goes straight back.
            self.handoff.send(peer, Message::WindowBack { window, grab, button: 0 });
            return;
        }
        if let Some(stale) = self.handoff.windows.remote_id(peer, window) {
            self.drop_remote(stale);
        }
        if window == MIRROR {
            // Asked for still, after an earlier picture of it went.
            self.handoff.windows.screens_asked.insert(peer);
        }
        let local = self.next_id();
        tracing::info!(window = local.0, app = app_id, "handoff: window from {peer:016x}");
        let owner = self.handoff.peers.get(&peer).map(|entry| entry.name.clone()).unwrap_or_default();
        let remote = Remote {
            peer,
            window,
            title,
            app_id,
            owner,
            canvas: Canvas::default(),
            unshown: Unshown::default(),
            scale: 1.0,
            body: Area::default(),
            popups: Vec::new(),
            buffer: None,
            shown: (shown.0.clamp(1, 16384), shown.1.clamp(1, 16384)),
            asked: None,
            cursor: None,
            lost: false,
            grab: false,
            video: None,
            video_frames: 0,
        };
        let size = (f64::from(remote.shown.0), f64::from(remote.shown.1));
        self.handoff.windows.remote.insert(local, remote);
        let now = self.now();
        if float && window != MIRROR {
            self.world.add_window(local, Placement::Float, now);
            self.world.size_float(local, size.0, size.1);
        } else {
            self.world.add_window(local, Placement::Dock, now);
        }
        self.world.focus_window(local, now);
        self.handoff.windows.arriving = (button != 0).then_some(Arriving { peer, window: local, grab, button });
        self.apply_layout();
    }

    /// Another machine's window asked to be moved: dragged here like a
    /// window here whose title bar is dragged. Its owner's program saw the
    /// press; it gets the release now, as the drag takes over.
    fn move_remote(&mut self, window: WindowId) {
        let Some((pressed, _)) = self.handoff.windows.pressed else { return };
        if pressed != window || self.move_drag.is_some() || self.world.in_overview() {
            return;
        }
        self.handoff.windows.pressed = None;
        self.send_to_owner(window, |owned| Message::WindowButton { window: owned, button: BTN_LEFT, pressed: false });
        let now = self.now();
        self.world.focus_window(window, now);
        self.apply_layout();
        self.start_move_drag(window, self.pointer);
    }

    /// A program here asked to move its window, which is shown on another
    /// machine: that machine drags it.
    pub(crate) fn move_away(&mut self, window: WindowId) -> bool {
        let Some(away) = self.handoff.windows.away.get(&window) else { return false };
        self.handoff.send(away.peer, Message::WindowMove { window: window.0 });
        true
    }

    /// The pointer arrived from `peer` (Enter, or the other machine handing
    /// this one's own pointer back): a window that came with it is dragged
    /// on. `source` is whoever holds the drag's button now.
    pub(crate) fn pick_up_arriving(&mut self, peer: PeerId, source: Source) {
        let Some(arriving) = self.handoff.windows.arriving.take() else { return };
        if arriving.peer != peer || !self.world.contains_window(arriving.window) || self.move_drag.is_some() {
            return;
        }
        self.handoff.held.button(source, arriving.button, true);
        self.start_move_drag(arriving.window, self.pointer);
        if let Some(drag) = self.move_drag.as_mut() {
            drag.grab = arriving.grab;
        }
    }

    /// Part of a video frame for one of another machine's windows: painted
    /// into its picture, which the tiles' last message then shows.
    fn window_video(&mut self, peer: PeerId, part: &VideoPart) {
        let paused = !self.handoff.shows(peer, part.window) || self.is_locked();
        let codec = self.handoff.codec.clone();
        let Some(local) = self.handoff.windows.remote_id(peer, part.window) else { return };
        let Some(remote) = self.handoff.windows.remote.get_mut(&local) else { return };
        // A frame not taken leaves the ones after it without what they
        // build on: decoding starts over with the next key frame.
        if paused || remote.lost {
            remote.video = None;
            return;
        }
        // Only a machine told that this one has the codec sends video.
        let Some(codec) = codec else { return };
        let receiver = remote.video.get_or_insert_with(|| video::Receiver::new(codec));
        let received = receiver.part(part, &mut remote.canvas);
        let painted = (received == video::Received::Painted).then_some(part.area);
        remote.unshown.add(&remote.canvas, painted);
        match received {
            video::Received::Painted => remote.video_frames += 1,
            video::Received::Lost => {
                tracing::debug!("handoff: a video frame of window {local:?} was lost; asking for a key frame");
                self.handoff.send(peer, Message::WindowVideoLost { window: part.window });
            }
            video::Received::Waiting | video::Received::Ignored => {}
        }
    }

    fn window_picture(&mut self, peer: PeerId, picture: &Picture) {
        // Paused sharing takes no pictures, not even ones already on the way.
        if !self.handoff.shows(peer, picture.window) || self.is_locked() {
            return;
        }
        let own_scale = self.scale;
        let Some(local) = self.handoff.windows.remote_id(peer, picture.window) else { return };
        let Some(remote) = self.handoff.windows.remote.get_mut(&local) else { return };
        if remote.lost {
            return;
        }
        let painted = remote.canvas.paint(picture);
        let tiles = picture.tiles.iter().filter(|_| painted);
        remote.unshown.add(
            &remote.canvas,
            tiles.map(|tile| Area { left: tile.left, top: tile.top, width: tile.width, height: tile.height }),
        );
        if !painted {
            tracing::warn!("handoff: a picture of window {local:?} does not fit; dropped");
            return;
        }
        if !picture.last {
            return;
        }
        let canvas = &remote.canvas;
        remote.body = if within(picture.body, canvas) { picture.body } else { whole(canvas) };
        let popups: Vec<Area> = picture.popups.iter().copied().filter(|popup| within(*popup, canvas)).collect();
        if popups.len() != remote.popups.len() {
            tracing::info!("handoff: window {} from {peer:016x} shows {} menus", local.0, popups.len());
        }
        remote.popups = popups;
        remote.grab = picture.grab;
        remote.unshown.show(canvas, &mut remote.buffer);
        if picture.window == MIRROR {
            // A screen is sent at the size asked for, in this screen's pixels.
            remote.scale = own_scale;
        } else if picture.scale.is_finite() && picture.scale > 0.0 {
            remote.scale = picture.scale;
        }
        self.handoff.send(peer, Message::WindowAck { window: picture.window, serial: picture.serial });
        self.schedule_render();
    }

    /// Another machine's window stops being shown here.
    pub(crate) fn drop_remote(&mut self, window: WindowId) {
        if let Some(area) = self.area_for_window(window)
            && self.context_area().as_ref() != Some(&area)
        {
            self.with_area(&area, |state| state.drop_remote(window));
            return;
        }
        let Some(remote) = self.handoff.windows.remote.remove(&window) else { return };
        let windows = &mut self.handoff.windows;
        if remote.window == MIRROR {
            windows.screens_asked.remove(&remote.peer);
        }
        if windows.hovered == Some(window) {
            windows.hovered = None;
        }
        if windows.pressed.is_some_and(|(pressed, _)| pressed == window) {
            windows.pressed = None;
        }
        if windows.remote_keyboard == Some(window) {
            windows.remote_keyboard = None;
        }
        windows.keys_sent.retain(|_, sent| *sent != window);
        if windows.arriving.is_some_and(|arriving| arriving.window == window) {
            windows.arriving = None;
        }
        if self.move_drag.is_some_and(|drag| drag.window == window) {
            self.move_drag = None;
        }
        if self.resize_drag.is_some_and(|drag| drag.window == window) {
            self.resize_drag = None;
        }
        self.selection.windows.remove(&window);
        let now = self.now();
        self.world.remove_window(window, now);
        if self.keyboard_focus == Some(window) {
            self.keyboard_focus = None;
        }
        self.apply_layout();
        self.schedule_render();
    }

    /// The size and placement of a window, here or another machine's.
    pub(crate) fn window_geometry(&self, window: WindowId) -> Option<Rectangle<i32, Logical>> {
        if let Some(placed) = self.windows.get(&window) {
            return Some(placed.geometry());
        }
        self.handoff.windows.remote.get(&window).map(|remote| Rectangle::new((0, 0).into(), remote.size()))
    }

    /// Asks the owner of another machine's window to fit the place it has.
    pub(crate) fn ask_remote_size(&mut self, window: WindowId, size: Size<i32, Logical>, room: Room) {
        let linked = self
            .handoff
            .windows
            .remote
            .get(&window)
            .is_some_and(|remote| self.handoff.shows(remote.peer, remote.window));
        let own_scale = self.scale;
        let Some(remote) = self.handoff.windows.remote.get_mut(&window) else { return };
        // A screen's picture is measured in this screen's pixels.
        let factor = if remote.window == MIRROR { own_scale } else { 1.0 };
        let wanted =
            ((f64::from(size.w.max(1)) * factor).round() as u32, (f64::from(size.h.max(1)) * factor).round() as u32);
        if remote.asked == Some((wanted, room)) || !linked {
            return;
        }
        remote.asked = Some((wanted, room));
        let (peer, owned) = (remote.peer, remote.window);
        self.handoff.send(peer, Message::WindowSize { window: owned, width: wanted.0, height: wanted.1, room });
    }

    /// Closing another machine's window asks its owner to close it. One
    /// whose owner cannot be reached just goes; the owner takes it back
    /// when they link again.
    pub(crate) fn close_remote(&self, window: WindowId) -> bool {
        let Some(remote) = self.handoff.windows.remote.get(&window) else { return false };
        if remote.lost {
            self.loop_handle.insert_idle(move |state| state.drop_remote(window));
        } else {
            self.handoff.send(remote.peer, Message::WindowClose { window: remote.window });
        }
        true
    }

    /// Another machine's window as drawn in its place: its picture, cut to
    /// `content` when it is too big for it, or a plain tile before the first
    /// picture or while sharing with its owner is paused. One whose owner
    /// cannot be reached says so.
    pub(crate) fn remote_elements(
        &self,
        renderer: &mut GlesRenderer,
        window: WindowId,
        content: &Rect,
        shown: (f64, f64),
        alpha: f32,
    ) -> Vec<OutputElement> {
        let Some(remote) = self.handoff.windows.remote.get(&window) else { return Vec::new() };
        let plain = || vec![solid(content, self.theme.surface.alpha(alpha).0, self.scale)];
        if remote.lost {
            let mut elements = Vec::new();
            let theme = &self.theme;
            let owner = if remote.owner.is_empty() { "its machine" } else { remote.owner.as_str() };
            let label = format!("Waiting for {owner}");
            let image = self.text.borrow_mut().line(
                &label,
                &theme.font,
                theme.font_size,
                theme.muted,
                content.w as f32 - 16.0,
                false,
            );
            if let Some(image) = image.filter(|image| image.height < content.h) {
                let position =
                    (content.x + (content.w - image.width) / 2.0, content.y + (content.h - image.height) / 2.0);
                push_image(&mut elements, renderer, &image.buffer, position, self.scale);
            }
            elements.extend(plain());
            return elements;
        }
        let paused = !self.handoff.shows(remote.peer, remote.window);
        if paused {
            return plain();
        }
        let Some(buffer) = remote.uploaded(renderer) else { return plain() };
        if remote.window == MIRROR {
            // The whole screen, its shape kept, on black.
            let fit = remote.screen_rect(content);
            let area = physical(&fit, self.scale);
            let location = physical_point((fit.x, fit.y), self.scale).to_f64();
            let body = remote.body;
            let source = Rectangle::<f64, Logical>::new(
                (f64::from(body.left), f64::from(body.top)).into(),
                (f64::from(body.width), f64::from(body.height)).into(),
            );
            let size: Size<i32, Logical> = (area.size.w, area.size.h).into();
            let shown = MemoryRenderBufferRenderElement::from_buffer(
                renderer,
                location,
                buffer,
                (alpha < 1.0).then_some(alpha),
                Some(source),
                Some(size),
                Kind::Unspecified,
            );
            let mut elements: Vec<OutputElement> = shown.into_iter().map(OutputElement::Memory).collect();
            elements.push(solid(content, [0.0, 0.0, 0.0, alpha], self.scale));
            return elements;
        }
        let area = physical(content, self.scale);
        let location = physical_point((content.x, content.y), self.scale).to_f64();
        // The part of the picture shown: the window itself, unless cut off.
        let body = remote.body;
        let source = Rectangle::<f64, Logical>::new(
            (f64::from(body.left), f64::from(body.top)).into(),
            ((shown.0 * remote.scale).min(f64::from(body.width)), (shown.1 * remote.scale).min(f64::from(body.height)))
                .into(),
        );
        let size: Size<i32, Logical> = (area.size.w, area.size.h).into();
        let alpha = (alpha < 1.0).then_some(alpha);
        match MemoryRenderBufferRenderElement::from_buffer(
            renderer,
            location,
            buffer,
            alpha,
            Some(source),
            Some(size),
            Kind::Unspecified,
        ) {
            Ok(element) => vec![OutputElement::Memory(element)],
            Err(_) => plain(),
        }
    }

    /// Another machine's window's menus and other popups, drawn above every
    /// window wherever they reach.
    pub(crate) fn remote_popup_elements(
        &self,
        renderer: &mut GlesRenderer,
        window: WindowId,
        content: &Rect,
        scale: (f64, f64),
    ) -> Vec<OutputElement> {
        let Some(remote) = self.handoff.windows.remote.get(&window) else { return Vec::new() };
        if remote.lost || !self.handoff.shows(remote.peer, remote.window) {
            return Vec::new();
        }
        let Some(buffer) = remote.uploaded(renderer) else { return Vec::new() };
        remote
            .popup_rects(content, scale)
            .into_iter()
            .rev()
            .filter_map(|(rect, popup)| {
                let area = physical(&rect, self.scale);
                let location = physical_point((rect.x, rect.y), self.scale).to_f64();
                let source = Rectangle::<f64, Logical>::new(
                    (f64::from(popup.left), f64::from(popup.top)).into(),
                    (f64::from(popup.width), f64::from(popup.height)).into(),
                );
                let size: Size<i32, Logical> = (area.size.w, area.size.h).into();
                MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    location,
                    buffer,
                    None,
                    Some(source),
                    Some(size),
                    Kind::Unspecified,
                )
                .ok()
                .map(OutputElement::Memory)
            })
            .collect()
    }

    /// The pointer as the program of the other machine's window under it
    /// set it, when it set one; None for the usual arrow.
    pub(crate) fn remote_cursor_elements(&self, renderer: &mut GlesRenderer) -> Option<Vec<OutputElement>> {
        let windows = &self.handoff.windows;
        let window = windows.pressed.map(|(window, _)| window).or(windows.hovered)?;
        let remote = windows.remote.get(&window).filter(|remote| !remote.lost)?;
        if !self.handoff.shows(remote.peer, remote.window) {
            return None;
        }
        match remote.cursor.as_ref()? {
            RemoteCursor::Hidden => Some(Vec::new()),
            RemoteCursor::Picture { buffer, size, hotspot, scale } => {
                // From the owner's pixels to this screen's.
                let ratio = self.scale / scale;
                let position = (
                    (self.pointer.x * self.scale - f64::from(hotspot.0) * ratio).round(),
                    (self.pointer.y * self.scale - f64::from(hotspot.1) * ratio).round(),
                );
                let shown: Size<i32, Logical> =
                    ((f64::from(size.0) * ratio).round() as i32, (f64::from(size.1) * ratio).round() as i32).into();
                let element = MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    position,
                    buffer,
                    None,
                    None,
                    Some(shown),
                    Kind::Cursor,
                )
                .ok()?;
                Some(vec![OutputElement::Memory(element)])
            }
        }
    }

    /// The other machine's window under a point, if it is on top there: its
    /// popups first, as they are drawn above every window.
    fn remote_under(&self, pos: Point<f64, Logical>) -> Option<WindowId> {
        use smithay::wayland::shell::wlr_layer::Layer;
        if self.handoff.windows.remote.is_empty()
            || self.layer_surface_under(pos, &[Layer::Overlay, Layer::Top]).is_some()
        {
            return None;
        }
        let point = tileception_core::Point::new(pos.x, pos.y);
        let drawn = self.drawn_windows(self.now());
        let in_popup = drawn.iter().find(|drawn| {
            self.handoff.windows.remote.get(&drawn.window_id).is_some_and(|remote| {
                !remote.lost
                    && remote.popup_rects(&drawn.content, drawn.scale).iter().any(|(rect, _)| rect.contains(point))
            })
        });
        if let Some(drawn) = in_popup {
            return Some(drawn.window_id);
        }
        let shown = drawn.into_iter().find(|drawn| drawn.content.contains(point))?;
        self.handoff.windows.remote.get(&shown.window_id).filter(|remote| !remote.lost).map(|_| shown.window_id)
    }

    /// The other machine's window shown here with an X11 menu open. Like a
    /// menu here, it gets the pointer wherever that is, even over windows of
    /// this machine, so clicking beside the menu closes it: an X11 menu
    /// waits for that click, and its program for the menu. Not while it is
    /// not drawn, which would leave the pointer nothing to do here.
    fn menu_open(&self) -> Option<WindowId> {
        let windows = &self.handoff.windows;
        let mut open: Vec<WindowId> = windows
            .remote
            .iter()
            .filter(|(_, remote)| remote.grab && !remote.lost)
            .map(|(window, _)| *window)
            .collect();
        if open.is_empty() {
            return None;
        }
        // The one with the keyboard first, should several be open.
        open.sort_by_key(|window| Some(*window) != windows.remote_keyboard);
        let drawn = self.drawn_windows(self.now());
        open.into_iter().find(|window| drawn.iter().any(|drawn| drawn.window_id == *window))
    }

    /// A point in another machine's window, in its logical pixels; in a
    /// screen's, in its picture's pixels.
    fn remote_point(&self, window: WindowId, pos: Point<f64, Logical>) -> Option<(f64, f64)> {
        let drawn = self.drawn_windows(self.now()).into_iter().find(|drawn| drawn.window_id == window)?;
        if let Some(remote) = self.handoff.windows.remote.get(&window).filter(|remote| remote.window == MIRROR) {
            let fit = remote.screen_rect(&drawn.content);
            let fraction = |offset: f64, start: f64, length: f64| ((offset - start) / length.max(1.0)).clamp(0.0, 1.0);
            return Some((
                fraction(pos.x, fit.x, fit.w) * f64::from(remote.body.width),
                fraction(pos.y, fit.y, fit.h) * f64::from(remote.body.height),
            ));
        }
        let (scale_x, scale_y) = drawn.scale;
        (scale_x > 0.0 && scale_y > 0.0)
            .then(|| ((pos.x - drawn.content.x) / scale_x, (pos.y - drawn.content.y) / scale_y))
    }

    /// Pointer motion here over another machine's window goes to its owner.
    /// True when it did.
    pub(crate) fn pointer_to_owner(&mut self, pos: Point<f64, Logical>, time: u32) -> bool {
        // Carrying another machine's drag, the pointer is the drag's.
        let carrying = self.handoff.drags.carrying();
        let target = if carrying {
            None
        } else {
            let windows = &self.handoff.windows;
            let peer = |window: &WindowId| windows.remote.get(window).map(|remote| remote.peer);
            windows.pressed.map(|(window, _)| window).or_else(|| {
                let under = self.remote_under(pos);
                match self.menu_open() {
                    // Another window of that machine: its X server sends the
                    // pointer to whichever of the program's windows it is
                    // over, as it would there.
                    Some(menu) if under.is_some_and(|under| peer(&under) == peer(&menu)) => under,
                    Some(menu) => Some(menu),
                    None => under,
                }
            })
        };
        if self.handoff.windows.hovered != target {
            if let Some(left) = self.handoff.windows.hovered.take() {
                self.send_to_owner(left, |window| Message::WindowLeave { window });
            }
            self.handoff.windows.hovered = target;
        }
        if !carrying {
            // A program's drag here goes into the window under it, or out.
            let over = target.and_then(|window| {
                let remote = self.handoff.windows.remote.get(&window).filter(|remote| !remote.lost)?;
                Some((window, remote.peer, remote.window))
            });
            self.drag_over_remote(over);
        }
        let Some(window) = target else { return false };
        if let Some((across, down)) = self.remote_point(window, pos) {
            self.send_to_owner(window, |owned| Message::WindowPointer { window: owned, across, down });
        }
        // Programs here lose the pointer; ours is the plain arrow.
        self.cursor_status = CursorImageStatus::default_named();
        let pointer = self.seat.get_pointer().expect("seat has a pointer");
        pointer.motion(self, None, &MotionEvent { location: pos, serial: SERIAL_COUNTER.next_serial(), time });
        pointer.frame(self);
        true
    }

    /// A button over another machine's window goes to its owner, and so does
    /// its release wherever the pointer is by then. True when it did.
    pub(crate) fn button_to_owner(&mut self, button: u32, state: ButtonState) -> bool {
        // Carrying another machine's drag, the button is the drag's.
        if self.handoff.drags.carrying() {
            return false;
        }
        let pressed = state == ButtonState::Pressed;
        let windows = &mut self.handoff.windows;
        let target = match (windows.pressed, pressed) {
            (Some((window, count)), true) => {
                windows.pressed = Some((window, count + 1));
                window
            }
            (Some((window, count)), false) => {
                windows.pressed = (count > 1).then_some((window, count - 1));
                window
            }
            (None, true) => {
                let Some(window) = windows.hovered else { return false };
                windows.pressed = Some((window, 1));
                // A middle click pastes the primary selection.
                self.share_with_owner(window);
                window
            }
            (None, false) => {
                let Some(window) = windows.hovered else { return false };
                window
            }
        };
        self.send_to_owner(target, |window| Message::WindowButton { window, button, pressed });
        true
    }

    /// Scrolling over another machine's window goes to its owner.
    pub(crate) fn scroll_to_owner(&mut self, event: &AxisInput) -> bool {
        let Some(window) = self.handoff.windows.hovered else { return false };
        let scroll = Scroll {
            finger: event.source == AxisSource::Finger,
            horizontal: event.horizontal,
            vertical: event.vertical,
            horizontal_v120: event.horizontal_v120,
            vertical_v120: event.vertical_v120,
        };
        self.send_to_owner(window, |owned| Message::WindowScroll { window: owned, scroll });
        true
    }

    /// The machine whose window has the keyboard here, which gets the keys
    /// no shortcut takes.
    pub(crate) fn remote_keyboard_owner(&self) -> Option<PeerId> {
        let windows = &self.handoff.windows;
        windows.remote_keyboard.and_then(|window| windows.remote.get(&window)).map(|remote| remote.peer)
    }

    /// A key that no binding took, for another machine's window when it has
    /// the keyboard here.
    pub(crate) fn key_to_owner(&mut self, code: Keycode, key_state: KeyState) {
        let key = code.raw().saturating_sub(XKB_OFFSET);
        let pressed = key_state == KeyState::Pressed;
        let windows = &mut self.handoff.windows;
        let window = if pressed {
            let Some(window) = windows.remote_keyboard else { return };
            windows.keys_sent.insert(key, window);
            self.share_with_owner(window);
            window
        } else {
            // The release goes where the press went.
            let Some(window) = windows.keys_sent.remove(&key).or(windows.remote_keyboard) else { return };
            window
        };
        self.send_to_owner(window, |owned| Message::WindowKey { window: owned, key, pressed });
    }

    /// Keeps the owner of the window with the keyboard here informed.
    pub(crate) fn set_remote_keyboard(&mut self, window: Option<WindowId>) {
        let previous = self.handoff.windows.remote_keyboard;
        if previous == window {
            return;
        }
        self.handoff.windows.remote_keyboard = window;
        if let Some(previous) = previous {
            self.send_to_owner(previous, |owned| Message::WindowFocus { window: owned, focused: false });
        }
        if let Some(window) = window {
            self.send_to_owner(window, |owned| Message::WindowFocus { window: owned, focused: true });
        }
    }

    /// What has this machine's keyboard for another machine: one of this
    /// machine's windows shown there, while it has the keyboard there and
    /// this machine's own input goes there too, or it was just typed into.
    pub(crate) fn away_keyboard_target(&self) -> Option<KeyboardFocus> {
        let windows = &self.handoff.windows;
        let window = windows.typing.or_else(|| windows.away_keyboard.filter(|_| self.handoff.forwarding.is_some()))?;
        self.windows.get(&window).and_then(crate::state::focus_target)
    }

    /// This machine's own keyboard or pointer was used here: a window typed
    /// into from elsewhere lets go of the keyboard.
    pub(crate) fn used_here(&mut self) {
        self.handoff.windows.pointed = None;
        if self.handoff.windows.typing.take().is_some() {
            self.force_keyboard_focus_sync();
        }
    }

    /// The screen around one of this machine's windows shown elsewhere.
    pub(crate) fn away_room(&self, window: WindowId) -> Option<Room> {
        self.handoff.windows.away.get(&window).and_then(|away| away.room)
    }

    /// One of this machine's X11 windows shown elsewhere asks for another
    /// size. It keeps the size that machine gave it, as a tiled window here
    /// keeps its tile; dialogs may grow, as floating windows here do, and
    /// that machine follows. True when it is shown elsewhere.
    pub(crate) fn away_configure_request(&mut self, window: WindowId, width: Option<u32>, height: Option<u32>) -> bool {
        let Some(away) = self.handoff.windows.away.get(&window) else { return false };
        let Some(placed) = self.windows.get(&window) else { return true };
        let Some(x11) = placed.x11_surface() else { return true };
        let current = x11.geometry();
        let given = away.size.unwrap_or(current.size);
        let size = if crate::state::wants_float(placed) {
            let wanted = |asked: Option<u32>, now: i32| asked.map_or(now, |asked| asked.min(16384) as i32);
            (given.w.max(wanted(width, current.size.w)), given.h.max(wanted(height, current.size.h))).into()
        } else {
            given
        };
        let _ = x11.configure(Rectangle::new(current.loc, size));
        true
    }

    fn resize_away(&mut self, window: WindowId, width: u32, height: u32, room: Room) {
        let size: Size<i32, Logical> = (width.clamp(1, 16384) as i32, height.clamp(1, 16384) as i32).into();
        if let Some(away) = self.handoff.windows.away.get_mut(&window) {
            away.room = (room.width > 0 && room.height > 0).then_some(room);
            away.size = Some(size);
        }
        let Some(placed) = self.windows.get(&window) else { return };
        if let Some(toplevel) = placed.toplevel() {
            toplevel.with_pending_state(|pending| pending.size = Some(size));
            if toplevel.is_initial_configure_sent() {
                toplevel.send_pending_configure();
            }
        } else if let Some(x11) = placed.x11_surface().cloned() {
            // Where it is on the stand-in for that screen, so that the X
            // server sees the program's windows as that machine shows them.
            let Some(peer) = self.handoff.windows.away.get(&window).map(|away| away.peer) else { return };
            let place = if room.width > 0 && room.height > 0 {
                self.peer_screen(peer, room) + Point::from((-room.left, -room.top))
            } else {
                x11.geometry().loc
            };
            // Read after the stand-ins were arranged, which moves it too.
            let before = x11.geometry().loc;
            let _ = x11.configure(Rectangle::new(place, size));
            self.move_away_overlays(window, place - before);
        }
    }

    /// One of this machine's X11 windows shown elsewhere moved by `delta` on
    /// the X screen, as its place on that machine changed. Its open menus
    /// and tooltips go with it: they placed themselves from where it was,
    /// and would otherwise stay there, apart from their window in its
    /// picture and under the pointer.
    pub(crate) fn move_away_overlays(&mut self, window: WindowId, delta: Point<i32, Logical>) {
        for overlay in self.handoff.windows.overlays_following(window) {
            if let Some(place) = moved_along(self.overlay_geometry(&overlay), delta) {
                self.move_overlay(&overlay, place);
            }
        }
    }

    /// An X11 menu or tooltip just appeared. On the stand-in for another
    /// machine's screen, it is that machine's to show: drawn into the
    /// picture of one of its program's windows there: the one it names as
    /// its parent, or else the highest in the X stacking (`overlay_owner`).
    /// Any would draw it in the right place, as they all sit where that
    /// machine shows them, but it must move only with its own.
    pub(crate) fn claim_overlay(&mut self, overlay: &X11Surface) {
        let menu = self.overlay_geometry(overlay);
        let Some(peer) = self.peer_screen_at(menu.loc) else { return };
        let stacking = self.x11_stacking();
        // Menus seldom say which process they are from; their X client says
        // which program.
        let same_program = |x11: &X11Surface| {
            self.same_x11_client(x11.window_id(), overlay.window_id())
                .unwrap_or_else(|| x11.pid().is_some() && x11.pid() == overlay.pid())
        };
        let shown: Vec<Shown> = self
            .handoff
            .windows
            .away
            .iter()
            .filter(|(_, away)| away.peer == peer && away.stream.is_some())
            .filter_map(|(window, _)| {
                let x11 = self.windows.get(window)?.x11_surface()?;
                let frame = x11.mapped_window_id().unwrap_or_else(|| x11.window_id());
                same_program(x11).then(|| Shown {
                    window: *window,
                    client: x11.window_id(),
                    height: stacking.iter().position(|stacked| *stacked == frame),
                })
            })
            .collect();
        let claimed: Vec<(u32, WindowId, bool)> = self
            .handoff
            .windows
            .overlays
            .iter()
            .map(|claimed| (claimed.overlay.window_id(), claimed.owner, claimed.follows))
            .collect();
        if let Some((owner, follows)) = overlay_owner(overlay.is_transient_for(), &shown, &claimed) {
            self.handoff.windows.overlays.push(Claimed { overlay: overlay.clone(), owner, follows });
        }
    }

    fn away_pointer(&mut self, window: WindowId, across: f64, down: f64) {
        let Some(placed) = self.windows.get(&window).cloned() else { return };
        self.handoff.windows.pointed = Some(window);
        let geometry = placed.geometry();
        let location: Point<f64, Logical> = geometry.loc.to_f64() + Point::from((across, down));
        let focus = match placed.x11_surface() {
            // The X server finds the window under the pointer itself, a menu
            // or another of the program's windows, from where they are on
            // the stand-in for that machine's screen: the pointer only has
            // to be in the X server, at the right place.
            Some(x11) => x11.wl_surface().map(|surface| (surface, geometry.loc.to_f64())),
            None => placed
                .surface_under(location, WindowSurfaceType::ALL)
                .map(|(surface, offset)| (surface, offset.to_f64())),
        };
        let pointer = self.seat.get_pointer().expect("seat has a pointer");
        let before = pointer.current_focus();
        let time = self.input_time();
        pointer.motion(self, focus, &MotionEvent { location, serial: SERIAL_COUNTER.next_serial(), time });
        pointer.frame(self);
        if pointer.current_focus() != before {
            self.raise_pointed();
        }
    }

    /// The X11 window the pointer from another machine is in goes over the
    /// program's others, as that machine draws it: its X server picks the
    /// window a click is in by stacking, and a program with a menu open
    /// takes a click in a window covered here for one beside the menu.
    /// Already on entering, as a click right after can reach the X server
    /// before a raise does.
    fn raise_pointed(&mut self) -> Option<X11Surface> {
        let x11 = self.handoff.windows.pointed.and_then(|window| self.windows.get(&window)?.x11_surface().cloned())?;
        let pointer = self.seat.get_pointer().expect("seat has a pointer");
        if !x11.wl_surface().is_some_and(|surface| pointer.current_focus().as_ref() == Some(&surface)) {
            return None;
        }
        self.raise_x11(&x11);
        Some(x11)
    }

    /// One of this machine's windows was picked where it is shown, with that
    /// device's own finger, mouse or keys: it gets the keyboard here before
    /// the first key comes, so its caret shows. This machine's own input
    /// takes the keyboard back (`used_here`).
    fn type_into(&mut self, window: WindowId) {
        let target = self.windows.get(&window).and_then(crate::state::focus_target);
        let keyboard = self.seat.get_keyboard().expect("seat has a keyboard");
        if target.is_some() && keyboard.current_focus() != target {
            self.handoff.windows.typing = Some(window);
            self.force_keyboard_focus_sync();
        }
    }

    fn away_button(&mut self, button: u32, pressed: bool) {
        if pressed {
            if let Some(window) = self.handoff.windows.pointed {
                self.type_into(window);
            }
            self.handoff.windows.away_button = Some(button);
        } else if self.handoff.windows.away_button == Some(button) {
            self.handoff.windows.away_button = None;
        }
        // The press goes to the X server through Xwayland, the raise
        // through the window manager's connection, and either can arrive
        // first: the press waits for the raise.
        if pressed && let Some(x11) = self.raise_pointed() {
            let others: Vec<u32> = self
                .handoff
                .windows
                .away
                .keys()
                .filter_map(|window| self.windows.get(window)?.x11_surface())
                .filter(|other| *other != &x11)
                .map(|other| other.mapped_window_id().unwrap_or_else(|| other.window_id()))
                .collect();
            self.settle_x11_raise(x11.mapped_window_id().unwrap_or_else(|| x11.window_id()), &others);
        }
        let pointer = self.seat.get_pointer().expect("seat has a pointer");
        let state = if pressed { ButtonState::Pressed } else { ButtonState::Released };
        let time = self.input_time();
        pointer.button(self, &ButtonEvent { button, state, serial: SERIAL_COUNTER.next_serial(), time });
        pointer.frame(self);
    }

    fn away_scroll(&mut self, scroll: Scroll) {
        let input = AxisInput {
            source: if scroll.finger { AxisSource::Finger } else { AxisSource::Wheel },
            time: self.input_time(),
            horizontal: scroll.horizontal,
            vertical: scroll.vertical,
            horizontal_v120: scroll.horizontal_v120,
            vertical_v120: scroll.vertical_v120,
        };
        self.deliver_axis(&input);
    }

    fn away_leave(&mut self) {
        self.handoff.windows.pointed = None;
        let time = self.input_time();
        // A drag that went to that machine must not find something here.
        if self.handoff.forwarding.is_some() || self.handoff.drags.holding_for_elsewhere() {
            let pointer = self.seat.get_pointer().expect("seat has a pointer");
            let location = pointer.current_location();
            pointer.motion(self, None, &MotionEvent { location, serial: SERIAL_COUNTER.next_serial(), time });
            pointer.frame(self);
        } else {
            self.on_motion(self.pointer, time);
        }
    }

    fn away_focus(&mut self, window: WindowId, focused: bool) {
        if !focused && let Some(peer) = self.handoff.windows.away.get(&window).map(|away| away.peer) {
            self.release_away_keys(peer);
        }
        let windows = &mut self.handoff.windows;
        if focused {
            windows.away_keyboard = Some(window);
        } else if windows.away_keyboard == Some(window) {
            windows.away_keyboard = None;
        }
        if let Some(placed) = self.windows.get(&window) {
            placed.set_activated(focused);
            // Clicking anything else there closes the window's menus, as
            // clicking outside them here would.
            if !focused && let Some(toplevel) = placed.toplevel() {
                let surface = toplevel.wl_surface();
                let popups: Vec<_> =
                    smithay::desktop::PopupManager::popups_for_surface(surface).map(|(popup, _)| popup).collect();
                if !popups.is_empty() {
                    tracing::info!("handoff: closing the menus of window {}: it lost the keyboard there", window.0);
                }
                for popup in popups.iter().rev() {
                    let _ = smithay::desktop::PopupManager::dismiss_popup(surface, popup);
                }
            }
            if let Some(toplevel) = placed.toplevel()
                && toplevel.is_initial_configure_sent()
            {
                toplevel.send_pending_configure();
            }
        }
        self.force_keyboard_focus_sync();
        // On a browser's page a window can be picked by its bar too, which
        // presses nothing in the window.
        let browser = |peer| self.handoff.peers.get(&peer).is_some_and(|entry| entry.browser);
        if focused && self.handoff.windows.away.get(&window).is_some_and(|away| browser(away.peer)) {
            self.type_into(window);
        }
    }

    /// A key for one of this machine's windows from where it is shown. The
    /// machine showing it already matched its shortcuts, so none here run;
    /// the key goes to that window alone (see `away_key_route`).
    fn away_key(&mut self, peer: PeerId, window: WindowId, key: u32, pressed: bool) {
        self.type_into(window);
        let target = self.windows.get(&window).and_then(crate::state::focus_target);
        let keyboard = self.seat.get_keyboard().expect("seat has a keyboard");
        let code = Keycode::new(key + XKB_OFFSET);
        let focused = target.is_some() && keyboard.current_focus() == target;
        let known = keyboard.pressed_keys().contains(&code) == pressed;
        let state = if pressed { KeyState::Pressed } else { KeyState::Released };
        let serial = SERIAL_COUNTER.next_serial();
        let time = self.input_time();
        match away_key_route(known, focused, pressed) {
            AwayKey::Tell => keyboard.input_forward(self, code, state, serial, time, true),
            AwayKey::Type => {
                self.type_with(Source::Peer(peer));
                keyboard.input::<(), _>(self, code, state, serial, time, |_, _, _| FilterResult::Forward);
                if pressed {
                    self.handoff.windows.away_keys.insert(key, peer);
                }
            }
            AwayKey::Drop => {
                if pressed {
                    tracing::debug!(window = window.0, "handoff: a key for a window without the keyboard here");
                }
            }
        }
        if !pressed {
            self.handoff.windows.away_keys.remove(&key);
        }
    }

    /// Lets go of the keys another machine pressed here through one of this
    /// machine's windows.
    pub(crate) fn release_away_keys(&mut self, peer: PeerId) {
        let keys: Vec<u32> =
            self.handoff.windows.away_keys.iter().filter(|(_, from)| **from == peer).map(|(key, _)| *key).collect();
        if keys.is_empty() {
            return;
        }
        let keyboard = self.seat.get_keyboard().expect("seat has a keyboard");
        let time = self.input_time();
        for key in keys {
            self.handoff.windows.away_keys.remove(&key);
            let code = Keycode::new(key + XKB_OFFSET);
            // Not when this machine's own keyboard holds it too.
            if self.handoff.held.holds_key(Source::Local, key) || !keyboard.pressed_keys().contains(&code) {
                continue;
            }
            let serial = SERIAL_COUNTER.next_serial();
            keyboard.input::<(), _>(self, code, KeyState::Released, serial, time, |_, _, _| FilterResult::Forward);
        }
    }

    /// Keeps titles and apps of windows shown elsewhere up to date there.
    pub(crate) fn update_away_info(&mut self, window: WindowId) {
        let Some(placed) = self.windows.get(&window) else { return };
        let (title, app) = (window_title(placed), app_id(placed));
        let Some(away) = self.handoff.windows.away.get_mut(&window) else { return };
        if away.title == title && away.app_id == app {
            return;
        }
        away.title.clone_from(&title);
        away.app_id.clone_from(&app);
        let peer = away.peer;
        self.handoff.send(peer, Message::WindowInfo { window: window.0, title, app_id: app });
    }

    /// Lines for `handoff` status about windows on other machines.
    pub(crate) fn windows_status(&self) -> Vec<String> {
        let name = |peer: PeerId| {
            self.handoff.peers.get(&peer).map_or_else(|| format!("{peer:016x}"), |entry| entry.name.clone())
        };
        let mut lines: Vec<String> = self
            .handoff
            .windows
            .away
            .iter()
            .map(|(window, away)| {
                let sent = match &away.stream {
                    Some(stream) => format!(": {}", stream.totals.summary()),
                    None => " (waiting for it to link again)".to_string(),
                };
                let machine = if away.machine.is_empty() { name(away.peer) } else { away.machine.clone() };
                format!("window {} {:?} is on {machine}{sent}", window.0, away.title)
            })
            .collect();
        lines.extend(self.handoff.windows.remote.iter().map(|(window, remote)| {
            let waiting = if remote.lost { " (unavailable)" } else { "" };
            let video = match remote.video_frames {
                0 => String::new(),
                frames => format!(", {frames} video frames shown"),
            };
            format!("window {} {:?} is from {}{waiting}{video}", window.0, remote.title, remote.owner)
        }));
        lines.sort();
        lines
    }
}

/// What becomes of a key for one of this machine's windows, sent from the
/// machine showing it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum AwayKey {
    /// The keyboard here already has it: this machine's own keyboard pressed
    /// it there, and it came back. Only the window is told.
    Tell,
    /// Typed here, with the sending machine's layout and none of this
    /// machine's shortcuts.
    Type,
    /// Not for any window here: the window cannot have the keyboard here
    /// (a menu or prompt of this machine's own holds it), and the key must
    /// not reach whatever has it instead.
    Drop,
}

/// Where a key for one of this machine's windows shown elsewhere goes:
/// `known` when the keyboard here already is in the state the key leaves it
/// in, `focused` when the window has the keyboard here.
pub(crate) fn away_key_route(known: bool, focused: bool, pressed: bool) -> AwayKey {
    match (known, focused, pressed) {
        (true, true, _) => AwayKey::Tell,
        (true, false, _) | (false, false, true) => AwayKey::Drop,
        // A release lets go of the key here wherever the keyboard went, or
        // it would stay down.
        (false, true, _) | (false, false, false) => AwayKey::Type,
    }
}

#[cfg(test)]
mod tests {
    use smithay::{
        backend::renderer::{
            Color32F, ContextId, DebugFlags, Frame, RendererSuper, Texture, TextureFilter, element::Element,
            sync::SyncPoint,
        },
        utils::Physical,
    };

    use super::*;

    fn remote(body: Area, popups: Vec<Area>, scale: f64) -> Remote {
        Remote {
            peer: 1,
            window: 2,
            title: String::new(),
            app_id: String::new(),
            owner: "laptop".into(),
            canvas: Canvas::default(),
            unshown: Unshown::default(),
            scale,
            body,
            popups,
            buffer: None,
            shown: (10, 10),
            asked: None,
            cursor: None,
            lost: false,
            grab: false,
            video: None,
            video_frames: 0,
        }
    }

    #[test]
    fn keys_for_a_window_shown_elsewhere_reach_only_that_window() {
        // Typed into it from the machine showing it.
        assert_eq!(away_key_route(false, true, true), AwayKey::Type);
        assert_eq!(away_key_route(false, true, false), AwayKey::Type);
        // This machine's own keyboard, passed on there and back again.
        assert_eq!(away_key_route(true, true, true), AwayKey::Tell);
        assert_eq!(away_key_route(true, true, false), AwayKey::Tell);
        // While something of this machine's own holds the keyboard, a press
        // must not type into it.
        assert_eq!(away_key_route(false, false, true), AwayKey::Drop);
        assert_eq!(away_key_route(true, false, true), AwayKey::Drop);
        // A key down here is still let go of, so none stays stuck.
        assert_eq!(away_key_route(false, false, false), AwayKey::Type);
        assert_eq!(away_key_route(true, false, false), AwayKey::Drop);
    }

    #[test]
    fn a_menu_keeps_its_place_from_its_window_as_the_window_moves() {
        let menu = Rectangle::new((1400, 300).into(), (146, 171).into());
        // The window went from the right half of that screen to the left.
        let moved = moved_along(menu, (-634, 0).into()).expect("the window moved");
        assert_eq!(moved, Rectangle::new((766, 300).into(), (146, 171).into()));
        // From the window's corner the menu is where it opened.
        let (before, after) = (Point::<i32, Logical>::from((1932, 34)), Point::from((1298, 34)));
        assert_eq!(menu.loc - before, moved.loc - after);
        // A window that only changed size leaves its menus alone.
        assert_eq!(moved_along(menu, (0, 0).into()), None);
    }

    #[test]
    fn a_menu_goes_with_the_window_it_names_not_the_one_on_top() {
        // Two windows of one program on the other machine, the second on top.
        let lower = Shown { window: WindowId(3), client: 0x40_0010, height: Some(4) };
        let upper = Shown { window: WindowId(5), client: 0x40_0020, height: Some(9) };
        let shown = [lower, upper];
        // A tooltip of the lower window says so: it is not the upper one's,
        // and moving the upper window must not take it along.
        assert_eq!(overlay_owner(Some(0x40_0010), &shown, &[]), Some((WindowId(3), true)));
        // A submenu names the menu it opened from.
        let claimed = [(0x40_0100, WindowId(3), true)];
        assert_eq!(overlay_owner(Some(0x40_0100), &shown, &claimed), Some((WindowId(3), true)));
        // One that names nothing is taken to be the top window's, as before.
        assert_eq!(overlay_owner(None, &shown, &claimed), Some((WindowId(5), true)));
        // One that names a window not shown there is drawn, and stays put,
        // and so does a submenu of it.
        assert_eq!(overlay_owner(Some(0x40_0999), &shown, &claimed), Some((WindowId(5), false)));
        let claimed = [(0x40_0200, WindowId(5), false)];
        assert_eq!(overlay_owner(Some(0x40_0200), &shown, &claimed), Some((WindowId(5), false)));
        // None of the program's windows is there: not that machine's to show.
        assert_eq!(overlay_owner(Some(0x40_0010), &[], &[]), None);
    }

    #[test]
    fn popups_are_drawn_beside_the_window_as_zoomed() {
        // A 2x picture: the window starts 100 pixels in, a menu at the left
        // edge below it.
        let body = Area { left: 100, top: 0, width: 800, height: 600 };
        let menu = Area { left: 0, top: 560, width: 400, height: 200 };
        let remote = remote(body, vec![menu], 2.0);
        let content = Rect::new(1000.0, 200.0, 200.0, 150.0);
        let rects = remote.popup_rects(&content, (0.5, 0.5));
        assert_eq!(rects, vec![(Rect::new(975.0, 340.0, 100.0, 50.0), menu)]);
    }

    /// A canvas filled with one value, and a remote buffer's pixels.
    fn canvas(width: u32, height: u32, value: u8) -> Canvas {
        Canvas { width, height, pixels: vec![value; width as usize * height as usize * 4] }
    }

    fn buffered(buffer: &mut Option<MemoryRenderBuffer>) -> Vec<u8> {
        let mut copy = Vec::new();
        let drawn = buffer.as_mut().expect("a buffer").render().draw(|pixels| {
            copy = pixels.to_vec();
            Ok::<_, String>(Vec::new())
        });
        assert_eq!(drawn, Ok(()));
        copy
    }

    fn rect(left: i32, top: i32, width: i32, height: i32) -> Rectangle<i32, Buffer> {
        Rectangle::new((left, top).into(), (width, height).into())
    }

    #[test]
    fn a_change_is_copied_into_the_buffer_in_place() {
        let mut canvas = canvas(20, 10, 1);
        let (mut unshown, mut buffer) = (Unshown::default(), None);
        unshown.add(&canvas, []);
        unshown.show(&canvas, &mut buffer);
        assert_eq!(buffered(&mut buffer), canvas.pixels);
        // Everything in the canvas changes, but only one area is said to: a
        // buffer made anew would have it all. A pixel around it comes along.
        canvas.pixels.fill(2);
        unshown.add(&canvas, [Area { left: 3, top: 4, width: 5, height: 2 }]);
        unshown.show(&canvas, &mut buffer);
        let pixels = buffered(&mut buffer);
        for (index, pixel) in pixels.as_chunks::<4>().0.iter().enumerate() {
            let inside = (2..9).contains(&(index % 20)) && (3..7).contains(&(index / 20));
            assert_eq!(*pixel, [if inside { 2 } else { 1 }; 4], "pixel {index}");
        }
        assert!(unshown.areas.0.is_empty());
    }

    #[test]
    fn a_resized_canvas_is_copied_whole() {
        let first = canvas(20, 10, 1);
        let (mut unshown, mut buffer) = (Unshown::default(), None);
        unshown.add(&first, []);
        unshown.show(&first, &mut buffer);
        // To another size and back before the picture is complete: the
        // buffer fits, but nothing in it is right any more.
        unshown.add(&canvas(10, 20, 0), []);
        let back = canvas(20, 10, 3);
        unshown.add(&back, [Area { left: 0, top: 0, width: 1, height: 1 }]);
        unshown.show(&back, &mut buffer);
        assert_eq!(buffered(&mut buffer), back.pixels);
        // And to another size for good.
        let other = canvas(10, 20, 4);
        unshown.add(&other, []);
        unshown.show(&other, &mut buffer);
        assert_eq!(buffered(&mut buffer), other.pixels);
    }

    #[test]
    fn distant_changes_are_uploaded_apart() {
        let canvas = canvas(3840, 2160, 0);
        let (mut unshown, mut buffer) = (Unshown::default(), None);
        let mut renderer = Recorder::default();
        let mut draw = |unshown: &Unshown, buffer: &Option<MemoryRenderBuffer>| {
            let buffer = buffer.as_ref().expect("a buffer");
            unshown.upload(&mut renderer, buffer);
            let element = MemoryRenderBufferRenderElement::from_buffer(
                &mut renderer,
                (0.0, 0.0),
                buffer,
                None,
                None,
                None,
                Kind::Unspecified,
            )
            .expect("an element");
            (std::mem::take(&mut renderer.uploads), element)
        };
        unshown.add(&canvas, []);
        unshown.show(&canvas, &mut buffer);
        let (uploads, element) = draw(&unshown, &buffer);
        assert_eq!(uploads, [rect(0, 0, 3840, 2160)]);
        let seen = element.current_commit();
        drop(element);
        // Two pictures come before the next frame, each with changes in
        // opposite corners.
        let square = |left, top| Area { left, top, width: 10, height: 10 };
        for corners in [[square(0, 0), square(3830, 2150)], [square(3830, 0), square(0, 2150)]] {
            unshown.add(&canvas, corners);
            unshown.show(&canvas, &mut buffer);
        }
        let (uploads, element) = draw(&unshown, &buffer);
        let corners = [rect(0, 0, 11, 11), rect(3829, 2149, 11, 11), rect(3829, 0, 11, 11), rect(0, 2149, 11, 11)];
        assert_eq!(uploads, corners);
        // And no more than those is drawn again.
        let damage = element.damage_since(1.0.into(), Some(seen));
        assert_eq!(damage.len(), 4);
        assert_eq!(damage.iter().map(|rect| rect.size.w * rect.size.h).sum::<i32>(), 4 * 11 * 11);
        drop(element);
        assert_eq!(draw(&unshown, &buffer).0, []);
    }

    #[test]
    fn boxes_stay_few_and_cover_everything() {
        let mut boxes = Boxes::default();
        let scattered: Vec<_> = (0..500).map(|index| rect(index * 977 % 3800, index * 631 % 2100, 30, 20)).collect();
        for added in &scattered {
            boxes.add(*added);
            assert!(boxes.0.len() <= Boxes::MOST);
        }
        for added in &scattered {
            assert!(boxes.0.iter().any(|one| one.contains_rect(*added)), "{added:?}");
        }
        // Tiles side by side become one box, and what is far away another.
        let mut boxes = Boxes::default();
        boxes.add(rect(3000, 2000, 10, 10));
        for index in 0..100 {
            boxes.add(rect(index % 10 * 64, index / 10 * 64, 64, 64));
        }
        assert_eq!(boxes.0, [rect(3000, 2000, 10, 10), rect(0, 0, 640, 640)]);
    }

    /// A renderer that only notes which parts of a texture are uploaded.
    #[derive(Debug)]
    struct Recorder {
        context: ContextId<Blank>,
        uploads: Vec<Rectangle<i32, Buffer>>,
    }

    impl Default for Recorder {
        fn default() -> Self {
            Self { context: ContextId::new(), uploads: Vec::new() }
        }
    }

    /// The size of a texture, which has nothing else.
    #[derive(Debug, Clone)]
    struct Blank(Size<i32, Buffer>);

    impl Texture for Blank {
        fn width(&self) -> u32 {
            self.0.w as u32
        }
        fn height(&self) -> u32 {
            self.0.h as u32
        }
        fn format(&self) -> Option<Fourcc> {
            Some(Fourcc::Abgr8888)
        }
    }

    impl RendererSuper for Recorder {
        type Error = Infallible;
        type TextureId = Blank;
        type Framebuffer<'buffer> = Blank;
        type Frame<'frame, 'buffer>
            = NoFrame
        where
            'buffer: 'frame;
    }

    impl Renderer for Recorder {
        fn context_id(&self) -> ContextId<Blank> {
            self.context.clone()
        }
        fn downscale_filter(&mut self, _: TextureFilter) -> Result<(), Infallible> {
            Ok(())
        }
        fn upscale_filter(&mut self, _: TextureFilter) -> Result<(), Infallible> {
            Ok(())
        }
        fn set_debug_flags(&mut self, _: DebugFlags) {}
        fn debug_flags(&self) -> DebugFlags {
            DebugFlags::empty()
        }
        fn render<'frame, 'buffer>(
            &'frame mut self,
            _: &'frame mut Blank,
            _: Size<i32, Physical>,
            _: Transform,
        ) -> Result<NoFrame, Infallible>
        where
            'buffer: 'frame,
        {
            unreachable!("nothing is drawn")
        }
        fn wait(&mut self, _: &SyncPoint) -> Result<(), Infallible> {
            Ok(())
        }
    }

    impl ImportMem for Recorder {
        fn import_memory(
            &mut self,
            _: &[u8],
            _: Fourcc,
            size: Size<i32, Buffer>,
            _: bool,
        ) -> Result<Blank, Infallible> {
            self.uploads.push(Rectangle::from_size(size));
            Ok(Blank(size))
        }
        fn update_memory(&mut self, _: &Blank, _: &[u8], region: Rectangle<i32, Buffer>) -> Result<(), Infallible> {
            self.uploads.push(region);
            Ok(())
        }
        fn mem_formats(&self) -> Box<dyn Iterator<Item = Fourcc>> {
            Box::new([Fourcc::Abgr8888].into_iter())
        }
    }

    /// `Recorder` never draws a frame.
    enum NoFrame {}

    impl Frame for NoFrame {
        type Error = Infallible;
        type TextureId = Blank;

        fn context_id(&self) -> ContextId<Blank> {
            match *self {}
        }
        fn clear(&mut self, _: Color32F, _: &[Rectangle<i32, Physical>]) -> Result<(), Infallible> {
            match *self {}
        }
        fn draw_solid(
            &mut self,
            _: Rectangle<i32, Physical>,
            _: &[Rectangle<i32, Physical>],
            _: Color32F,
        ) -> Result<(), Infallible> {
            match *self {}
        }
        fn render_texture_from_to(
            &mut self,
            _: &Blank,
            _: Rectangle<f64, Buffer>,
            _: Rectangle<i32, Physical>,
            _: &[Rectangle<i32, Physical>],
            _: &[Rectangle<i32, Physical>],
            _: Transform,
            _: f32,
        ) -> Result<(), Infallible> {
            match *self {}
        }
        fn transformation(&self) -> Transform {
            match *self {}
        }
        fn wait(&mut self, _: &SyncPoint) -> Result<(), Infallible> {
            match *self {}
        }
        fn finish(self) -> Result<SyncPoint, Infallible> {
            match self {}
        }
    }

    #[test]
    fn areas_must_lie_within_the_canvas() {
        let canvas = Canvas { width: 100, height: 50, pixels: Vec::new() };
        assert!(within(Area { left: 0, top: 0, width: 100, height: 50 }, &canvas));
        assert!(!within(Area { left: 1, top: 0, width: 100, height: 50 }, &canvas));
        assert!(!within(Area { left: 0, top: 0, width: 0, height: 50 }, &canvas));
        assert!(!within(Area { left: u32::MAX, top: 0, width: 2, height: 1 }, &canvas));
    }
}
