//! What machines say to each other once a connection is secured.

use serde::{Deserialize, Serialize};

use crate::picture::Area;

/// Bumped whenever a message changes shape; machines on different versions
/// refuse each other instead of misreading.
pub const PROTOCOL: u32 = 10;

/// Clipboard contents travel in pieces of at most this many bytes.
pub const CHUNK: usize = 32 * 1024;

/// The most compressed tile bytes one picture message carries.
pub const PICTURE_BUDGET: usize = 60 * 1024;

/// The most popups a picture lists; any more are drawn but not told apart.
pub const MAX_POPUPS: usize = 16;

/// Which selection a clipboard message is about.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Target {
    /// Copy and paste.
    Clipboard,
    /// Select and middle-click.
    Primary,
}

/// One scroll step, as the pointer reported it.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Default)]
pub struct Scroll {
    /// From a touchpad (true) rather than a wheel or knob.
    pub finger: bool,
    pub horizontal: Option<f64>,
    pub vertical: Option<f64>,
    pub horizontal_v120: Option<f64>,
    pub vertical_v120: Option<f64>,
}

/// A rectangle of a window's picture, its RGBA rows compressed with LZ4
/// (the uncompressed size first).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Tile {
    pub left: u32,
    pub top: u32,
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// Part of a new picture of a window shown on another machine: only what
/// changed since the last one, spread over messages that fit the wire.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Picture {
    pub window: u64,
    pub serial: u64,
    /// The whole picture, in pixels.
    pub width: u32,
    pub height: u32,
    /// Pixels per logical pixel on the owner.
    pub scale: f64,
    /// Where the window itself is in the picture. The rest is its menus
    /// and other popups reaching past it, each listed in `popups`.
    pub body: Area,
    pub popups: Vec<Area>,
    /// One of its X11 menus is open and holds the pointer: until it closes,
    /// the pointer goes to the window wherever it is, so that a click beside
    /// the menu closes it.
    pub grab: bool,
    pub tiles: Vec<Tile>,
    /// The picture is complete with this part.
    pub last: bool,
}

/// What a machine can do beyond what every machine of this `PROTOCOL` does,
/// one bit each. It follows the hello, where machines from before it read
/// nothing, so they keep working and are taken to have none. Anything that
/// depends on a feature is sent only to machines that said they have it.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Features(pub u32);

impl Features {
    /// Reads H.264 for the part of a window that plays video
    /// (`WindowVideo`), and asks for a key frame with `WindowVideoLost`.
    pub const VIDEO: Features = Features(1);
    /// Shows another machine's whole screen, and lets its own be shown:
    /// takes `Mirror`, `ScreenGesture` and the `MIRROR` window.
    pub const MIRROR: Features = Features(2);
    /// A browser that says this is one more screen of the machine while it
    /// extends it: the machine makes an output of the page's size and shows
    /// it as the `MIRROR` window. A machine that says this makes one, and
    /// takes `WindowTouch`.
    pub const SCREEN: Features = Features(4);
    /// Shows one window of another machine that stays in use there: takes
    /// `WindowMirrored`. A machine that says this shares one that way, and
    /// takes `Unmirror`.
    pub const WINDOW_MIRROR: Features = Features(8);

    pub fn has(self, feature: Features) -> bool {
        self.0 & feature.0 == feature.0
    }

    #[must_use]
    pub fn with(self, feature: Features) -> Features {
        Features(self.0 | feature.0)
    }
}

/// Part of one H.264 frame for the area of a window's picture that plays
/// video. The parts of a frame come in order, before the tiles of the same
/// picture, whose last message shows both.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct VideoPart {
    pub window: u64,
    /// The whole picture, in pixels, as in `Picture`.
    pub width: u32,
    pub height: u32,
    /// Where in the picture the frame goes. Its edges are even.
    pub area: Area,
    /// The frame is a key frame: decoding starts afresh with it.
    pub start: bool,
    /// Which part of the frame this is, from 0.
    pub index: u32,
    /// The frame is complete with this part.
    pub last: bool,
    pub data: Vec<u8>,
}

