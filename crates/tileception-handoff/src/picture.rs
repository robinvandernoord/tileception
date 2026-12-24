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
    let mut scratch = Scratch::default();
    for area in changed {
        for tile in cut(*area, header.width, header.height) {
            let compressed = scratch.compress(pixels, header.width, tile);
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

/// What the other machine shows of a picture, kept by the sender.
///
/// Programs often redraw all of a window without changing a pixel, for example
/// when the pointer enters a part of it. The damage then covers the whole
/// window; comparing with what went before leaves only what really changed.
#[derive(Debug, Default)]
pub struct Shown {
    width: u32,
    height: u32,
    /// RGBA rows, `UNKNOWN` where the other machine may show anything.
    pixels: Vec<u8>,
}

/// A see-through pixel with a colour, which no window draws. Should one do so
/// all the same, not sending it is not visible.
const UNKNOWN: [u8; 4] = [1, 2, 3, 0];

impl Shown {
    /// The other machine starts over: everything goes again.
    pub fn reset(&mut self) {
        *self = Shown::default();
    }

    /// Something other than exact pixels went for `area`, such as video.
    pub fn forget(&mut self, area: Area) {
        let right = area.left.saturating_add(area.width).min(self.width) as usize;
        let bottom = area.top.saturating_add(area.height).min(self.height) as usize;
        let (left, stride) = (area.left as usize, self.width as usize * 4);
        if left >= right {
            return;
        }
        for line in area.top as usize..bottom {
            let row = &mut self.pixels[line * stride + left * 4..line * stride + right * 4];
            row.as_chunks_mut::<4>().0.fill(UNKNOWN);
        }
    }

    /// The parts of `areas` that differ from what the other machine shows. It
    /// counts as shown from now on, so the caller has to send them all.
    pub fn differences(&mut self, width: u32, height: u32, pixels: &[u8], areas: &[Area]) -> Vec<Area> {
        if pixels.len() != width as usize * height as usize * 4 {
            self.reset();
            return areas.to_vec();
        }
        if (width, height) != (self.width, self.height) {
            self.width = width;
            self.height = height;
            self.pixels = UNKNOWN.repeat(width as usize * height as usize);
        }
        let differing = changes(&self.pixels, pixels, width, height, areas);
        let stride = width as usize * 4;
        for area in &differing {
            for line in (area.top..area.top + area.height).map(|line| line as usize) {
                let start = line * stride + area.left as usize * 4;
                let row = start..start + area.width as usize * 4;
                self.pixels[row.clone()].copy_from_slice(&pixels[row]);
            }
        }
        differing
    }

    /// The same, without counting it as shown.
    pub fn look(&self, width: u32, height: u32, pixels: &[u8], areas: &[Area]) -> Vec<Area> {
        if (width, height) != (self.width, self.height) {
            return areas.to_vec();
        }
        changes(&self.pixels, pixels, width, height, areas)
    }
}

/// The parts of `areas` where two pictures of the same size differ; all of
/// them for pictures of another size.
fn changes(before: &[u8], after: &[u8], width: u32, height: u32, areas: &[Area]) -> Vec<Area> {
    let size = width as usize * height as usize * 4;
    if before.len() != size || after.len() != size {
        return areas.to_vec();
    }
    let tiles = areas.iter().flat_map(|area| cut(*area, width, height));
    let whole = Area { left: 0, top: 0, width, height };
    tiles.filter_map(|tile| change(before, width, after, whole, tile)).collect()
}

/// Returns the smallest area in `tile` covering pixels that differ between
/// `before` (`width` pixels wide) and `after` (pixels of `place` in the next
/// picture).
fn change(before: &[u8], width: u32, after: &[u8], place: Area, tile: Area) -> Option<Area> {
    let stride = width as usize * 4;
    let row = tile.width as usize * 4;
    let (mut top, mut bottom, mut left, mut right) = (None, 0, row, 0);
    for line in tile.top..tile.top + tile.height {
        let start = line as usize * stride + tile.left as usize * 4;
        let within = ((line - place.top) as usize * place.width as usize + (tile.left - place.left) as usize) * 4;
        let (new, old) = (&after[within..within + row], &before[start..start + row]);
        if new == old {
            continue;
        }
        top.get_or_insert(line);
        bottom = line + 1;
        let differs = |(new, old): (&u8, &u8)| new != old;
        left = left.min(new.iter().zip(old).position(differs).unwrap_or(row));
        right = right.max(new.iter().zip(old).rposition(differs).map_or(0, |last| last + 1));
    }
    let top = top?;
    let (left, right) = (left as u32 / 4, (right as u32).div_ceil(4));
    Some(Area { left: tile.left + left, top, width: right - left, height: bottom - top })
}

/// An area clipped to the picture and cut into tiles.
pub fn cut(area: Area, width: u32, height: u32) -> Vec<Area> {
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

/// Buffers for compressing tiles, reused across tiles.
#[derive(Default)]
struct Scratch {
    /// Contiguous rows of a tile.
    rows: Vec<u8>,
    /// Compressed block buffer, sized for the maximum LZ4 output.
    block: Vec<u8>,
}

impl Scratch {
    /// Compresses `tile`'s pixels in the same format as
    /// `lz4_flex::compress_prepend_size`.
    fn compress(&mut self, pixels: &[u8], width: u32, tile: Area) -> Vec<u8> {
        let stride = width as usize * 4;
        let row = tile.width as usize * 4;
        self.rows.clear();
        for line in tile.top..tile.top + tile.height {
            let start = line as usize * stride + tile.left as usize * 4;
            self.rows.extend_from_slice(pixels.get(start..start + row).unwrap_or(&[]));
        }
        let most = lz4_flex::block::get_maximum_output_size(self.rows.len());
        if self.block.len() < most {
            self.block.resize(most, 0);
        }
        let Ok(length) = lz4_flex::block::compress_into(&self.rows, &mut self.block) else {
            // Unreachable: `self.block` is sized for the maximum LZ4 output.
            return lz4_flex::compress_prepend_size(&self.rows);
        };
        let mut packed = Vec::with_capacity(4 + length);
        packed.extend_from_slice(&(self.rows.len() as u32).to_le_bytes());
        packed.extend_from_slice(&self.block[..length]);
        packed
    }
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

/// Decompresses `packed` into `pixels`; returns `false` if the size does not
/// match. The sender's claimed size is only compared, so memory is allocated
/// only for the picture's validated size.
fn decompress(packed: &[u8], pixels: &mut [u8]) -> bool {
    lz4_flex::block::uncompressed_size(packed).is_ok_and(|(claimed, block)| {
        claimed == pixels.len()
            && lz4_flex::block::decompress_into(block, pixels).is_ok_and(|length| length == pixels.len())
    })
}

/// A received small picture's RGBA rows, when they make sense.
pub fn unpack_rgba(width: u32, height: u32, pixels: &[u8]) -> Option<Vec<u8>> {
    let fits = width > 0 && height > 0 && width <= LARGEST_SMALL && height <= LARGEST_SMALL;
    if !fits || pixels.len() > PICTURE_BUDGET {
        return None;
    }
    let mut unpacked = vec![0; width as usize * height as usize * 4];
    decompress(pixels, &mut unpacked).then_some(unpacked)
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

/// Maximum decompression buffer size retained per canvas, in bytes (32 full
/// tiles). A message of flat tiles can need many times that, which every open
/// window would otherwise retain.
const KEPT: usize = 32 * (TILE_WIDTH * TILE_HEIGHT * 4) as usize;

/// A partial picture update: the new pixels for `area`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Patch {
    pub area: Area,
    /// RGBA rows for `area` only, top to bottom.
    pub pixels: Vec<u8>,
}

impl Patch {
    /// Returns whether `area` lies within `self.area`.
    fn covers(&self, area: Area) -> bool {
        area.left >= self.area.left
            && area.top >= self.area.top
            && area.left.saturating_add(area.width) <= self.area.left.saturating_add(self.area.width)
            && area.top.saturating_add(area.height) <= self.area.top.saturating_add(self.area.height)
    }

    /// Returns whether this patch lies within a `width` by `height` picture and
    /// contains all its pixels.
    fn fits(&self, width: u32, height: u32) -> bool {
        let whole = Patch { area: Area { left: 0, top: 0, width, height }, pixels: Vec::new() };
        whole.covers(self.area) && self.pixels.len() == self.area.width as usize * self.area.height as usize * 4
    }
}

/// A picture reassembled from its messages or partial reads.
#[derive(Debug, Default)]
pub struct Canvas {
    pub width: u32,
    pub height: u32,
    /// RGBA rows, top to bottom.
    pub pixels: Vec<u8>,
    /// Buffer where `paint` decompresses a message's tiles sequentially; capped
    /// at `KEPT` bytes between messages.
    unpacked: Vec<u8>,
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

    /// Applies `patch` to the picture; returns `false` without modifying it if
    /// `patch` does not lie within the picture.
    pub fn patch(&mut self, patch: &Patch) -> bool {
        if !patch.fits(self.width, self.height) {
            return false;
        }
        let (stride, row) = (self.width as usize * 4, patch.area.width as usize * 4);
        if row == 0 {
            return true;
        }
        for (line, source) in patch.pixels.chunks_exact(row).enumerate() {
            let start = (patch.area.top as usize + line) * stride + patch.area.left as usize * 4;
            self.pixels[start..start + row].copy_from_slice(source);
        }
        true
    }

    /// Returns the parts of `areas` that `patches` would change. Any area not
    /// covered by a patch counts as changed.
    pub fn changes(&self, patches: &[Patch], areas: &[Area]) -> Vec<Area> {
        let mut changed = Vec::new();
        for area in areas {
            let patch = patches.iter().find(|patch| patch.covers(*area) && patch.fits(self.width, self.height));
            match patch {
                Some(patch) => changed.extend(
                    cut(*area, self.width, self.height)
                        .into_iter()
                        .filter_map(|tile| change(&self.pixels, self.width, &patch.pixels, patch.area, tile)),
                ),
                None => changed.push(*area),
            }
        }
        changed
    }

    /// Paints one message's tiles, starting afresh when the size changed.
    /// False when the message does not make sense; nothing is painted then.
    pub fn paint(&mut self, picture: &Picture) -> bool {
        let painted = self.paint_tiles(picture);
        self.unpacked.truncate(KEPT);
        self.unpacked.shrink_to(KEPT);
        painted
    }

    fn paint_tiles(&mut self, picture: &Picture) -> bool {
        if !self.fit(picture.width, picture.height) {
            return false;
        }
        let fits = |tile: &Tile| {
            (1..=TILE_WIDTH).contains(&tile.width)
                && (1..=TILE_HEIGHT).contains(&tile.height)
                && tile.left.checked_add(tile.width).is_some_and(|right| right <= self.width)
                && tile.top.checked_add(tile.height).is_some_and(|bottom| bottom <= self.height)
        };
        let mut end = 0;
        for tile in &picture.tiles {
            // Each tile's place and size before its pixels.
            if !fits(tile) {
                return false;
            }
            let start = end;
            end += tile.width as usize * tile.height as usize * 4;
            if self.unpacked.len() < end {
                self.unpacked.resize(end, 0);
            }
            if !decompress(&tile.pixels, &mut self.unpacked[start..end]) {
                return false;
            }
        }
        let stride = self.width as usize * 4;
        let mut rest = self.unpacked.as_slice();
        for tile in &picture.tiles {
            let row = tile.width as usize * 4;
            let (decompressed, after) = rest.split_at(row * tile.height as usize);
            rest = after;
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
    fn a_redraw_without_changes_sends_nothing() {
        let (width, height) = (300, 170);
        let whole = Area { left: 0, top: 0, width, height };
        let mut shown = Shown::default();
        let mut pixels = noise(width, height, 3);
        let all = shown.differences(width, height, &pixels, &[whole]);
        assert_eq!(all.iter().map(|area| area.width * area.height).sum::<u32>(), width * height);
        assert_eq!(shown.differences(width, height, &pixels, &[whole]), []);
        // Two pixels of one tile: the smallest part around both.
        for (column, line) in [(140, 10), (150, 12)] {
            let start = ((line * width + column) * 4) as usize;
            pixels[start] ^= 0x55;
        }
        let part = Area { left: 140, top: 10, width: 11, height: 3 };
        assert_eq!(shown.differences(width, height, &pixels, &[whole]), [part]);
        assert_eq!(shown.differences(width, height, &pixels, &[whole]), []);
        // Video went there: the exact pixels go again.
        shown.forget(part);
        assert_eq!(shown.differences(width, height, &pixels, &[whole]), [part]);
        shown.forget(Area { left: 400, top: 0, width: 10, height: 10 });
        // Another size, or a receiver that starts over.
        shown.reset();
        assert_eq!(shown.differences(width, height, &pixels, &[whole]), all);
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

    #[test]
    fn a_message_that_is_refused_paints_nothing_and_leaves_no_trace() {
        let mut canvas = Canvas::default();
        let mut good = with_tile(0, 0, 4, 4, packed(64));
        good.tiles.push(Tile { left: 8, top: 8, width: 2, height: 2, pixels: packed(16) });
        let mut bad = good.clone();
        bad.tiles[1].pixels = packed(12);
        assert!(!canvas.paint(&bad));
        assert!(canvas.pixels.iter().all(|byte| *byte == 0));
        assert!(canvas.paint(&good));
        // Fewer and smaller tiles than the previous message.
        let other = lz4_flex::compress_prepend_size(&[9; 16]);
        assert!(canvas.paint(&with_tile(20, 20, 2, 2, other)));
        for (index, pixel) in canvas.pixels.as_chunks::<4>().0.iter().enumerate() {
            let (column, line) = (index % 256, index / 256);
            let expected = match (column, line) {
                (0..4, 0..4) | (8..10, 8..10) => 7,
                (20..22, 20..22) => 9,
                _ => 0,
            };
            assert_eq!(*pixel, [expected; 4], "at {column},{line}");
        }
    }

    #[test]
    fn a_large_message_leaves_little_memory_behind() {
        let (width, height) = (3840, 2160);
        let pixels = vec![7; width as usize * height as usize * 4];
        let mut messages = pack(&header(width, height), &pixels, &[Area { left: 0, top: 0, width, height }]);
        let area: u32 = messages[0].tiles.iter().map(|tile| tile.width * tile.height).sum();
        assert!(area as usize * 4 > 2 * KEPT, "the message needs more than is kept");
        let mut canvas = Canvas::default();
        for message in &messages {
            assert!(canvas.paint(message));
            assert!(canvas.unpacked.capacity() <= KEPT);
        }
        assert_eq!(canvas.pixels, pixels);
        // Rejected at the last tile after decompressing the others.
        messages[0].tiles.last_mut().expect("has tiles").pixels = packed(12);
        assert!(!canvas.paint(&messages[0]));
        assert!(canvas.unpacked.capacity() <= KEPT);
        // A small message retains its buffer for reuse.
        assert!(canvas.paint(&with_tile(0, 0, 4, 4, packed(64))));
        assert!(canvas.unpacked.capacity() >= 64);
    }

    #[test]
    fn tiles_of_different_sizes_are_compressed_as_on_their_own() {
        let (width, height) = (200, 100);
        let mut pixels = noise(width, height, 11);
        pixels[..40_000].fill(5);
        let whole = Area { left: 0, top: 0, width, height };
        let messages = pack(&header(width, height), &pixels, &[whole, Area { left: 3, top: 3, width: 5, height: 1 }]);
        for tile in messages.iter().flat_map(|message| &message.tiles) {
            let rows: Vec<u8> = (tile.top..tile.top + tile.height)
                .flat_map(|line| {
                    let start = ((line * width + tile.left) * 4) as usize;
                    pixels[start..start + tile.width as usize * 4].to_vec()
                })
                .collect();
            assert_eq!(tile.pixels, lz4_flex::compress_prepend_size(&rows));
        }
    }
}
