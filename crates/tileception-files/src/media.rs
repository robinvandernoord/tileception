//! A part of a clip or a recording: the times it starts and ends, as typed
//! and as shown, how FFmpeg cuts it out or covers it, and what the range
//! selector needs before it opens (how long the file is, and a strip of
//! frames or a picture of the sound to choose the part on).
//!
//! Times are whole milliseconds. Trimming copies the streams as they are
//! when the part starts at the beginning, which is exact and loses
//! nothing. A video part that starts later is encoded again, picture and
//! sound, because a copy can only start at a keyframe, which may be seconds
//! early, and copied sound would then start early too. Sound alone is
//! always copied: each of its packets can start a copy, so it is accurate
//! to a few hundredths of a second.

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use serde::{Deserialize, Serialize};

use crate::jobs::extension;

/// A part of a file, in milliseconds from its start.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Span {
    pub start: u64,
    pub end: u64,
}

impl Span {
    /// A part from `start` to `end`, if it is one: it ends after it starts.
    pub fn new(start: u64, end: u64) -> Option<Span> {
        (end > start).then_some(Span { start, end })
    }

    pub fn length(&self) -> u64 {
        self.end - self.start
    }
}

/// What is done with the chosen part.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Cut {
    /// Only the part is kept.
    Trim,
    /// The part's sound is replaced with a tone.
    Bleep,
    /// The part's sound is replaced with silence.
    Silence,
}

impl Cut {
    /// The word on the selector's button that does it.
    pub fn verb(self) -> &'static str {
        match self {
            Cut::Trim => "Trim",
            Cut::Bleep => "Bleep",
            Cut::Silence => "Silence",
        }
    }
}

/// A time as typed: `90`, `1:30`, `1:02:03`, with a fraction of a second
/// such as `1:30.25` or `1:30,25`, or `1m30s`, `2h5m`, `45.5s`.
pub fn parse_time(text: &str) -> Option<u64> {
    let text = text.trim().replace(',', ".");
    if text.is_empty() {
        return None;
    }
    let seconds = |part: &str| -> Option<f64> {
        let number = !part.is_empty()
            && part.chars().all(|character| character.is_ascii_digit() || character == '.')
            && part.chars().filter(|character| *character == '.').count() <= 1
            && part != ".";
        number.then(|| part.parse::<f64>().ok()).flatten()
    };
    let total = if text.contains(':') {
        let parts: Vec<&str> = text.split(':').collect();
        if parts.len() > 3 {
            return None;
        }
        let (last, whole) = parts.split_last()?;
        let mut total = 0.0;
        for part in whole {
            if part.contains('.') {
                return None;
            }
            total = total * 60.0 + seconds(part)?;
        }
        let last = seconds(last)?;
        // Minutes and seconds after a colon stay under 60.
        if last >= 60.0 || whole.iter().skip(1).any(|part| part.parse::<u32>().is_ok_and(|minutes| minutes >= 60)) {
            return None;
        }
        total * 60.0 + last
    } else if text.ends_with(['h', 'm', 's']) {
        let mut total = 0.0;
        let mut number = String::new();
        let mut last_unit = 4;
        for character in text.chars() {
            let (unit, scale) = match character {
                'h' => (0, 3600.0),
                'm' => (1, 60.0),
                's' => (2, 1.0),
                other => {
                    number.push(other);
                    continue;
                }
            };
            // Each unit once, larger ones first.
            if last_unit != 4 && unit <= last_unit {
                return None;
            }
            last_unit = unit;
            total += seconds(&number)? * scale;
            number.clear();
        }
        total
    } else {
        seconds(&text)?
    };
    (total.is_finite() && total >= 0.0).then(|| (total * 1000.0).round() as u64)
}

