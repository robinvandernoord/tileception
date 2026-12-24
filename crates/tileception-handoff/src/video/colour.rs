//! Between the RGBA rows pictures are made of and the I420 planes H.264
//! works on (BT.601, limited range, as OpenH264 assumes unless told
//! otherwise).

use super::codec::Decoded;
use crate::picture::Area;

/// The three planes of one picture in I420.
#[derive(Default)]
pub struct Planes {
    pub luma: Vec<u8>,
    pub blue: Vec<u8>,
    pub red: Vec<u8>,
}

/// Pixels per row converted in one block. Each pass over a block is a
/// fixed-length, branchless loop using the narrowest integers the sums allow,
/// so the compiler emits vector instructions. Trailing pixels are padded and
/// converted as a block too.
const BLOCK: usize = 16;
/// Number of colour values per block in each chroma plane.
const HALF: usize = BLOCK / 2;

/// Computes the brightness for a row of RGBA pixels.
// If inlined into `to_planes`, `luma_row` and `chroma_row` run at half speed.
#[inline(never)]
fn luma_row(pixels: &[u8], luma: &mut [u8]) {
    for (pixel, value) in pixels.as_chunks::<4>().0.iter().zip(luma) {
        let pixel = u32::from_le_bytes(*pixel);
        let (red, green, blue) = (pixel & 0xff, (pixel >> 8) & 0xff, (pixel >> 16) & 0xff);
        *value = (((66 * red + 129 * green + 25 * blue + 128) >> 8) + 16) as u8;
    }
}

/// Computes the chroma values for each 2x2 pixel block across two RGBA rows.
#[inline(never)]
fn chroma_row(upper: &[u8], lower: &[u8], blue_row: &mut [u8], red_row: &mut [u8]) {
    let (upper, upper_rest) = upper.as_chunks::<4>().0.as_chunks::<BLOCK>();
    let (lower, lower_rest) = lower.as_chunks::<4>().0.as_chunks::<BLOCK>();
    let (blue_blocks, blue_rest) = blue_row.as_chunks_mut::<HALF>();
    let (red_blocks, red_rest) = red_row.as_chunks_mut::<HALF>();
    for (((above, below), blue), red) in upper.iter().zip(lower).zip(blue_blocks).zip(red_blocks) {
        (*blue, *red) = chroma_block(above, below);
    }
    if !upper_rest.is_empty() {
        let (blue, red) = chroma_block(&padded(upper_rest), &padded(lower_rest));
        blue_rest.copy_from_slice(&blue[..blue_rest.len()]);
        red_rest.copy_from_slice(&red[..red_rest.len()]);
    }
}

fn chroma_block(above: &[[u8; 4]; BLOCK], below: &[[u8; 4]; BLOCK]) -> ([u8; HALF], [u8; HALF]) {
    // Processes two channels at once in the 16-bit halves of a `u32`.
    const CHANNELS: u32 = 0x00ff_00ff;
    let (mut red_blue, mut green) = ([0u32; BLOCK], [0u32; BLOCK]);
    for index in 0..BLOCK {
        let (above, below) = (u32::from_le_bytes(above[index]), u32::from_le_bytes(below[index]));
        red_blue[index] = (above & CHANNELS) + (below & CHANNELS);
        green[index] = ((above >> 8) & CHANNELS) + ((below >> 8) & CHANNELS);
    }
    // The four pixels' mean colour, rounded.
    let (mut reds, mut greens, mut blues) = ([0i16; HALF], [0i16; HALF], [0i16; HALF]);
    for index in 0..HALF {
        let sum = red_blue[index * 2] + red_blue[index * 2 + 1];
        reds[index] = (sum as i16 + 2) >> 2;
        blues[index] = ((sum >> 16) as i16 + 2) >> 2;
        greens[index] = ((green[index * 2] + green[index * 2 + 1]) as i16 + 2) >> 2;
    }
    let (mut blue_values, mut red_values) = ([0u8; HALF], [0u8; HALF]);
    for index in 0..HALF {
        let (red, green, blue) = (reds[index], greens[index], blues[index]);
        blue_values[index] = (((-38 * red - 74 * green + 112 * blue + 128) >> 8) + 128) as u8;
    }
    for index in 0..HALF {
        let (red, green, blue) = (reds[index], greens[index], blues[index]);
        red_values[index] = (((112 * red - 94 * green - 18 * blue + 128) >> 8) + 128) as u8;
    }
    (blue_values, red_values)
}

