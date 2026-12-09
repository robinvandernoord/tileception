//! The part of a window that plays video, sent as H.264 instead of tiles.
//!
//! Tiles are exact but a moving picture does not compress as tiles: every
//! frame is sent nearly whole. A video codec sends it for a fraction of
//! that, at the price of small errors that text would show. So a window is
//! sent as tiles, and only an area found to play video (`detect`) goes
//! through the codec (`codec`), and is sent once more as tiles as soon as
//! it stands still. Both machines need the codec's library; `Sender` and
//! `Receiver` exist only where it loaded.

pub mod codec;
pub mod colour;
pub mod detect;