/// Everything the compositor sends and receives. Pointer positions crossing
/// an edge are fractions along that edge, so screens need not match in size.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub enum Message {
    /// The sender placed this machine at one of its edges.
    Arranged,
    /// The sender dismissed the prompt or ended the arrangement.
    Dismissed,
    /// The sender's input now goes here, entering at this point of the edge.
    Enter {
        along: f64,
    },
    /// The pointer left here towards the sender: its input is its own again.
    Return {
        along: f64,
    },
    /// The sender stopped sending input (its return-home shortcut, a lock):
    /// release whatever it still holds.
    Leave,
    Motion {
        right: f64,
        down: f64,
    },
    Button {
        button: u32,
        pressed: bool,
    },
    Scroll(Scroll),
    /// A key by its evdev code; the receiver's keymap decides what it types.
    Key {
        key: u32,
        pressed: bool,
    },
    /// Modifiers already held when the pointer crossed. These establish
    /// keyboard state without arming modifier-only tap bindings.
    CarriedModifiers {
        keys: Vec<u32>,
    },
    /// What the sender offers to paste; no types means nothing.
    Selection {
        target: Target,
        version: u64,
        mime_types: Vec<String>,
    },
    /// Asks for the contents of an offered selection.
    Fetch {
        request: u64,
        target: Target,
        version: u64,
        mime_type: String,
    },
    /// Asks for the files an offered selection names (it offers them as
    /// `text/uri-list`), copied over: answered as `DragFiles` is.
    FetchFiles {
        request: u64,
        target: Target,
        version: u64,
    },
    Data {
        request: u64,
        bytes: Vec<u8>,
    },
    /// The last piece of a fetch, or its failure.
    DataEnd {
        request: u64,
        failed: bool,
    },
    /// The sender locked: sharing pauses until someone resumes it.
    Paused,
    /// Sharing goes on again after a pause.
    Resumed,
    /// Sent right after `Enter` or `Return` when the pointer left during a
    /// colour pick: the pick carries on where the pointer arrived.
    PickColour,
    /// One of the sender's windows comes here, dragged by the pointer that
    /// follows: held at `grab` (fractions of its size) with `button` down.
    /// Without a button it just opens here: a dialog of one of the sender's
    /// windows shown here. Windows are known by the number their owner gives
    /// them.
    WindowShown {
        window: u64,
        title: String,
        app_id: String,
        width: u32,
        height: u32,
        grab: (f64, f64),
        button: u32,
        /// It floats, as a dialog does, instead of tiling.
        float: bool,
    },
    /// The window's title or app changed.
    WindowInfo {
        window: u64,
        title: String,
        app_id: String,
    },
    WindowPicture(Picture),
    /// The window closed, or its owner took it back.
    WindowGone {
        window: u64,
    },
    /// The window's program asked to be moved (its title bar was dragged):
    /// the pointer holding it there drags it.
    WindowMove {
        window: u64,
    },
    /// A picture arrived; the owner may send the next.
    WindowAck {
        window: u64,
        serial: u64,
    },
    /// The size the window's place has, in logical pixels, and the screen
    /// around it, which its menus should stay on.
    WindowSize {
        window: u64,
        width: u32,
        height: u32,
        room: Room,
    },
    /// What the pointer looks like over the window, as its program set it.
    WindowCursor {
        window: u64,
        image: PointerImage,
    },
    /// The pointer over the window, in logical pixels from its top left.
    WindowPointer {
        window: u64,
        across: f64,
        down: f64,
    },
    WindowButton {
        window: u64,
        button: u32,
        pressed: bool,
    },
    WindowScroll {
        window: u64,
        scroll: Scroll,
    },
    /// The pointer left the window.
    WindowLeave {
        window: u64,
    },
    /// Whether the window has the keyboard where it is shown.
    WindowFocus {
        window: u64,
        focused: bool,
    },
    WindowKey {
        window: u64,
        key: u32,
        pressed: bool,
    },
    /// Someone closed the window where it is shown.
    WindowClose {
        window: u64,
    },
    /// The window is dragged back to its owner, held as in `WindowShown`.
    /// Without a button, it simply goes home.
    WindowBack {
        window: u64,
        grab: (f64, f64),
        button: u32,
    },
    /// Sent whenever the machines link: the sender's windows that were
    /// shown here when the connection was lost and are still meant to be.
    /// They pick up where they were; the sender's other windows still
    /// waiting here are gone.
    WindowsResumed {
        windows: Vec<Resumed>,
    },
    /// A program on the sender is dragging something (drag and drop), and
    /// the receiver carries the drag on: sent just before `Enter` or
    /// `Return` when it comes along with the pointer, or when a program in
    /// one of the sender's windows shown on the receiver started it with
    /// the receiver's pointer. The `button` holds it. With `into`, it is
    /// over one of the receiver's own windows shown on the sender instead
    /// (the receiver's number for it), moved there by `WindowPointer`, let
    /// go of by `WindowButton` and taken back by `WindowLeave`.
    DragStart {
        drag: u64,
        mime_types: Vec<String>,
        button: u32,
        preview: DragPreview,
        into: Option<u64>,
    },
    /// What a drag carries became known after it started.
    DragUpdate {
        drag: u64,
        preview: DragPreview,
    },
    /// It was dropped on a program here, which wants it in this type:
    /// answered with `Data` and `DataEnd`, as a paste is.
    DragFetch {
        request: u64,
        drag: u64,
        mime_type: String,
    },
    /// It was dropped as files (`text/uri-list`), which have to be copied
    /// over first: answered with a `DragFile` or `DragLink` per entry, each
    /// file's contents in `Data` after its `DragFile`, then `DataEnd`.
    DragFiles {
        request: u64,
        drag: u64,
    },
    /// A file (its `Data` follows) or folder, by its path within what was
    /// dragged or copied, parts separated by `/`.
    DragFile {
        request: u64,
        path: String,
        directory: bool,
    },
    /// An entry that is not a local file, such as a web address, as it is.
    DragLink {
        request: u64,
        uri: String,
    },
    /// The drag is over where it went (dropped or not), or its program on
    /// the sender gave it up.
    DragEnd {
        drag: u64,
    },
    /// The size of the room windows have on the sender's screen at the edge
    /// it was linked at, in logical pixels: its stand-in on the receiver's X
    /// screen gets it.
    ScreenSize {
        width: u32,
        height: u32,
    },
    /// How long the part of the edge linked to the receiver is where the
    /// pointer crosses, in the sender's logical pixels: less than the whole
    /// edge where another of its screens lies beyond, 0 while none is free.
    /// `Enter` and `Return` give fractions of the receiver's part.
    Span {
        length: f64,
    },
    /// The keyboard layout the sender's keys (`Key`, `WindowKey`) are typed
    /// with from now on.
    Keymap(Keymap),
    /// Only to machines with `Features::VIDEO`.
    WindowVideo(VideoPart),
    /// A video frame of the window could not be shown: the next one has to
    /// be a key frame. Only from machines with `Features::VIDEO`.
    WindowVideoLost {
        window: u64,
    },
    /// Only to browsers, which have no edges to choose: the edge of the
    /// sender's screen it placed the browser at, sent once both are
    /// placed. The pointer returns through the browser's opposite edge.
    Placed {
        side: Side,
    },
    /// Only to machines with `Features::MIRROR`: the sender wants to see
    /// the receiver's screen (`wanted`), or no longer. The screen comes as the
    /// window `MIRROR`, which its `WindowSize` and `WindowPointer` measure
    /// in the picture's pixels instead of logical ones. A browser asking
    /// this changes how it is shared from now on: mirroring instead of
    /// extending the screen, or back.
    Mirror {
        wanted: bool,
    },
    /// Only to machines with `Features::MIRROR`, from one that sees its
    /// screen: fingers on the viewer's touchscreen made a gesture, to run as
    /// the receiver's own touchscreen runs it.
    ScreenGesture {
        fingers: u8,
        gesture: Gesture,
    },
    /// Only to machines with `Features::SCREEN`, about the `MIRROR` window: a
    /// finger on the viewer's touchscreen, in the picture's pixels. It
    /// reaches programs as touch, and Tileception as on its own touchscreen.
    WindowTouch {
        window: u64,
        contact: u32,
        phase: TouchPhase,
        across: f64,
        down: f64,
    },
    /// Only to browsers with `Features::WINDOW_MIRROR`: one of the sender's
    /// windows is shown there while it stays where it is here. Sent again
    /// when any of this changes; `WindowGone` ends it. Unlike a window from
    /// `WindowShown`, its picture holds its menus and dialogs too, and
    /// `WindowSize`, `WindowPointer` and `WindowTouch` measure in the
    /// picture's pixels, as with `MIRROR`: a `WindowSize` sizes the
    /// picture, never the window.
    WindowMirrored {
        window: u64,
        title: String,
        app_id: String,
        /// The window's own size, in logical pixels.
        width: u32,
        height: u32,
        /// It shows on no screen of the sender now, so its program may have
        /// stopped drawing.
        hidden: bool,
    },
    /// Only to machines with `Features::WINDOW_MIRROR`: the viewer no longer
    /// wants to see this mirrored window.
    Unmirror {
        window: u64,
    },
}