/// Copies up to `LENGTH` elements from `values` into a zero-padded array.
fn padded<T: Copy + Default, const LENGTH: usize>(values: &[T]) -> [T; LENGTH] {
    let mut block = [T::default(); LENGTH];
    for (place, value) in block.iter_mut().zip(values) {
        *place = *value;
    }
    block
}

/// Fills `planes` from `area` of a picture `width` pixels wide. The area's
/// sides are even and it lies within the picture; false when not.
pub fn to_planes(pixels: &[u8], width: u32, area: Area, planes: &mut Planes) -> bool {
    let (wide, tall) = (area.width as usize, area.height as usize);
    let stride = width as usize * 4;
    let fits = wide.is_multiple_of(2)
        && tall.is_multiple_of(2)
        && wide > 0
        && tall > 0
        && area.left.checked_add(area.width).is_some_and(|right| right <= width)
        && (area.top as usize + tall).checked_mul(stride).is_some_and(|end| end <= pixels.len());
    if !fits {
        return false;
    }
    planes.luma.resize(wide * tall, 0);
    planes.blue.resize(wide / 2 * (tall / 2), 0);
    planes.red.resize(wide / 2 * (tall / 2), 0);
    let start = area.left as usize * 4;
    for pair in 0..tall / 2 {
        let top = (area.top as usize + pair * 2) * stride + start;
        let upper = &pixels[top..top + wide * 4];
        let lower = &pixels[top + stride..top + stride + wide * 4];
        let (luma_upper, luma_lower) = planes.luma[pair * 2 * wide..(pair * 2 + 2) * wide].split_at_mut(wide);
        let blue_row = &mut planes.blue[pair * (wide / 2)..(pair + 1) * (wide / 2)];
        let red_row = &mut planes.red[pair * (wide / 2)..(pair + 1) * (wide / 2)];
        luma_row(upper, luma_upper);
        luma_row(lower, luma_lower);
        chroma_row(upper, lower, blue_row, red_row);
    }
    true
}

/// Alpha-channel mask for two RGBA pixels packed in a `u64`.
const ALPHA: u64 = u64::from_ne_bytes([0, 0, 0, 255, 0, 0, 0, 255]);

/// Whether every pixel of `area` is fully opaque: video carries no alpha, so
/// only such an area can be sent as video. False for an area that does not
/// lie within the pixels.
pub fn opaque(pixels: &[u8], width: u32, area: Area) -> bool {
    let stride = width as usize * 4;
    let fits = area.left.checked_add(area.width).is_some_and(|right| right <= width)
        && (area.top as usize + area.height as usize).checked_mul(stride).is_some_and(|end| end <= pixels.len());
    if !fits {
        return false;
    }
    (area.top..area.top + area.height).all(|line| {
        let start = line as usize * stride + area.left as usize * 4;
        // Checks two pixels at a time and combines the whole row before testing
        // the alpha bits.
        let (pairs, last) = pixels[start..start + area.width as usize * 4].as_chunks::<8>();
        let all = pairs.iter().fold(u64::MAX, |all, pair| all & u64::from_ne_bytes(*pair));
        all & ALPHA == ALPHA && last.last().is_none_or(|alpha| *alpha == 255)
    })
}

/// Writes a row's colours into its RGBA pixels, preserving alpha.
fn paint_row(luma: &[u8], blue: &[u8], red: &[u8], pixels: &mut [u8]) {
    let (blocks, rest) = pixels.as_chunks_mut::<4>().0.as_chunks_mut::<BLOCK>();
    let (luma, luma_rest) = luma.as_chunks::<BLOCK>();
    // Split chroma at `blocks.len() * HALF` to match `blocks`: with an odd
    // width, the trailing pixels' chroma can fill a block on its own.
    let (blue, blue_rest) = blue.split_at(blocks.len() * HALF);
    let (red, red_rest) = red.split_at(blocks.len() * HALF);
    let colours = blue.as_chunks::<HALF>().0.iter().zip(red.as_chunks::<HALF>().0);
    for ((block, luma), (blue, red)) in blocks.iter_mut().zip(luma).zip(colours) {
        paint_block(luma, blue, red, block);
    }
    if !rest.is_empty() {
        let mut block = padded(rest);
        paint_block(&padded(luma_rest), &padded(blue_rest), &padded(red_rest), &mut block);
        rest.copy_from_slice(&block[..rest.len()]);
    }
}

