//! Cropping a video to an area, and hiding areas of it under pixelated
//! blocks, both for the whole clip. The area is picked on one still frame,
//! which [`still_frame`] takes; the compositor shows it in its screenshot
//! picker. Both re-encode the video with the container's usual encoder and
//! copy the sound as it is.
//!
//! An area does not follow anything that moves: it stays where it was put,
//! from the first frame to the last.

use std::{
    path::Path,
    process::{Command, Stdio},
};

use serde::{Deserialize, Serialize};

/// An area of a video, in the pixels of its frames as FFmpeg shows them
/// (turned upright, as a phone recorded them). Left, top, width and height
/// are even, as yuv420p video needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Region {
    pub left: u32,
    pub top: u32,
    pub width: u32,
    pub height: u32,
}

/// Rounds to the nearest even number, halves up.
fn even(value: u32) -> u32 {
    value.saturating_add(1) / 2 * 2
}

impl Region {
    /// The area from `left`, `top`, `width` wide and `height` high, rounded
    /// to even numbers and cut to a frame of `frame` pixels. None when
    /// nothing of at least two by two pixels is left.
    pub fn fit(left: u32, top: u32, width: u32, height: u32, frame: (u32, u32)) -> Option<Region> {
        // An odd frame has a last row or column no even area can reach.
        let (most_x, most_y) = (frame.0 / 2 * 2, frame.1 / 2 * 2);
        let right = even(left.saturating_add(width)).min(most_x);
        let bottom = even(top.saturating_add(height)).min(most_y);
        let (left, top) = (even(left).min(right), even(top).min(bottom));
        let region = Region { left, top, width: right - left, height: bottom - top };
        (region.width >= 2 && region.height >= 2).then_some(region)
    }

    /// `left,top,width,height`, as the command line takes it.
    pub fn parse(text: &str) -> Result<(u32, u32, u32, u32), String> {
        let numbers: Vec<u32> = text
            .split(',')
            .map(|number| number.trim().parse::<u32>())
            .collect::<Result<_, _>>()
            .map_err(|_| format!("{text:?} is not left,top,width,height in pixels"))?;
        match numbers.as_slice() {
            [left, top, width, height] => Ok((*left, *top, *width, *height)),
            _ => Err(format!("{text:?} is not left,top,width,height in pixels")),
        }
    }

    /// How big a pixelated block is, in the video's pixels: an eighth of
    /// the area's shorter side, at least 8, so a block covers enough to
    /// hide what is under it.
    fn block(&self) -> u32 {
        (self.width.min(self.height) / 8).max(8)
    }
}

/// FFmpeg's arguments after its input that crop the video to `region`.
pub fn crop_args(region: Region) -> Vec<String> {
    let Region { left, top, width, height } = region;
    ["-vf".into(), format!("crop={width}:{height}:{left}:{top}"), "-c:a".into(), "copy".into()].into()
}

/// The filter graph that pixelates each region: the video is split, each
/// copy is cut to its region, shrunk by the block size to the average of
/// each block, grown back with the nearest pixel, and laid over the video
/// where it was cut from. Averaging, as the picture editor does, keeps no
/// pixel of what was there.
pub fn redact_graph(regions: &[Region]) -> String {
    let count = regions.len();
    let mut graph = format!("[0:v]split={}[base]", count + 1);
    graph.extend((0..count).map(|index| format!("[cut{index}]")));
    for (index, region) in regions.iter().enumerate() {
        let Region { left, top, width, height } = *region;
        let block = region.block();
        let (small_w, small_h) = (width.div_ceil(block).max(1), height.div_ceil(block).max(1));
        graph.push_str(&format!(
            ";[cut{index}]crop={width}:{height}:{left}:{top},scale={small_w}:{small_h}:flags=area,\
             scale={width}:{height}:flags=neighbor[blocks{index}]"
        ));
    }
    let mut under = "base".to_string();
    for (index, region) in regions.iter().enumerate() {
        let over = if index + 1 == count { "v".to_string() } else { format!("over{index}") };
        graph.push_str(&format!(";[{under}][blocks{index}]overlay={}:{}[{over}]", region.left, region.top));
        under = over;
    }
    graph
}