/// What a finger on a touchscreen did.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum TouchPhase {
    Down,
    Move,
    Up,
    /// The viewer's system took every finger away.
    Cancel,
}

/// A gesture of several fingers on a touchscreen, once it is clear which.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gesture {
    SwipeLeft,
    SwipeRight,
    SwipeUp,
    SwipeDown,
    PinchIn,
    PinchOut,
}

/// The number of the window that is a machine's whole screen, shown on a
/// machine that asked with `Mirror`. Window numbers are a machine's own
/// window ids, which never come near it. The largest whole number a
/// browser's JavaScript holds exactly.
pub const MIRROR: u64 = (1 << 53) - 1;

/// An edge of a screen.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
    Top,
    Bottom,
}

/// A keyboard layout, by xkb's names, and which of its layouts is active
/// (as with `layout = "us,nl"`, where 1 types Dutch).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
pub struct Keymap {
    pub model: String,
    pub layout: String,
    pub variant: String,
    pub options: Option<String>,
    pub active: u32,
}

impl Keymap {
    /// Whether both are the same keymap, whichever of its layouts is active.
    pub fn same_names(&self, other: &Keymap) -> bool {
        self.model == other.model
            && self.layout == other.layout
            && self.variant == other.variant
            && self.options == other.options
    }
}