/// A time as shown: `0:05.250`, `12:30.000`, `1:02:03.500`.
pub fn format_time(milliseconds: u64) -> String {
    let (hours, rest) = (milliseconds / 3_600_000, milliseconds % 3_600_000);
    let (minutes, rest) = (rest / 60_000, rest % 60_000);
    let (seconds, thousandths) = (rest / 1000, rest % 1000);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}.{thousandths:03}")
    } else {
        format!("{minutes}:{seconds:02}.{thousandths:03}")
    }
}

/// A time as FFmpeg takes it: seconds, `5.25`.
fn seconds(milliseconds: u64) -> String {
    format!("{}.{:03}", milliseconds / 1000, milliseconds % 1000)
}

const QUIET: [&str; 5] = ["-nostdin", "-hide_banner", "-loglevel", "error", "-y"];

/// Whether a file is a video, by its name.
pub fn is_video(path: &Path) -> bool {
    matches!(extension(path).as_str(), "mp4" | "m4v" | "mov" | "mkv" | "webm" | "avi" | "wmv")
}

/// How a video is encoded again when a part that starts later than its
/// beginning is cut out, by its format, and the encoders that needs.
pub fn encoders(path: &Path) -> (&'static [&'static str], &'static [&'static str]) {
    match extension(path).as_str() {
        "webm" => (
            &["-c:v", "libvpx-vp9", "-crf", "30", "-b:v", "0", "-c:a", "libopus", "-b:a", "160k"],
            &["libvpx-vp9", "libopus"],
        ),
        "avi" => (&["-c:v", "mpeg4", "-q:v", "3", "-c:a", "libmp3lame", "-q:a", "2"], &["mpeg4", "libmp3lame"]),
        "wmv" => (&["-c:v", "wmv2", "-q:v", "3", "-c:a", "wmav2", "-b:a", "192k"], &["wmv2", "wmav2"]),
        _ => (
            &[
                "-c:v", "libx264", "-crf", "18", "-preset", "medium", "-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a",
                "192k",
            ],
            &["libx264", "aac"],
        ),
    }
}

/// FFmpeg's arguments for `out`: only `span` of `input`.
pub fn trim_args(input: &Path, span: Span, out: &Path) -> Vec<OsString> {
    let mut args: Vec<OsString> = QUIET.iter().map(OsString::from).collect();
    if span.start > 0 {
        args.extend(["-ss".into(), seconds(span.start).into()]);
    }
    args.extend(["-i".into(), input.as_os_str().to_os_string(), "-t".into(), seconds(span.length()).into()]);
    if span.start > 0 && is_video(input) {
        args.extend(["-map", "0:v:0", "-map", "0:a?"].map(OsString::from));
        args.extend(encoders(input).0.iter().map(OsString::from));
    } else {
        let copy = ["-map", "0:v?", "-map", "0:a?", "-map", "0:s?", "-c", "copy", "-avoid_negative_ts", "make_zero"];
        args.extend(copy.map(OsString::from));
    }
    args.extend(["-map_metadata".into(), "0".into(), out.as_os_str().to_os_string()]);
    args
}

/// FFmpeg's arguments for `out`: `input` with the sound of `span` replaced
/// by a tone, or by silence. A picture, such as a video's or an album
/// cover, is copied as it is.
pub fn cover_args(input: &Path, span: Span, tone: bool, out: &Path) -> Vec<OsString> {
    let (from, until) = (seconds(span.start), seconds(span.end));
    let during = format!("between(t,{from},{until})");
    let mut args: Vec<OsString> = QUIET.iter().map(OsString::from).collect();
    args.extend(["-i".into(), input.as_os_str().to_os_string()]);
    if tone {
        // A 1 kHz tone at -12 dB, heard only during the part.
        let graph = format!(
            "[0:a:0]volume=0:enable='{during}'[kept];\
             sine=frequency=1000:sample_rate=48000,volume=2,volume=0:enable='not({during})'[tone];\
             [kept][tone]amix=inputs=2:duration=first:normalize=0[sound]"
        );
        args.extend(["-filter_complex".into(), graph.into(), "-map".into(), "[sound]".into()]);
    } else {
        args.extend(["-map".into(), "0:a:0".into(), "-af".into(), format!("volume=0:enable='{during}'").into()]);
    }
    args.extend(["-map", "0:v?", "-c:v", "copy", "-map_metadata", "0"].map(OsString::from));
    args.push(out.as_os_str().to_os_string());
    args
}