/// FFmpeg's arguments after its input that pixelate `regions`. Only the
/// first video stream and the sound are kept.
pub fn redact_args(regions: &[Region]) -> Vec<String> {
    let mut args: Vec<String> = vec!["-filter_complex".into(), redact_graph(regions)];
    args.extend(["-map", "[v]", "-map", "0:a?", "-c:a", "copy"].map(String::from));
    args
}

/// A still frame for picking an area on: what it shows and where it was taken.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    /// Seconds into the video.
    pub time: f64,
}

/// Where a frame is taken when none is asked for: a tenth into the video,
/// time most five seconds in, since the first frames are often black.
pub fn frame_time(duration: Option<f64>) -> f64 {
    duration.filter(|seconds| seconds.is_finite()).map_or(0.0, |seconds| (seconds * 0.1).clamp(0.0, 5.0))
}

/// How long a video is, from ffprobe, when it says.
fn duration(video: &Path) -> Option<f64> {
    let output = Command::new("ffprobe")
        .args(["-v", "error", "-show_entries", "format=duration", "-of", "default=noprint_wrappers=1:nokey=1"])
        .arg(video)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    String::from_utf8_lossy(&output.stdout).trim().parse().ok()
}

/// A PNG's width and height, from its header.
pub fn png_size(bytes: &[u8]) -> Option<(u32, u32)> {
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") || bytes.get(12..16) != Some(b"IHDR") {
        return None;
    }
    let number = |range: std::ops::Range<usize>| Some(u32::from_be_bytes(bytes.get(range)?.try_into().ok()?));
    Some((number(16..20)?, number(20..24)?))
}

/// Writes one frame of `video` to `out` as a PNG, `time` seconds in or where
/// [`frame_time`] says. Its size is read from the PNG: FFmpeg turns the
/// frame upright, as it does for the filters that crop and pixelate.
pub fn still_frame(video: &Path, out: &Path, time: Option<f64>) -> Result<Frame, String> {
    let time = time.unwrap_or_else(|| frame_time(duration(video)));
    let take = |time: f64| -> Result<(), String> {
        let output = Command::new("ffmpeg")
            .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y", "-ss", &format!("{time:.3}"), "-i"])
            .arg(video)
            .args(["-map", "0:v:0", "-frames:v", "1", "-update", "1"])
            .arg(out)
            .stdin(Stdio::null())
            .output()
            .map_err(|error| format!("cannot run ffmpeg: {error}"))?;
        if output.status.success() && out.is_file() {
            return Ok(());
        }
        let said = String::from_utf8_lossy(&output.stderr);
        let line = said.lines().map(str::trim).rfind(|line| !line.is_empty()).unwrap_or("");
        Err(if line.is_empty() { "ffmpeg made no frame".into() } else { format!("ffmpeg: {line}") })
    };
    let _ = std::fs::remove_file(out);
    // Past the end there is no frame; the first one will do.
    let time = match take(time) {
        Ok(()) => time,
        Err(_) if time > 0.0 => take(0.0).map(|()| 0.0)?,
        Err(error) => return Err(error),
    };
    let bytes = std::fs::read(out).map_err(|error| format!("{}: {error}", out.display()))?;
    let (width, height) = png_size(&bytes).ok_or("ffmpeg did not write a PNG")?;
    Ok(Frame { width, height, time })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "tests unwrap their setup")]
mod tests {
    use std::path::PathBuf;

    use super::*;

    #[test]
    fn regions_are_even_and_inside_the_frame() {
        let frame = (320, 240);
        assert_eq!(Region::fit(20, 10, 160, 120, frame), Some(Region { left: 20, top: 10, width: 160, height: 120 }));
        // Odd numbers round to the nearest even one, halves up.
        assert_eq!(Region::fit(21, 9, 159, 121, frame), Some(Region { left: 22, top: 10, width: 158, height: 120 }));
        // Past the edges: cut to the frame.
        assert_eq!(Region::fit(300, 200, 100, 100, frame), Some(Region { left: 300, top: 200, width: 20, height: 40 }));
        // An odd frame loses its last column and row.
        assert_eq!(Region::fit(0, 0, 999, 999, (321, 241)), Some(Region { left: 0, top: 0, width: 320, height: 240 }));
        // A pixel wide rounds to two; nothing wide, or outside, is nothing.
        assert_eq!(Region::fit(10, 10, 1, 50, frame), Some(Region { left: 10, top: 10, width: 2, height: 50 }));
        assert_eq!(Region::fit(10, 10, 0, 50, frame), None);
        assert_eq!(Region::fit(400, 10, 50, 50, frame), None);
        assert_eq!(Region::fit(u32::MAX, 0, u32::MAX, 10, frame), None);
    }