/// What a drag carries, for showing by the pointer.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
pub struct DragPreview {
    /// The first item's name, or the start of the text.
    pub label: String,
    /// How many items: files, or 1.
    pub count: u32,
    /// What kind of thing it is.
    pub kind: DragKind,
    /// A small picture of the first item, packed with `pack_rgba`.
    pub thumbnail: Option<Thumbnail>,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DragKind {
    Files,
    Folder,
    Text,
    Image,
    Link,
    #[default]
    Other,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Thumbnail {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// A screen's rectangle in logical pixels from a window's top left.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Room {
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
}

/// What the pointer looks like.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub enum PointerImage {
    /// The usual arrow.
    Default,
    Hidden,
    /// A picture the program drew, RGBA rows compressed with LZ4, with the
    /// point that is the pointer's position, in its pixels.
    Picture {
        width: u32,
        height: u32,
        hotspot: (u32, u32),
        /// Pixels per logical pixel on the owner.
        scale: f64,
        pixels: Vec<u8>,
    },
}

/// A window shown on another machine before a connection was lost.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Resumed {
    pub window: u64,
    pub title: String,
    pub app_id: String,
}

/// Messages of the connection itself, around the compositor's.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub(crate) enum Frame {
    Hello { protocol: u32, machine: u64, name: String },
    Ping,
    App(Message),
}

pub(crate) fn encode(frame: &Frame) -> Result<Vec<u8>, postcard::Error> {
    postcard::to_stdvec(frame)
}

pub(crate) fn decode(bytes: &[u8]) -> Result<Frame, postcard::Error> {
    postcard::from_bytes(bytes)
}

/// A hello with this machine's features after it.
pub(crate) fn encode_hello(hello: &Frame, features: Features) -> Result<Vec<u8>, postcard::Error> {
    let mut bytes = encode(hello)?;
    bytes.extend(postcard::to_stdvec(&features)?);
    Ok(bytes)
}

