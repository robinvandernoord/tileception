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

fn luma(red: i32, green: i32, blue: i32) -> u8 {
    (((66 * red + 129 * green + 25 * blue + 128) >> 8) + 16) as u8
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
        for (column, (above, below)) in upper.as_chunks::<8>().0.iter().zip(lower.as_chunks::<8>().0).enumerate() {
            let mut sum = [0i32; 3];
            for (index, pixel) in [&above[..4], &above[4..], &below[..4], &below[4..]].into_iter().enumerate() {
                let (red, green, blue) = (i32::from(pixel[0]), i32::from(pixel[1]), i32::from(pixel[2]));
                let value = luma(red, green, blue);
                match index {
                    0 => luma_upper[column * 2] = value,
                    1 => luma_upper[column * 2 + 1] = value,
                    2 => luma_lower[column * 2] = value,
                    _ => luma_lower[column * 2 + 1] = value,
                }
                sum[0] += red;
                sum[1] += green;
                sum[2] += blue;
            }
            // The four pixels' mean colour, rounded.
            let [red, green, blue] = sum.map(|channel| (channel + 2) >> 2);
            blue_row[column] = (((-38 * red - 74 * green + 112 * blue + 128) >> 8) + 128) as u8;
            red_row[column] = (((112 * red - 94 * green - 18 * blue + 128) >> 8) + 128) as u8;
        }
    }
    true
}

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
        pixels[start..start + area.width as usize * 4].as_chunks::<4>().0.iter().all(|pixel| pixel[3] == 255)
    })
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
    let clip = |value: i32| (value >> 8).clamp(0, 255) as u8;
    for line in 0..tall {
        let luma_row = &decoded.luma[line * decoded.luma_stride..line * decoded.luma_stride + wide];
        let chroma = (line / 2) * decoded.chroma_stride;
        let blue_row = &decoded.blue[chroma..chroma + wide.div_ceil(2)];
        let red_row = &decoded.red[chroma..chroma + wide.div_ceil(2)];
        let start = (area.top as usize + line) * stride + area.left as usize * 4;
        let row = &mut pixels[start..start + wide * 4];
        for (column, pixel) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let light = 298 * (i32::from(luma_row[column]) - 16) + 128;
            let blue = i32::from(blue_row[column / 2]) - 128;
            let red = i32::from(red_row[column / 2]) - 128;
            pixel[0] = clip(light + 409 * red);
            pixel[1] = clip(light - 100 * blue - 208 * red);
            pixel[2] = clip(light + 516 * blue);
        }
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
}