/// With `light` as `luma - 16` and chroma values minus 128, each pixel's
/// channels are:
///
/// - red: `(298 * light + 409 * red + 128) >> 8`
/// - green: `(298 * light - 100 * blue - 208 * red + 128) >> 8`
/// - blue: `(298 * light + 516 * blue + 128) >> 8`
///
/// Those sums overflow 16 bits. The multiples of 256 in the coefficients (298 =
/// 256 + 42, 409 = 256 + 153, 208 = 256 - 48, 516 = 512 + 4) are whole integers
/// after the right shift, so they are added afterwards. The result is identical
/// and the remainder fits in 16 bits.
fn paint_block(luma: &[u8; BLOCK], blue: &[u8; HALF], red: &[u8; HALF], pixels: &mut [[u8; 4]; BLOCK]) {
    let clip = |value: i16| value.clamp(0, 255) as u16;
    let (mut blues, mut reds) = ([0i16; BLOCK], [0i16; BLOCK]);
    for index in 0..HALF {
        let value = i16::from(blue[index]) - 128;
        blues[index * 2] = value;
        blues[index * 2 + 1] = value;
        let value = i16::from(red[index]) - 128;
        reds[index * 2] = value;
        reds[index * 2 + 1] = value;
    }
    let lights = luma.map(|value| i16::from(value) - 16);
    // Store each pixel in two 16-bit halves: red and green in `low`, blue in
    // `high`.
    let (mut low, mut high) = ([0u16; BLOCK], [0u16; BLOCK]);
    for index in 0..BLOCK {
        let (light, blue, red) = (lights[index], blues[index], reds[index]);
        let part = 42 * light + 128;
        let green = clip(light - red + ((part - 100 * blue + 48 * red) >> 8));
        low[index] = clip(light + red + ((part + 153 * red) >> 8)) | green << 8;
        high[index] = clip(light + 2 * blue + ((part + 4 * blue) >> 8));
    }
    for index in 0..BLOCK {
        let alpha = u32::from_le_bytes(pixels[index]) & 0xff00_0000;
        pixels[index] = (alpha | u32::from(high[index]) << 16 | u32::from(low[index])).to_le_bytes();
    }
}