/// What the range selector needs to know about a file before it opens.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Probe {
    /// How long it plays, in milliseconds.
    pub duration: u64,
    pub video: bool,
    pub audio: bool,
    /// A PNG to choose on: frames side by side for a video, the sound's
    /// waveform otherwise. Missing when it could not be made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<PathBuf>,
    /// How many frames are in it, side by side; 0 for a waveform.
    #[serde(default)]
    pub frames: u32,
}

/// Frames in a video's strip.
pub const FRAMES: u32 = 10;

/// How long `input` plays and what it holds, with ffprobe, and a preview
/// written to `preview` when one is asked for: `FRAMES` frames for a
/// video, or a waveform, `width` pixels wide and `height` high.
pub fn probe(input: &Path, preview: Option<&Path>, width: u32, height: u32) -> Result<Probe, String> {
    let output = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration:stream=codec_type:stream_disposition=attached_pic",
            "-of",
            "json",
        ])
        .arg(input)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("cannot run ffprobe: {error}"))?;
    if !output.status.success() {
        let said = String::from_utf8_lossy(&output.stderr);
        // It names the file itself.
        let said = said.lines().map(str::trim).rfind(|line| !line.is_empty());
        return Err(said.map_or_else(|| format!("{}: not a sound or video", input.display()), String::from));
    }
    let mut probe = read_probe(&String::from_utf8_lossy(&output.stdout))?;
    if let Some(preview) = preview {
        let made = if probe.video {
            filmstrip(input, probe.duration, preview, width, height)
        } else {
            waveform(input, preview, width, height)
        };
        match made {
            Ok(()) => {
                probe.preview = Some(preview.to_path_buf());
                probe.frames = if probe.video { FRAMES } else { 0 };
            }
            Err(error) => tracing::warn!("no preview of {}: {error}", input.display()),
        }
    }
    Ok(probe)
}

/// What ffprobe's JSON says. A cover picture is not a video.
fn read_probe(json: &str) -> Result<Probe, String> {
    #[derive(Deserialize)]
    struct Disposition {
        #[serde(default)]
        attached_pic: u8,
    }
    #[derive(Deserialize)]
    struct Stream {
        codec_type: String,
        disposition: Option<Disposition>,
    }
    #[derive(Deserialize)]
    struct Format {
        duration: Option<String>,
    }
    #[derive(Deserialize)]
    struct Probed {
        #[serde(default)]
        streams: Vec<Stream>,
        format: Format,
    }
    let probed: Probed =
        serde_json::from_str(json).map_err(|error| format!("ffprobe said what is not understood: {error}"))?;
    let seconds: f64 = probed
        .format
        .duration
        .as_deref()
        .and_then(|duration| duration.parse().ok())
        .filter(|seconds: &f64| seconds.is_finite() && *seconds > 0.0)
        .ok_or("it has no length to trim")?;
    let picture = |stream: &&Stream| {
        stream.codec_type == "video"
            && stream.disposition.as_ref().is_none_or(|disposition| disposition.attached_pic == 0)
    };
    Ok(Probe {
        duration: (seconds * 1000.0).round() as u64,
        video: probed.streams.iter().any(|stream| picture(&stream)),
        audio: probed.streams.iter().any(|stream| stream.codec_type == "audio"),
        preview: None,
        frames: 0,
    })
}