/// A received hello and the features after it: none from a machine that
/// sends no features.
pub(crate) fn decode_hello(bytes: &[u8]) -> Result<(Frame, Features), postcard::Error> {
    let (frame, rest) = postcard::take_from_bytes::<Frame>(bytes)?;
    let features = if rest.is_empty() { Features::default() } else { postcard::from_bytes(rest).unwrap_or_default() };
    Ok((frame, features))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        let frames = [
            Frame::Hello { protocol: PROTOCOL, machine: 7, name: "desk".into() },
            Frame::Ping,
            Frame::App(Message::Motion { right: -1.5, down: 2.25 }),
            Frame::App(Message::Selection {
                target: Target::Primary,
                version: 3,
                mime_types: vec!["text/plain;charset=utf-8".into()],
            }),
            Frame::App(Message::Data { request: 1, bytes: vec![0; CHUNK] }),
            Frame::App(Message::PickColour),
            Frame::App(Message::Span { length: 1080.0 }),
            Frame::App(Message::Keymap(Keymap {
                model: "pc105".into(),
                layout: "us,de".into(),
                variant: ",nodeadkeys".into(),
                options: Some("grp:alt_shift_toggle".into()),
                active: 1,
            })),
            Frame::App(Message::WindowMirrored {
                window: 7,
                title: "notes".into(),
                app_id: "org.example.Notes".into(),
                width: 640,
                height: 480,
                hidden: true,
            }),
            Frame::App(Message::Unmirror { window: 7 }),
        ];
        for frame in frames {
            let bytes = encode(&frame).expect("encodes");
            assert_eq!(decode(&bytes).expect("decodes"), frame);
        }
    }

    #[test]
    fn a_full_picture_part_fits_one_noise_message() {
        let tile = |pixels| Tile { left: u32::MAX, top: u32::MAX, width: u32::MAX, height: u32::MAX, pixels };
        let picture = Picture {
            window: u64::MAX,
            serial: u64::MAX,
            width: u32::MAX,
            height: u32::MAX,
            scale: 1.5,
            body: Area { left: u32::MAX, top: u32::MAX, width: u32::MAX, height: u32::MAX },
            popups: vec![Area { left: u32::MAX, top: u32::MAX, width: u32::MAX, height: u32::MAX }; MAX_POPUPS],
            grab: true,
            tiles: vec![tile(vec![0xff; PICTURE_BUDGET / 2]), tile(vec![0xff; PICTURE_BUDGET / 2])],
            last: true,
        };
        let bytes = encode(&Frame::App(Message::WindowPicture(picture))).expect("encodes");
        assert!(bytes.len() + crate::secure::TAG <= crate::secure::MAX_MESSAGE);
    }

    #[test]
    fn a_full_video_part_fits_one_noise_message() {
        let part = VideoPart {
            window: u64::MAX,
            width: u32::MAX,
            height: u32::MAX,
            area: Area { left: u32::MAX, top: u32::MAX, width: u32::MAX, height: u32::MAX },
            start: true,
            index: u32::MAX,
            last: true,
            data: vec![0xff; PICTURE_BUDGET],
        };
        let frame = Frame::App(Message::WindowVideo(part));
        let bytes = encode(&frame).expect("encodes");
        assert!(bytes.len() + crate::secure::TAG <= crate::secure::MAX_MESSAGE);
        assert_eq!(decode(&bytes).expect("decodes"), frame);
    }

    #[test]
    fn features_follow_the_hello_where_older_machines_do_not_look() {
        let hello = Frame::Hello { protocol: PROTOCOL, machine: 7, name: "desk".into() };
        let bytes = encode_hello(&hello, Features::VIDEO).expect("encodes");
        // A machine from before features reads the hello it always did.
        assert_eq!(decode(&bytes).expect("decodes"), hello);
        assert_eq!(decode_hello(&bytes).expect("decodes"), (hello.clone(), Features::VIDEO));
        // And its own hello, with nothing after it, says it has none.
        let old = encode(&hello).expect("encodes");
        assert_eq!(decode_hello(&old).expect("decodes"), (hello, Features::default()));
    }

    #[test]
    fn features_not_known_yet_are_carried_and_ignored() {
        let later = Features(0b1100).with(Features::VIDEO);
        assert!(later.has(Features::VIDEO));
        assert!(!Features(0b1100).has(Features::VIDEO));
        assert!(!Features::default().has(Features::VIDEO));
    }

    #[test]
    fn the_messages_older_machines_know_keep_their_numbers() {
        // New messages go at the end: an older machine of this protocol
        // must read everything it is sent as before.
        let keymap = encode(&Frame::App(Message::Keymap(Keymap::default()))).expect("encodes");
        let lost = encode(&Frame::App(Message::WindowVideoLost { window: 0 })).expect("encodes");
        assert_eq!(keymap[..2], [2, 44]);
        assert_eq!(lost[..2], [2, 46]);
        let placed = encode(&Frame::App(Message::Placed { side: Side::Left })).expect("encodes");
        assert_eq!(placed[..2], [2, 47]);
        let mirror = encode(&Frame::App(Message::Mirror { wanted: true })).expect("encodes");
        assert_eq!(mirror, [2, 48, 1]);
        let gesture =
            encode(&Frame::App(Message::ScreenGesture { fingers: 3, gesture: Gesture::PinchIn })).expect("encodes");
        assert_eq!(gesture, [2, 49, 3, 4]);
        let unmirror = encode(&Frame::App(Message::Unmirror { window: 7 })).expect("encodes");
        assert_eq!(unmirror, [2, 52, 7]);
    }

    #[test]
    fn the_mirror_window_is_no_window_id() {
        // Window ids count up from 1; the mirror stays out of their way and
        // is still a number a browser reads exactly.
        assert_eq!(MIRROR, 9_007_199_254_740_991);
        assert_eq!(MIRROR as f64 as u64, MIRROR);
        assert!(Features::default().with(Features::MIRROR).has(Features::MIRROR));
        assert!(!Features::VIDEO.has(Features::MIRROR));
    }

    #[test]
    fn a_full_chunk_fits_one_noise_message() {
        let frame = Frame::App(Message::Data { request: u64::MAX, bytes: vec![0xff; CHUNK] });
        let bytes = encode(&frame).expect("encodes");
        assert!(bytes.len() + crate::secure::TAG <= crate::secure::MAX_MESSAGE);
    }
}