/// Writes a decoded picture's colours over `area` of a picture `width`
/// pixels wide, leaving each pixel's alpha as it is. False, with nothing
/// written, when the picture is not the area's size or the area does not
/// lie within the pixels.
pub fn paint(decoded: &Decoded<'_>, pixels: &mut [u8], width: u32, area: Area) -> bool {
    let (wide, tall) = (area.width as usize, area.height as usize);
    let stride = width as usize * 4;
    let fits = decoded.width == area.width
        && decoded.height == area.height
        && wide > 0
        && tall > 0
        && area.left.checked_add(area.width).is_some_and(|right| right <= width)
        && (area.top as usize + tall).checked_mul(stride).is_some_and(|end| end <= pixels.len())
        && decoded.luma.len() >= decoded.luma_stride * (tall - 1) + wide
        && decoded.blue.len() >= decoded.chroma_stride * (tall.div_ceil(2) - 1) + wide.div_ceil(2)
        && decoded.red.len() >= decoded.chroma_stride * (tall.div_ceil(2) - 1) + wide.div_ceil(2);
    if !fits {
        return false;
    }
    for line in 0..tall {
        let luma_row = &decoded.luma[line * decoded.luma_stride..line * decoded.luma_stride + wide];
        let chroma = (line / 2) * decoded.chroma_stride;
        let blue_row = &decoded.blue[chroma..chroma + wide.div_ceil(2)];
        let red_row = &decoded.red[chroma..chroma + wide.div_ceil(2)];
        let start = (area.top as usize + line) * stride + area.left as usize * 4;
        let row = &mut pixels[start..start + wide * 4];
        paint_row(luma_row, blue_row, red_row, row);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decoded(planes: &Planes, width: u32, height: u32) -> Decoded<'_> {
        Decoded {
            width,
            height,
            luma: &planes.luma,
            luma_stride: width as usize,
            blue: &planes.blue,
            red: &planes.red,
            chroma_stride: width as usize / 2,
        }
    }

    #[test]
    fn flat_colours_survive_both_ways_and_alpha_is_kept() {
        let (width, height) = (8u32, 6u32);
        for colour in [[0u8, 0, 0], [255, 255, 255], [200, 30, 30], [30, 200, 30], [30, 30, 200], [205, 214, 244]] {
            let pixels: Vec<u8> = (0..width * height).flat_map(|_| [colour[0], colour[1], colour[2], 255]).collect();
            let area = Area { left: 2, top: 2, width: 4, height: 4 };
            let mut planes = Planes::default();
            assert!(to_planes(&pixels, width, area, &mut planes));
            assert_eq!((planes.luma.len(), planes.blue.len(), planes.red.len()), (16, 4, 4));
            let mut back = vec![7u8; (width * height * 4) as usize];
            assert!(paint(&decoded(&planes, 4, 4), &mut back, width, area));
            for (index, pixel) in back.as_chunks::<4>().0.iter().enumerate() {
                let (column, line) = (index as u32 % width, index as u32 / width);
                if (2..6).contains(&column) && (2..6).contains(&line) {
                    for channel in 0..3 {
                        assert!(pixel[channel].abs_diff(colour[channel]) <= 3, "{colour:?} came back as {pixel:?}");
                    }
                    assert_eq!(pixel[3], 7, "alpha is left alone");
                } else {
                    assert_eq!(*pixel, [7, 7, 7, 7], "outside the area nothing is written");
                }
            }
        }
    }

    #[test]
    fn areas_that_do_not_fit_are_refused() {
        let pixels = vec![0u8; 8 * 8 * 4];
        let mut planes = Planes::default();
        assert!(!to_planes(&pixels, 8, Area { left: 6, top: 0, width: 4, height: 4 }, &mut planes));
        assert!(!to_planes(&pixels, 8, Area { left: 0, top: 6, width: 4, height: 4 }, &mut planes));
        assert!(!to_planes(&pixels, 8, Area { left: 0, top: 0, width: 3, height: 4 }, &mut planes));
        assert!(to_planes(&pixels, 8, Area { left: 0, top: 0, width: 4, height: 4 }, &mut planes));
        let mut back = vec![0u8; 8 * 8 * 4];
        // A picture of another size than the area.
        assert!(!paint(&decoded(&planes, 4, 4), &mut back, 8, Area { left: 0, top: 0, width: 6, height: 4 }));
        assert!(!paint(&decoded(&planes, 4, 4), &mut back, 8, Area { left: 6, top: 0, width: 4, height: 4 }));
    }

    fn noise(length: usize) -> Vec<u8> {
        let mut state = 7u32;
        std::iter::repeat_with(|| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state as u8
        })
        .take(length)
        .collect()
    }

    /// Tests every width across several blocks so both full blocks and trailing
    /// pixels are checked against the per-pixel formulas.
    #[test]
    fn rows_of_any_width_match_the_formulas() {
        let stride = 50u32;
        let pixels = noise(stride as usize * 4 * 4);
        let colour_at = |column: usize, line: usize| {
            let start = (line * stride as usize + column) * 4;
            [0, 1, 2].map(|channel| i32::from(pixels[start + channel]))
        };
        for width in (2..=40).step_by(2) {
            let area = Area { left: 3, top: 1, width, height: 2 };
            let wide = width as usize;
            let mut planes = Planes::default();
            assert!(to_planes(&pixels, stride, area, &mut planes));
            for (index, value) in planes.luma.iter().enumerate() {
                let [red, green, blue] = colour_at(3 + index % wide, 1 + index / wide);
                assert_eq!(i32::from(*value), ((66 * red + 129 * green + 25 * blue + 128) >> 8) + 16);
            }
            for column in 0..wide / 2 {
                let four =
                    [(0, 0), (1, 0), (0, 1), (1, 1)].map(|(right, down)| colour_at(3 + column * 2 + right, 1 + down));
                let [red, green, blue] =
                    [0, 1, 2].map(|channel| (four.iter().map(|pixel| pixel[channel]).sum::<i32>() + 2) >> 2);
                let expected_blue = ((-38 * red - 74 * green + 112 * blue + 128) >> 8) + 128;
                let expected_red = ((112 * red - 94 * green - 18 * blue + 128) >> 8) + 128;
                assert_eq!(i32::from(planes.blue[column]), expected_blue);
                assert_eq!(i32::from(planes.red[column]), expected_red);
            }
        }
        for width in 1..=40u32 {
            let (wide, half) = (width as usize, width.div_ceil(2) as usize);
            let values = noise(wide * 2 + half * 2);
            let (luma, chroma) = values.split_at(wide * 2);
            let (blue, red) = chroma.split_at(half);
            let picture = Decoded { width, height: 2, luma, luma_stride: wide, blue, red, chroma_stride: half };
            let mut painted = pixels.clone();
            assert!(paint(&picture, &mut painted, stride, Area { left: 3, top: 1, width, height: 2 }));
            for (index, pixel) in painted.as_chunks::<4>().0.iter().enumerate() {
                let (column, line) = (index % stride as usize, index / stride as usize);
                let before = &pixels[index * 4..index * 4 + 4];
                if !(3..3 + wide).contains(&column) || !(1..3).contains(&line) {
                    assert_eq!(pixel, before);
                    continue;
                }
                let light = 298 * (i32::from(luma[(line - 1) * wide + column - 3]) - 16) + 128;
                let blue = i32::from(blue[(column - 3) / 2]) - 128;
                let red = i32::from(red[(column - 3) / 2]) - 128;
                let clip = |value: i32| (value >> 8).clamp(0, 255) as u8;
                let expected = [
                    clip(light + 409 * red),
                    clip(light - 100 * blue - 208 * red),
                    clip(light + 516 * blue),
                    before[3],
                ];
                assert_eq!(*pixel, expected);
            }
        }
    }

    #[test]
    fn the_extremes_of_every_channel_do_not_overflow() {
        for corner in 0..8 {
            let [red, green, blue] = [1, 2, 4].map(|bit| if corner & bit == 0 { 0 } else { 255 });
            let pixels = [red as u8, green as u8, blue as u8, 255].repeat(64);
            let mut planes = Planes::default();
            assert!(to_planes(&pixels, 32, Area { left: 0, top: 0, width: 32, height: 2 }, &mut planes));
            let luma = (((66 * red + 129 * green + 25 * blue + 128) >> 8) + 16) as u8;
            let blue_value = (((-38 * red - 74 * green + 112 * blue + 128) >> 8) + 128) as u8;
            let red_value = (((112 * red - 94 * green - 18 * blue + 128) >> 8) + 128) as u8;
            assert!(planes.luma.iter().all(|value| *value == luma));
            assert!(planes.blue.iter().all(|value| *value == blue_value));
            assert!(planes.red.iter().all(|value| *value == red_value));
        }
    }

    /// Includes luma and chroma combinations that no RGB encoder produces,
    /// since a decoder may output any values.
    #[test]
    fn any_brightness_and_colours_paint_as_the_formulas_say() {
        let clip = |value: i32| (value >> 8).clamp(0, 255) as u8;
        let luma: Vec<u8> = (0..=255).collect();
        let mut painted = vec![9u8; 256 * 4];
        for blue in (0..=255u8).step_by(5) {
            for red in (0..=255u8).step_by(5) {
                let (blues, reds) = ([blue; 128], [red; 128]);
                paint_row(&luma, &blues, &reds, &mut painted);
                let (blue, red) = (i32::from(blue) - 128, i32::from(red) - 128);
                for (light, pixel) in painted.as_chunks::<4>().0.iter().enumerate() {
                    let light = 298 * (light as i32 - 16) + 128;
                    let green = clip(light - 100 * blue - 208 * red);
                    assert_eq!(*pixel, [clip(light + 409 * red), green, clip(light + 516 * blue), 9]);
                }
            }
        }
    }

    #[test]
    fn one_see_through_pixel_anywhere_is_found() {
        let (width, height) = (24u32, 3u32);
        let solid = [1, 2, 3, 255].repeat((width * height) as usize);
        for wide in 1..=19 {
            let area = Area { left: 2, top: 1, width: wide, height: 1 };
            assert!(opaque(&solid, width, area));
            for column in 0..width {
                let mut pixels = solid.clone();
                pixels[((width + column) * 4 + 3) as usize] = 254;
                let inside = (2..2 + wide).contains(&column);
                assert_eq!(opaque(&pixels, width, area), !inside, "pixel {column}, area {wide} wide");
            }
        }
    }
}