fn ffmpeg(args: Vec<OsString>) -> Result<(), String> {
    let output = Command::new("ffmpeg")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .output()
        .map_err(|error| format!("cannot run ffmpeg: {error}"))?;
    if output.status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(&output.stderr);
    Err(said.lines().map(str::trim).rfind(|line| !line.is_empty()).unwrap_or("ffmpeg failed").to_string())
}

/// Clips longer than this have their strip's frames found by seeking.
const SEEK_FROM: u64 = 60_000;

/// `FRAMES` frames spread over the video, side by side. A long video has
/// each found by seeking, so it is as quick as a short one; a short one,
/// where a seek can land past its last frame, is read through.
fn filmstrip(input: &Path, duration: u64, out: &Path, width: u32, height: u32) -> Result<(), String> {
    let frame_width = (width / FRAMES).max(2) & !1;
    let height = height.max(2) & !1;
    let fit = format!(
        "scale={frame_width}:{height}:force_original_aspect_ratio=increase,crop={frame_width}:{height},setsar=1"
    );
    if duration > SEEK_FROM {
        let mut args: Vec<OsString> = QUIET.iter().map(OsString::from).collect();
        let mut graph = String::new();
        for index in 0..FRAMES {
            let time = duration * u64::from(2 * index + 1) / u64::from(2 * FRAMES);
            args.extend(["-ss".into(), seconds(time).into(), "-i".into(), input.as_os_str().to_os_string()]);
            graph.push_str(&format!("[{index}:v:0]{fit}[f{index}];"));
        }
        for index in 0..FRAMES {
            graph.push_str(&format!("[f{index}]"));
        }
        graph.push_str(&format!("hstack=inputs={FRAMES}"));
        args.extend(["-filter_complex".into(), graph.into(), "-frames:v".into(), "1".into()]);
        args.push(out.as_os_str().to_os_string());
        if ffmpeg(args).is_ok() {
            return Ok(());
        }
    }
    let mut args: Vec<OsString> = QUIET.iter().map(OsString::from).collect();
    args.extend(["-i".into(), input.as_os_str().to_os_string(), "-map".into(), "0:v:0".into()]);
    let rate = format!("fps={FRAMES}/{},{fit},tile={FRAMES}x1", seconds(duration.max(1)));
    args.extend(["-vf".into(), rate.into(), "-frames:v".into(), "1".into(), out.as_os_str().to_os_string()]);
    ffmpeg(args)
}

/// The sound's waveform, white on nothing.
fn waveform(input: &Path, out: &Path, width: u32, height: u32) -> Result<(), String> {
    let mut args: Vec<OsString> = QUIET.iter().map(OsString::from).collect();
    args.extend(["-i".into(), input.as_os_str().to_os_string()]);
    let graph = format!("[0:a:0]aformat=channel_layouts=mono,showwavespic=s={width}x{height}:colors=white");
    args.extend(["-filter_complex".into(), graph.into(), "-frames:v".into(), "1".into()]);
    args.push(out.as_os_str().to_os_string());
    ffmpeg(args)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "tests unwrap their setup")]
mod tests {
    use super::*;

    #[test]
    fn times_are_read_as_people_write_them() {
        assert_eq!(parse_time("90"), Some(90_000));
        assert_eq!(parse_time(" 1:30 "), Some(90_000));
        assert_eq!(parse_time("1:30.25"), Some(90_250));
        assert_eq!(parse_time("1:30,25"), Some(90_250));
        assert_eq!(parse_time("00:00:05"), Some(5000));
        assert_eq!(parse_time("1:02:03.5"), Some(3_723_500));
        assert_eq!(parse_time("1m30s"), Some(90_000));
        assert_eq!(parse_time("2h5m"), Some(7_500_000));
        assert_eq!(parse_time("45.5s"), Some(45_500));
        assert_eq!(parse_time(".5"), Some(500));
        for wrong in ["", "abc", "1:60", "1:75:00", "1:2:3:4", "1.5:30", "5s1m", "1..2", "-3", ".", "1:", "m"] {
            assert_eq!(parse_time(wrong), None, "{wrong:?}");
        }
    }