    #[test]
    fn regions_are_read_from_the_command_line() {
        assert_eq!(Region::parse("20,10,160,120"), Ok((20, 10, 160, 120)));
        assert_eq!(Region::parse(" 1, 2 ,3,4"), Ok((1, 2, 3, 4)));
        assert!(Region::parse("1,2,3").is_err());
        assert!(Region::parse("1,2,3,-4").is_err());
        assert!(Region::parse("a,b,c,d").is_err());
    }

    #[test]
    fn cropping_is_one_filter() {
        let region = Region { left: 20, top: 10, width: 160, height: 120 };
        assert_eq!(crop_args(region), ["-vf", "crop=160:120:20:10", "-c:a", "copy"]);
    }

    #[test]
    fn each_region_is_pixelated_in_its_place() {
        let one = [Region { left: 20, top: 10, width: 80, height: 60 }];
        assert_eq!(
            redact_graph(&one),
            "[0:v]split=2[base][cut0];\
             [cut0]crop=80:60:20:10,scale=10:8:flags=area,scale=80:60:flags=neighbor[blocks0];\
             [base][blocks0]overlay=20:10[v]"
        );
        let two = [
            Region { left: 20, top: 10, width: 80, height: 60 },
            Region { left: 100, top: 100, width: 200, height: 120 },
        ];
        // The second has blocks of 15: an eighth of 120.
        assert_eq!(
            redact_graph(&two),
            "[0:v]split=3[base][cut0][cut1];\
             [cut0]crop=80:60:20:10,scale=10:8:flags=area,scale=80:60:flags=neighbor[blocks0];\
             [cut1]crop=200:120:100:100,scale=14:8:flags=area,scale=200:120:flags=neighbor[blocks1];\
             [base][blocks0]overlay=20:10[over0];\
             [over0][blocks1]overlay=100:100[v]"
        );
        let args = redact_args(&one);
        assert_eq!(args[0], "-filter_complex");
        assert_eq!(args[2..], ["-map", "[v]", "-map", "0:a?", "-c:a", "copy"]);
    }

    #[test]
    fn frames_are_taken_past_the_black_start() {
        assert_eq!(frame_time(None), 0.0);
        assert_eq!(frame_time(Some(2.0)), 0.2);
        assert_eq!(frame_time(Some(600.0)), 5.0);
        assert_eq!(frame_time(Some(f64::NAN)), 0.0);
        assert_eq!(png_size(b"not a picture"), None);
    }

    fn ffmpeg_here() -> bool {
        Command::new("ffmpeg").arg("-version").output().is_ok_and(|output| output.status.success())
    }

    /// The width and height of a video's first stream, from ffprobe.
    fn video_size(video: &Path) -> (u32, u32) {
        let output = Command::new("ffprobe")
            .args(["-v", "error", "-select_streams", "v:0", "-show_entries", "stream=width,height", "-of", "csv=p=0"])
            .arg(video)
            .output()
            .unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        let (width, height) = text.trim().split_once(',').unwrap();
        (width.parse().unwrap(), height.parse().unwrap())
    }

    /// One frame of a video as RGB, a second in.
    fn frame_pixels(video: &Path, out: &Path) -> image::RgbImage {
        still_frame(video, out, Some(1.0)).unwrap();
        image::open(out).unwrap().to_rgb8()
    }

