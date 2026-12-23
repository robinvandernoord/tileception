//! The protocol half of the browser handoff client.
//!
//! The page (`public/client.js`) owns the WebTransport stream and the
//! screen; this owns everything said over the stream. Bytes from the
//! stream go into `Connection::receive`, which returns what happened as
//! plain objects, and whatever is to be sent collects in
//! `Connection::output` for the page to write. Pictures of windows are put
//! together here and acknowledged at once, except those of a whole screen,
//! which the page acknowledges once drawn; it copies out the part that
//! changed. H.264 frames are put together here and decoded by the page
//! (WebCodecs).

use std::collections::HashMap;

use js_sys::{Array, Object, Reflect, Uint8Array, Uint8ClampedArray};
use serde::Serialize;
use tileception_handoff::{
    Area, Canvas, Channel, Features, Frames, Handshake, Hello, Incoming, MAX_MESSAGE, MIRROR, Message, PROTOCOL,
    Picture, PointerImage, VideoPart, cert, frame, unpack_pointer, web,
};
use wasm_bindgen::prelude::*;

/// The most bytes of one video frame collected before giving it up.
const LARGEST_FRAME: usize = 8 * 1024 * 1024;
/// Video frame buffer capacity to keep without shrinking.
const SPARE_FRAME: usize = 1024 * 1024;

/// The certificate hashes to offer at this time (`serverCertificateHashes`):
/// the previous, the current and the next week's.
#[wasm_bindgen(js_name = certificateHashes)]
pub fn certificate_hashes(unix_seconds: f64) -> Array {
    let unix = if unix_seconds.is_finite() && unix_seconds > 0.0 { unix_seconds as u64 } else { 0 };
    cert::hashes_around(unix).iter().map(|hash| JsValue::from(Uint8Array::from(&hash[..]))).collect()
}

/// The protocol this client speaks, to tell the user which version a
/// machine needs.
#[wasm_bindgen(js_name = protocolVersion)]
pub fn protocol_version() -> u32 {
    PROTOCOL
}

/// Whether this build reports a machine's answers to pings as `ping` events.
/// The page and this wasm are fetched separately and may come from different
/// releases: an older build takes the answers without a word, so a page that
/// waited for them would connect again and again.
#[wasm_bindgen(js_name = hearsAnswers)]
pub fn hears_answers() -> bool {
    true
}

/// Pairing codes are typed with spaces or dashes at times.
#[wasm_bindgen(js_name = cleanCode)]
pub fn clean_code(code: &str) -> String {
    web::clean_code(code)
}

enum State {
    /// Asked to pair; waiting for the machine to show a code.
    PairAsked,
    /// The code is on the machine's screen; waiting for the user to type it.
    PairReady {
        machine_first: Option<Vec<u8>>,
    },
    PairHandshake(Box<Handshake>),
    PairResult(Box<Channel>),
    /// A paired client's handshake.
    Handshake(Box<Handshake>),
    /// Waiting for the machine's hello.
    Hello(Box<Channel>),
    Open(Box<Channel>),
    Closed,
}

/// A window shown here: its picture so far.
#[derive(Default)]
struct Window {
    canvas: Canvas,
    /// What changed since the picture was last shown, tile by tile: the
    /// area that plays video is left out, and shown by the page's decoder.
    dirty: Vec<Area>,
    /// The parts of the video frame received so far.
    video: Vec<u8>,
    parts: u32,
    /// Size of the last complete frame in bytes.
    frame_len: usize,
}

impl Window {
    /// Clears the buffer for the next frame and releases excess capacity when
    /// frames become much smaller.
    fn clear_video(&mut self) {
        self.video.clear();
        self.parts = 0;
        if self.video.capacity() > SPARE_FRAME && self.video.capacity() > 4 * self.frame_len {
            self.video.shrink_to(self.frame_len * 2);
        }
    }
}

#[wasm_bindgen]
pub struct Connection {
    frames: Frames,
    output: Vec<u8>,
    state: State,
    /// Ours, sent once the handshake is done.
    hello: Hello,
    windows: HashMap<u64, Window>,
}

/// Everything goes wrong the same way for the page: the connection ends,
/// with a reason.
fn fail(reason: &str) -> JsError {
    JsError::new(reason)
}

fn set(object: &Object, key: &str, value: impl Into<JsValue>) {
    let _ = Reflect::set(object, &JsValue::from_str(key), &value.into());
}

fn event(kind: &str) -> Object {
    let object = Object::new();
    set(&object, "kind", kind);
    object
}