    #[test]
    fn times_are_shown_to_the_millisecond() {
        assert_eq!(format_time(0), "0:00.000");
        assert_eq!(format_time(5250), "0:05.250");
        assert_eq!(format_time(750_000), "12:30.000");
        assert_eq!(format_time(3_723_500), "1:02:03.500");
        for milliseconds in [0, 999, 61_001, 3_599_999, 3_600_000, 86_400_123] {
            assert_eq!(parse_time(&format_time(milliseconds)), Some(milliseconds));
        }
        assert_eq!(seconds(5250), "5.250");
    }

    #[test]
    fn a_span_ends_after_it_starts() {
        assert_eq!(Span::new(5, 5), None);
        assert_eq!(Span::new(6, 5), None);
        assert_eq!(Span::new(5, 9).map(|span| span.length()), Some(4));
    }

    fn words(args: &[OsString]) -> String {
        args.iter().map(|arg| arg.to_string_lossy()).collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn trimming_copies_unless_the_picture_must_start_between_keyframes() {
        let out = Path::new("/s/out.mp4");
        let from_start = words(&trim_args(Path::new("/v/clip.mp4"), Span { start: 0, end: 4200 }, out));
        assert_eq!(
            from_start,
            "-nostdin -hide_banner -loglevel error -y -i /v/clip.mp4 -t 4.200 -map 0:v? -map 0:a? -map 0:s? \
             -c copy -avoid_negative_ts make_zero -map_metadata 0 /s/out.mp4"
        );
        let later = words(&trim_args(Path::new("/v/clip.mp4"), Span { start: 3400, end: 7600 }, out));
        assert!(later.contains("-ss 3.400 -i /v/clip.mp4 -t 4.200"), "{later}");
        assert!(later.contains("-map 0:v:0 -map 0:a? -c:v libx264") && later.contains("-c:a aac"), "{later}");
        let webm = words(&trim_args(Path::new("/v/clip.webm"), Span { start: 1000, end: 2000 }, out));
        assert!(webm.contains("libvpx-vp9"), "{webm}");
        let sound = words(&trim_args(Path::new("/a/song.mp3"), Span { start: 1500, end: 4500 }, out));
        assert!(sound.contains("-ss 1.500 -i /a/song.mp3 -t 3.000") && sound.contains("-c copy"), "{sound}");
    }

    #[test]
    fn covering_replaces_only_the_part() {
        let out = Path::new("/s/out.mp3");
        let bleep = words(&cover_args(Path::new("/a/talk.mp3"), Span { start: 2500, end: 5000 }, true, out));
        assert!(bleep.contains("volume=0:enable='between(t,2.500,5.000)'"), "{bleep}");
        assert!(bleep.contains("sine=frequency=1000") && bleep.contains("-map [sound]"), "{bleep}");
        let hush = words(&cover_args(Path::new("/a/talk.mp3"), Span { start: 2500, end: 5000 }, false, out));
        assert!(hush.contains("-af volume=0:enable='between(t,2.500,5.000)'") && !hush.contains("sine"), "{hush}");
    }

    #[test]
    fn probes_tell_pictures_from_covers() {
        let clip = r#"{"streams":[{"codec_type":"video","disposition":{"attached_pic":0}},{"codec_type":"audio"}],
            "format":{"duration":"12.000000"}}"#;
        let probe = read_probe(clip).unwrap();
        assert_eq!((probe.duration, probe.video, probe.audio), (12_000, true, true));
        let song = r#"{"streams":[{"codec_type":"audio"},{"codec_type":"video","disposition":{"attached_pic":1}}],
            "format":{"duration":"3.5"}}"#;
        let probe = read_probe(song).unwrap();
        assert_eq!((probe.duration, probe.video, probe.audio), (3500, false, true));
        assert!(read_probe(r#"{"streams":[],"format":{}}"#).is_err());
    }
}
