//! Window pictures over the wire: the changed parts of a picture are cut
//! into tiles, compressed and packed into messages that fit one encrypted
//! frame, and put back together on the other side.

use serde::{Deserialize, Serialize};

use crate::wire::{MAX_POPUPS, PICTURE_BUDGET, Picture, PointerImage, Thumbnail, Tile};

/// Tiles are at most this big, so a tile always fits a message even when it
/// does not compress at all.
const TILE_WIDTH: u32 = 128;
const TILE_HEIGHT: u32 = 64;

/// The most a tile adds to a message besides its pixels: four numbers and
/// the pixels' length, each at most five bytes encoded.
const TILE_OVERHEAD: usize = 25;

/// The largest picture accepted, in pixels on a side.
const LARGEST: u32 = 16384;

/// A rectangle of a picture, in pixels.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Area {
    pub left: u32,
    pub top: u32,
    pub width: u32,
    pub height: u32,
}

/// What a picture message is about besides its tiles.
#[derive(Debug, Clone, PartialEq)]
pub struct Header {
    pub window: u64,
    pub serial: u64,
    pub width: u32,
    pub height: u32,
    pub scale: f64,
    /// The window itself and its popups, in the picture.
    pub body: Area,
    pub popups: Vec<Area>,
    /// One of its X11 menus is open and holds the pointer.
    pub grab: bool,
}

/// The messages that carry the `changed` areas of an RGBA picture. There is
/// always at least one, the last marked so; it may carry no tiles.
pub fn pack(header: &Header, pixels: &[u8], changed: &[Area]) -> Vec<Picture> {
    let popups: Vec<Area> = header.popups.iter().take(MAX_POPUPS).copied().collect();
    let message = |tiles: Vec<Tile>, last| Picture {
        window: header.window,
        serial: header.serial,
        width: header.width,
        height: header.height,
        scale: header.scale,
        body: header.body,
        popups: popups.clone(),
        grab: header.grab,
        tiles,
        last,
    };
    let mut messages = Vec::new();
    let mut tiles = Vec::new();
    let mut size = 0;
    for area in changed {
        for tile in cut(*area, header.width, header.height) {
            let compressed = compress(pixels, header.width, tile);
            let cost = compressed.len() + TILE_OVERHEAD;
            if size + cost > PICTURE_BUDGET && !tiles.is_empty() {
                messages.push(message(std::mem::take(&mut tiles), false));
                size = 0;
            }
            size += cost;
            tiles.push(Tile {
                left: tile.left,
                top: tile.top,
                width: tile.width,
                height: tile.height,
                pixels: compressed,
            });
        }
    }
    messages.push(message(tiles, true));
    messages
}

/// An area clipped to the picture and cut into tiles.
fn cut(area: Area, width: u32, height: u32) -> Vec<Area> {
    let right = area.left.saturating_add(area.width).min(width);
    let bottom = area.top.saturating_add(area.height).min(height);
    let mut tiles = Vec::new();
    let mut top = area.top;
    while top < bottom {
        let mut left = area.left;
        while left < right {
            tiles.push(Area { left, top, width: TILE_WIDTH.min(right - left), height: TILE_HEIGHT.min(bottom - top) });
            left += TILE_WIDTH;
        }
        top += TILE_HEIGHT;
    }
    tiles
}

fn compress(pixels: &[u8], width: u32, tile: Area) -> Vec<u8> {
    let stride = width as usize * 4;
    let row = tile.width as usize * 4;
    let mut rows = Vec::with_capacity(row * tile.height as usize);
    for line in tile.top..tile.top + tile.height {
        let start = line as usize * stride + tile.left as usize * 4;
        rows.extend_from_slice(pixels.get(start..start + row).unwrap_or(&[]));
    }
    lz4_flex::compress_prepend_size(&rows)
}

/// The largest small picture (a pointer or a thumbnail), in pixels on a side.
const LARGEST_SMALL: u32 = 512;

/// A small picture of RGBA rows compressed to fit in one message, or None
/// when it does not.
pub fn pack_rgba(width: u32, height: u32, pixels: &[u8]) -> Option<Vec<u8>> {
    let fits = width > 0 && height > 0 && width <= LARGEST_SMALL && height <= LARGEST_SMALL;
    if !fits || pixels.len() != width as usize * height as usize * 4 {
        return None;
    }
    Some(lz4_flex::compress_prepend_size(pixels)).filter(|packed| packed.len() <= PICTURE_BUDGET)
}

/// Decompresses exactly `length` bytes. The size the sender claims is only
/// compared: the memory taken is what the picture's checked size needs.
fn decompress(packed: &[u8], length: usize) -> Option<Vec<u8>> {
    let (claimed, block) = lz4_flex::block::uncompressed_size(packed).ok()?;
    if claimed != length {
        return None;
    }
    let mut pixels = vec![0; length];
    (lz4_flex::block::decompress_into(block, &mut pixels).ok()? == length).then_some(pixels)
}

