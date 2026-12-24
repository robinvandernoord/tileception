//! Sharing one mouse, keyboard, clipboard and windows between Tileception
//! machines, and with browsers.
//!
//! No Smithay here: the compositor decides what input and selections mean,
//! this crate carries them. Machines find each other with mDNS (or fixed
//! addresses), prove they know the same passphrase without revealing it, and
//! talk over an encrypted TCP connection. Browsers connect over WebTransport
//! with a key of their own (`web`).
//!
//! Without its default features the crate is the protocol alone, with no
//! I/O, which the browser client builds for wasm.

#[cfg(feature = "web")]
mod bridge;
#[cfg(feature = "cert")]
pub mod cert;
mod held;
mod picture;
mod secure;
#[cfg(feature = "service")]
#[cfg_attr(not(feature = "web"), allow(dead_code, reason = "only the bridge brings browsers in"))]
mod service;
#[cfg(all(test, feature = "service"))]
mod timing;
#[cfg(feature = "service")]
pub mod video;
pub mod web;
mod wire;

pub use held::{Held, Released, Source};
pub use picture::{
    Area, Canvas, Header, Shown, changes, cut, pack, pack_pointer, pack_thumbnail, unpack_pointer, unpack_rgba,
};
pub use secure::{
    Channel, Error as HandshakeError, Frames, Handshake, Hello, Incoming, MAGIC, MAX_MESSAGE, Progress, frame,
};
#[cfg(feature = "service")]
pub use service::{DEFAULT_PORT, Event, Messenger, PeerId, Service, Settings, WebClient, WebSettings, random_id};
pub use wire::{
    CHUNK, DragKind, DragPreview, Features, Gesture, Keymap, MAX_POPUPS, MIRROR, Message, PICTURE_BUDGET, PROTOCOL,
    Picture, PointerImage, Resumed, Room, Scroll, Side, Target, Thumbnail, Tile, TouchPhase, VideoPart,
};