fn to_js(value: &impl Serialize) -> JsValue {
    let serializer = serde_wasm_bindgen::Serializer::new().serialize_maps_as_objects(true);
    value.serialize(&serializer).unwrap_or(JsValue::NULL)
}

fn area(area: Area) -> JsValue {
    to_js(&area)
}

fn hex(value: u64) -> String {
    format!("{value:016x}")
}

#[wasm_bindgen]
impl Connection {
    /// Asks the machine to pair, as `name` (what the machine shows).
    pub fn pair(name: &str) -> Connection {
        let mut connection = Connection::new(name, 0);
        connection.queue(&web::pair_request(name));
        connection.state = State::PairAsked;
        connection
    }

    /// Connects with the key from pairing. `features` is a `Features` bitmask
    /// (1: H.264 through WebCodecs, 2: screen mirroring,
    /// 4: being a screen of the machine).
    pub fn connect(client: &[u8], secret: &[u8], name: &str, features: u32) -> Result<Connection, JsError> {
        let client: web::ClientId = client.try_into().map_err(|_| fail("this machine's key is damaged"))?;
        if secret.len() != web::SECRET {
            return Err(fail("this machine's key is damaged"));
        }
        let mut connection = Connection::new(name, features);
        connection.hello.machine = web::peer_of(&client);
        let (handshake, first) = Handshake::start(secret, &web::client_context(&client), true);
        connection.queue(&first);
        connection.state = State::Handshake(Box::new(handshake));
        Ok(connection)
    }

    fn new(name: &str, features: u32) -> Connection {
        Connection {
            frames: Frames::default(),
            output: Vec::new(),
            state: State::Closed,
            hello: Hello { protocol: PROTOCOL, machine: 0, name: name.into(), features: Features(features) },
            windows: HashMap::new(),
        }
    }

    fn queue(&mut self, bytes: &[u8]) {
        if let Ok(framed) = frame(bytes) {
            self.output.extend_from_slice(&framed);
        }
    }