/// A received small picture's RGBA rows, when they make sense.
pub fn unpack_rgba(width: u32, height: u32, pixels: &[u8]) -> Option<Vec<u8>> {
    let fits = width > 0 && height > 0 && width <= LARGEST_SMALL && height <= LARGEST_SMALL;
    if !fits || pixels.len() > PICTURE_BUDGET {
        return None;
    }
    decompress(pixels, width as usize * height as usize * 4)
}

/// A pointer picture of RGBA rows, ready to send: the usual arrow instead
/// when it is too big for one message.
pub fn pack_pointer(width: u32, height: u32, hotspot: (u32, u32), scale: f64, pixels: &[u8]) -> PointerImage {
    match pack_rgba(width, height, pixels) {
        Some(pixels) => PointerImage::Picture { width, height, hotspot, scale, pixels },
        None => PointerImage::Default,
    }
}

/// A received pointer picture's RGBA rows, when they make sense.
pub fn unpack_pointer(width: u32, height: u32, scale: f64, pixels: &[u8]) -> Option<Vec<u8>> {
    if !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    unpack_rgba(width, height, pixels)
}

/// A thumbnail of RGBA rows, ready to send, when it fits.
pub fn pack_thumbnail(width: u32, height: u32, pixels: &[u8]) -> Option<Thumbnail> {
    pack_rgba(width, height, pixels).map(|pixels| Thumbnail { width, height, pixels })
}

/// A picture put back together from its messages.
#[derive(Debug, Default)]
pub struct Canvas {
    pub width: u32,
    pub height: u32,
    /// RGBA rows, top to bottom.
    pub pixels: Vec<u8>,
}

impl Canvas {
    /// Makes the picture this size, starting afresh when it was another.
    /// False for a size no picture has.
    pub fn fit(&mut self, width: u32, height: u32) -> bool {
        if width == 0 || height == 0 || width > LARGEST || height > LARGEST {
            return false;
        }
        if (width, height) != (self.width, self.height) {
            self.width = width;
            self.height = height;
            self.pixels = vec![0; width as usize * height as usize * 4];
        }
        true
    }