    /// Makes clips with FFmpeg, crops and pixelates them with the steps the
    /// jobs run, and looks at the result. Skipped without FFmpeg.
    #[test]
    fn videos_are_cropped_and_pixelated_for_real() {
        if !ffmpeg_here() {
            return;
        }
        use crate::jobs::{Caps, Handle, Job, Outcome, carry_out, place};
        let root = std::env::temp_dir().join(format!("tileception-video-region-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let clip = root.join("clip.mp4");
        let made = Command::new("ffmpeg")
            .args(["-loglevel", "error", "-f", "lavfi", "-i", "testsrc=duration=2:size=320x240:rate=10"])
            .args(["-f", "lavfi", "-i", "sine=frequency=440:duration=2", "-pix_fmt", "yuv420p", "-c:a", "aac"])
            .arg(&clip)
            .status()
            .unwrap();
        assert!(made.success());
        if Caps::current().has("ffmpeg") {
            // The frame the picker shows is the video's size.
            let frame = still_frame(&clip, &root.join("frame.png"), None).unwrap();
            assert_eq!((frame.width, frame.height), (320, 240));
            assert!((frame.time - 0.2).abs() < 1e-9);
            assert_eq!(image::image_dimensions(root.join("frame.png")).unwrap(), (320, 240));
            // Asked for past the end, the first frame is taken.
            assert_eq!(still_frame(&clip, &root.join("late.png"), Some(60.0)).unwrap().time, 0.0);
        }
        let mut number = 0;
        let mut finish = |job: Job| -> PathBuf {
            number += 1;
            match carry_out(&job, &root.join(format!("stage-{number}")), &Handle::default()) {
                Outcome::Done(outputs) => place(&outputs).unwrap().remove(0),
                other => panic!("{:?} ended as {other:?}", job.recipe),
            }
        };
        let crop = Region { left: 20, top: 10, width: 160, height: 120 };
        let cropped = finish(Job::video_region(clip.clone(), vec![crop], false, "Crop".into()));
        assert_eq!(cropped, root.join("clip cropped.mp4"));
        assert_eq!(video_size(&cropped), (160, 120));

        // A checkerboard of 4-pixel squares: every block of 8 holds both
        // colours, and averages to grey.
        let checks = root.join("checks.mkv");
        let board = "testsrc=duration=2:size=320x240:rate=10,\
                     geq=lum='if(mod(floor(X/4)+floor(Y/4),2),235,16)':cb=128:cr=128";
        let made = Command::new("ffmpeg")
            .args(["-loglevel", "error", "-f", "lavfi", "-i", board, "-pix_fmt", "yuv420p", "-c:v", "libx264"])
            .arg(&checks)
            .status()
            .unwrap();
        assert!(made.success());
        let hidden = Region { left: 100, top: 60, width: 96, height: 64 };
        let corner = Region { left: 0, top: 176, width: 64, height: 64 };
        let redacted = finish(Job::video_region(checks.clone(), vec![hidden, corner], true, "Redact".into()));
        assert_eq!(redacted, root.join("checks redacted.mkv"));
        assert_eq!(video_size(&redacted), (320, 240));
        let before = frame_pixels(&checks, &root.join("before.png"));
        let after = frame_pixels(&redacted, &root.join("after.png"));
        // How far apart the darkest and lightest pixels are, from `left`, `top`.
        let spread = |picture: &image::RgbImage, left: u32, top: u32, side: u32| {
            let lights: Vec<u8> = (left..left + side)
                .flat_map(|column| (top..top + side).map(move |row| (column, row)))
                .map(|(column, row)| picture.get_pixel(column, row).0[1])
                .collect();
            lights.iter().max().unwrap_or(&0) - lights.iter().min().unwrap_or(&0)
        };
        // Outside: the checks are still there.
        for (left, top) in [(8, 8), (240, 16), (240, 200), (40, 96)] {
            assert!(spread(&before, left, top, 8) > 150 && spread(&after, left, top, 8) > 150, "{left}, {top}");
        }
        // Inside: the middle of each block is one grey.
        for region in [hidden, corner] {
            for (column, row) in [(0, 0), (1, 2), (5, 3), (7, 7)] {
                let (left, top) = (region.left + column * 8 + 2, region.top + row * 8 + 2);
                assert!(spread(&before, left - 2, top - 2, 8) > 150);
                assert!(spread(&after, left, top, 4) < 30, "block {column}, {row} of {region:?} is not flat");
                let grey = after.get_pixel(left, top).0[1];
                assert!((90..170).contains(&grey), "block {column}, {row} of {region:?} is {grey}, not grey");
            }
        }
        std::fs::remove_dir_all(&root).unwrap();
    }
}