    /// The bytes to write to the stream now.
    pub fn output(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.output)
    }

    /// Whether the connection carries messages now.
    #[wasm_bindgen(getter)]
    pub fn open(&self) -> bool {
        matches!(self.state, State::Open(_))
    }

    /// Sends the pairing code the user typed, after the `ready` event.
    pub fn code(&mut self, code: &str) -> Result<(), JsError> {
        let State::PairReady { machine_first } = std::mem::replace(&mut self.state, State::Closed) else {
            return Err(fail("not pairing"));
        };
        let code = web::clean_code(code);
        let (mut handshake, first) = Handshake::start(code.as_bytes(), web::PAIR, true);
        self.queue(&first);
        // The machine's first frame may already be here.
        if let Some(theirs) = machine_first {
            let progress = handshake.receive(&theirs).map_err(|_| fail("refused"))?;
            if let Some(send) = progress.send {
                self.queue(&send);
            }
        }
        self.state = State::PairHandshake(Box::new(handshake));
        Ok(())
    }

    /// Bytes read from the stream: returns the events they make, in order.
    pub fn receive(&mut self, bytes: &[u8]) -> Result<Array, JsError> {
        self.frames.push(bytes);
        let events = Array::new();
        while let Some(frame) = self.frames.next_frame() {
            self.frame(&frame, &events)?;
        }
        Ok(events)
    }

    fn frame(&mut self, frame: &[u8], events: &Array) -> Result<(), JsError> {
        match std::mem::replace(&mut self.state, State::Closed) {
            State::PairAsked => {
                if frame != web::PAIR_READY {
                    return Err(fail("refused"));
                }
                self.state = State::PairReady { machine_first: None };
                events.push(&event("ready"));
            }
            State::PairReady { machine_first: None } => {
                self.state = State::PairReady { machine_first: Some(frame.to_vec()) };
            }
            State::PairReady { machine_first: Some(_) } => return Err(fail("refused")),
            State::PairHandshake(mut handshake) => {
                // A wrong code fails here, or the machine just hangs up.
                let progress = handshake.receive(frame).map_err(|_| fail("wrong code"))?;
                if let Some(send) = progress.send {
                    self.queue(&send);
                }
                self.state = match progress.channel {
                    Some(channel) => State::PairResult(Box::new(channel)),
                    None => State::PairHandshake(handshake),
                };
            }
            State::PairResult(mut channel) => {
                let plain = channel.open_bytes(frame).map_err(|_| fail("wrong code"))?;
                let paired = web::Paired::decode(&plain).ok_or_else(|| fail("refused"))?;
                let paired_event = event("paired");
                set(&paired_event, "client", Uint8Array::from(&paired.client[..]));
                set(&paired_event, "secret", Uint8Array::from(&paired.secret[..]));
                set(&paired_event, "machine", hex(paired.machine));
                set(&paired_event, "name", paired.name.as_str());
                events.push(&paired_event);
            }
            State::Handshake(mut handshake) => {
                let progress = handshake.receive(frame).map_err(|_| fail("refused"))?;
                if let Some(send) = progress.send {
                    self.queue(&send);
                }
                self.state = match progress.channel {
                    Some(mut channel) => {
                        let hello = channel.seal_hello(&self.hello).map_err(|error| fail(&error.to_string()))?;
                        self.queue(&hello);
                        State::Hello(Box::new(channel))
                    }
                    None => State::Handshake(handshake),
                };
            }
            State::Hello(mut channel) => {
                let hello = channel.open_hello(frame).map_err(|_| fail("refused"))?;
                let hello_event = event("hello");
                set(&hello_event, "name", hello.name.as_str());
                set(&hello_event, "machine", hex(hello.machine));
                set(&hello_event, "protocol", hello.protocol);
                set(&hello_event, "features", hello.features.0);
                set(&hello_event, "compatible", hello.protocol == PROTOCOL);
                events.push(&hello_event);
                if hello.protocol != PROTOCOL {
                    return Ok(());
                }
                self.state = State::Open(channel);
            }
            State::Open(mut channel) => {
                let incoming = channel.open(frame).map_err(|_| fail("damaged message"));
                self.state = State::Open(channel);
                match incoming? {
                    Incoming::Message(message) => self.message(message, events),
                    // A machine that answers pings shows with each that it
                    // still hears this page.
                    Incoming::Ping => {
                        events.push(&event("ping"));
                    }
                }
            }
            State::Closed => return Err(fail("closed")),
        }
        Ok(())
    }

    fn message(&mut self, message: Message, events: &Array) {
        match message {
            Message::WindowPicture(picture) => self.picture(&picture, events),
            Message::WindowVideo(part) => self.video(&part, events),
            Message::WindowCursor { window, image } => {
                let cursor = event("cursor");
                set(&cursor, "window", window as f64);
                match image {
                    PointerImage::Default => set(&cursor, "image", "default"),
                    PointerImage::Hidden => set(&cursor, "image", "hidden"),
                    PointerImage::Picture { width, height, hotspot, scale, pixels } => {
                        let Some(rgba) = unpack_pointer(width, height, scale, &pixels) else { return };
                        let image = Object::new();
                        set(&image, "width", width);
                        set(&image, "height", height);
                        set(&image, "hotspot", to_js(&hotspot));
                        set(&image, "scale", scale);
                        set(&image, "pixels", Uint8ClampedArray::from(&rgba[..]));
                        set(&cursor, "image", image);
                    }
                }
                events.push(&cursor);
            }
            Message::WindowGone { window } => {
                self.windows.remove(&window);
                let gone = event("message");
                set(&gone, "message", to_js(&Message::WindowGone { window }));
                events.push(&gone);
            }
            Message::Data { request, bytes } => {
                let data = event("data");
                set(&data, "request", request as f64);
                set(&data, "bytes", Uint8Array::from(&bytes[..]));
                events.push(&data);
            }
            message => {
                let other = event("message");
                set(&other, "message", to_js(&message));
                events.push(&other);
            }
        }
    }

    /// Paints one part of a picture. The last part tells the page what
    /// changed, and tells the machine that it may send the next picture.
    fn picture(&mut self, picture: &Picture, events: &Array) {
        let window = self.windows.entry(picture.window).or_default();
        let resized = (window.canvas.width, window.canvas.height) != (picture.width, picture.height);
        if !window.canvas.paint(picture) {
            return;
        }
        // Mark only the received tiles as dirty. Redrawing empty regions of the
        // tile canvas could cover video.
        if resized {
            window.dirty.clear();
        }
        window.dirty.extend(picture.tiles.iter().map(|tile| Area {
            left: tile.left,
            top: tile.top,
            width: tile.width,
            height: tile.height,
        }));
        if !picture.last {
            return;
        }
        let shown = event("picture");
        set(&shown, "window", picture.window as f64);
        set(&shown, "width", picture.width);
        set(&shown, "height", picture.height);
        set(&shown, "scale", picture.scale);
        set(&shown, "body", area(picture.body));
        set(&shown, "popups", to_js(&picture.popups));
        set(&shown, "grab", picture.grab);
        set(&shown, "serial", picture.serial as f64);
        set(&shown, "dirty", to_js(&std::mem::take(&mut window.dirty)));
        events.push(&shown);
        // The page says itself when it has drawn the machine's screen, so
        // that the machine knows of a page that shows nothing.
        if picture.window == MIRROR {
            return;
        }
        let ack = Message::WindowAck { window: picture.window, serial: picture.serial };
        let _ = self.seal(&ack);
    }

    /// Collects the parts of a video frame; the page decodes it whole.
    fn video(&mut self, part: &VideoPart, events: &Array) {
        let window = self.windows.entry(part.window).or_default();
        if part.index == 0 {
            window.clear_video();
        }
        if part.index != window.parts || window.video.len() + part.data.len() > LARGEST_FRAME {
            window.clear_video();
            let lost = event("videolost");
            set(&lost, "window", part.window as f64);
            events.push(&lost);
            return;
        }
        window.video.extend_from_slice(&part.data);
        window.parts += 1;
        if !part.last {
            return;
        }
        let frame = event("video");
        set(&frame, "window", part.window as f64);
        set(&frame, "width", part.width);
        set(&frame, "height", part.height);
        set(&frame, "area", area(part.area));
        set(&frame, "key", part.start);
        set(&frame, "data", Uint8Array::from(&window.video[..]));
        events.push(&frame);
        window.frame_len = window.video.len();
        window.clear_video();
    }

    /// RGBA of a part of a window's picture, to put on the page.
    pub fn pixels(&self, window: f64, left: u32, top: u32, width: u32, height: u32) -> Option<Uint8ClampedArray> {
        let canvas = &self.windows.get(&(window as u64))?.canvas;
        if left.checked_add(width)? > canvas.width || top.checked_add(height)? > canvas.height || width == 0 {
            return None;
        }
        let stride = canvas.width as usize * 4;
        let row = width as usize * 4;
        let mut out = Vec::with_capacity(row * height as usize);
        for line in top as usize..(top + height) as usize {
            let start = line * stride + left as usize * 4;
            out.extend_from_slice(&canvas.pixels[start..start + row]);
        }
        Some(Uint8ClampedArray::from(&out[..]))
    }

    /// Sends a message, given as the page builds it (serde's shape of
    /// `Message`).
    pub fn send(&mut self, message: JsValue) -> Result<(), JsError> {
        let message: Message =
            serde_wasm_bindgen::from_value(message).map_err(|error| fail(&format!("not a message: {error}")))?;
        self.seal(&message)
    }

    /// Sends clipboard or file bytes in answer to a request.
    pub fn data(&mut self, request: f64, bytes: &[u8]) -> Result<(), JsError> {
        for chunk in bytes.chunks(tileception_handoff::CHUNK) {
            self.seal(&Message::Data { request: request as u64, bytes: chunk.to_vec() })?;
        }
        Ok(())
    }

    /// Tells the machine the connection is alive. Call every two seconds.
    pub fn ping(&mut self) -> Result<(), JsError> {
        let State::Open(channel) = &mut self.state else { return Ok(()) };
        let sealed = channel.seal_ping().map_err(|error| fail(&error.to_string()))?;
        self.queue(&sealed);
        Ok(())
    }

    fn seal(&mut self, message: &Message) -> Result<(), JsError> {
        let State::Open(channel) = &mut self.state else { return Err(fail("not connected")) };
        let sealed = channel.seal(message).map_err(|error| fail(&error.to_string()))?;
        if sealed.len() > MAX_MESSAGE {
            return Err(fail("message too large"));
        }
        self.queue(&sealed);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn whole_frame(window: &mut Window, len: usize) {
        window.video.resize(len, 0);
        window.frame_len = len;
        window.clear_video();
    }

    #[test]
    fn a_large_video_frame_s_room_is_given_back() {
        let mut window = Window::default();
        whole_frame(&mut window, LARGEST_FRAME);
        // Keep the capacity in case the next frame is just as large.
        assert!(window.video.capacity() >= LARGEST_FRAME);
        whole_frame(&mut window, LARGEST_FRAME / 2);
        assert!(window.video.capacity() >= LARGEST_FRAME);
        whole_frame(&mut window, 50_000);
        assert!((100_000..SPARE_FRAME).contains(&window.video.capacity()));
        // An abandoned frame does not predict the next frame's size.
        window.video.resize(LARGEST_FRAME, 0);
        window.parts = 3;
        window.clear_video();
        assert_eq!((window.video.len(), window.parts), (0, 0));
        assert!((100_000..SPARE_FRAME).contains(&window.video.capacity()));
    }

    #[test]
    fn a_small_video_buffer_is_kept() {
        let mut window = Window::default();
        whole_frame(&mut window, SPARE_FRAME / 2);
        let capacity = window.video.capacity();
        whole_frame(&mut window, 100);
        assert_eq!(window.video.capacity(), capacity);
    }
}