    /// Paints one message's tiles, starting afresh when the size changed.
    /// False when the message does not make sense; nothing is painted then.
    pub fn paint(&mut self, picture: &Picture) -> bool {
        if !self.fit(picture.width, picture.height) {
            return false;
        }
        let fits = |tile: &Tile| {
            (1..=TILE_WIDTH).contains(&tile.width)
                && (1..=TILE_HEIGHT).contains(&tile.height)
                && tile.left.checked_add(tile.width).is_some_and(|right| right <= self.width)
                && tile.top.checked_add(tile.height).is_some_and(|bottom| bottom <= self.height)
        };
        let mut rows = Vec::with_capacity(picture.tiles.len());
        for tile in &picture.tiles {
            // Each tile's place and size before its pixels.
            if !fits(tile) {
                return false;
            }
            let Some(decompressed) = decompress(&tile.pixels, tile.width as usize * tile.height as usize * 4) else {
                return false;
            };
            rows.push(decompressed);
        }
        let stride = self.width as usize * 4;
        for (tile, decompressed) in picture.tiles.iter().zip(rows) {
            let row = tile.width as usize * 4;
            for (line, source) in decompressed.chunks_exact(row).enumerate() {
                let start = (tile.top as usize + line) * stride + tile.left as usize * 4;
                self.pixels[start..start + row].copy_from_slice(source);
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noise(width: u32, height: u32, seed: u8) -> Vec<u8> {
        let mut state = u32::from(seed) | 1;
        (0..width * height * 4)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                state as u8
            })
            .collect()
    }

    fn header(width: u32, height: u32) -> Header {
        Header {
            window: 4,
            serial: 9,
            width,
            height,
            scale: 1.25,
            body: Area { left: 0, top: 0, width, height },
            popups: Vec::new(),
            grab: false,
        }
    }

    #[test]
    fn a_whole_picture_comes_back_the_same() {
        let (width, height) = (300, 170);
        let pixels = noise(width, height, 3);
        let messages = pack(&header(width, height), &pixels, &[Area { left: 0, top: 0, width, height }]);
        assert!(messages.len() > 1, "incompressible pixels need several messages");
        assert!(messages.iter().rev().skip(1).all(|message| !message.last));
        assert!(messages.last().is_some_and(|message| message.last));
        let mut canvas = Canvas::default();
        for message in &messages {
            assert!(canvas.paint(message));
        }
        assert_eq!(canvas.pixels, pixels);
    }

    #[test]
    fn only_changed_areas_travel() {
        let (width, height) = (400, 300);
        let before = noise(width, height, 5);
        let mut canvas = Canvas::default();
        for message in pack(&header(width, height), &before, &[Area { left: 0, top: 0, width, height }]) {
            canvas.paint(&message);
        }
        let mut after = before.clone();
        let changed = Area { left: 390, top: 290, width: 50, height: 50 };
        for line in 290..300 {
            for column in 390..400 {
                let start = (line * width + column) as usize * 4;
                after[start..start + 4].copy_from_slice(&[1, 2, 3, 4]);
            }
        }
        let messages = pack(&header(width, height), &after, &[changed]);
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].tiles.len(), 1, "clipped to the picture");
        assert!(canvas.paint(&messages[0]));
        assert_eq!(canvas.pixels, after);
    }

    #[test]
    fn many_small_tiles_still_fit_one_noise_message_each() {
        let (width, height) = (4096, 4096);
        let pixels = vec![0; width as usize * height as usize * 4];
        let messages = pack(&header(width, height), &pixels, &[Area { left: 0, top: 0, width, height }]);
        for message in messages {
            let bytes = postcard::to_stdvec(&message).expect("encodes");
            assert!(bytes.len() + 64 <= 65535, "{} bytes", bytes.len());
        }
    }

    #[test]
    fn pointers_come_back_the_same() {
        let pixels = noise(32, 48, 7);
        let PointerImage::Picture { width, height, scale, pixels: packed, .. } =
            pack_pointer(32, 48, (3, 4), 2.0, &pixels)
        else {
            panic!("a small pointer is sent as a picture");
        };
        assert_eq!(unpack_pointer(width, height, scale, &packed), Some(pixels));
        assert_eq!(pack_pointer(1024, 8, (0, 0), 1.0, &noise(1024, 8, 1)), PointerImage::Default);
        assert_eq!(unpack_pointer(33, 48, 2.0, &packed), None);
    }

    #[test]
    fn nothing_changed_still_ends_the_picture() {
        let messages = pack(&header(10, 10), &noise(10, 10, 1), &[]);
        assert_eq!(messages.len(), 1);
        assert!(messages[0].last && messages[0].tiles.is_empty());
    }

    /// A picture of 256 by 256 pixels with one tile.
    fn with_tile(left: u32, top: u32, width: u32, height: u32, pixels: Vec<u8>) -> Picture {
        Picture {
            window: 1,
            serial: 1,
            width: 256,
            height: 256,
            scale: 1.0,
            body: Area { left: 0, top: 0, width: 256, height: 256 },
            popups: Vec::new(),
            grab: false,
            tiles: vec![Tile { left, top, width, height, pixels }],
            last: true,
        }
    }

    fn packed(length: usize) -> Vec<u8> {
        lz4_flex::compress_prepend_size(&vec![7; length])
    }

    #[test]
    fn tiles_outside_the_picture_are_refused() {
        let mut canvas = Canvas::default();
        assert!(canvas.paint(&with_tile(254, 254, 2, 2, packed(16))));
        assert!(!canvas.paint(&with_tile(255, 255, 2, 2, packed(16))));
        assert!(!canvas.paint(&with_tile(u32::MAX, 0, 2, 2, packed(16))));
    }

    #[test]
    fn empty_and_oversized_tiles_are_refused() {
        let mut canvas = Canvas::default();
        assert!(!canvas.paint(&with_tile(0, 0, 0, 1, packed(0))));
        assert!(!canvas.paint(&with_tile(0, 0, 0, 0, packed(0))));
        assert!(!canvas.paint(&with_tile(0, 0, 1, 0, packed(0))));
        assert!(!canvas.paint(&with_tile(0, 0, TILE_WIDTH + 1, 1, packed((TILE_WIDTH as usize + 1) * 4))));
        assert!(!canvas.paint(&with_tile(0, 0, 1, TILE_HEIGHT + 1, packed((TILE_HEIGHT as usize + 1) * 4))));
    }

    #[test]
    fn pixels_of_another_size_than_the_tile_are_refused() {
        let mut canvas = Canvas::default();
        assert!(!canvas.paint(&with_tile(0, 0, 2, 2, packed(12))));
        assert!(!canvas.paint(&with_tile(0, 0, 2, 2, packed(20))));
        assert!(!canvas.paint(&with_tile(0, 0, 2, 2, Vec::new())));
        // Claims the right size, and holds more or less than that.
        for length in [12_usize, 20] {
            let mut lying = packed(length);
            lying[..4].copy_from_slice(&16_u32.to_le_bytes());
            assert!(!canvas.paint(&with_tile(0, 0, 2, 2, lying)));
        }
        // Claims far more than any tile has, without taking the memory.
        let mut huge = packed(16);
        huge[..4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(unpack_rgba(2, 2, &huge), None);
        assert!(!canvas.paint(&with_tile(0, 0, 2, 2, huge)));
    }
}
