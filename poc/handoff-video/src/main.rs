//! Compares ways to send pictures of a window over handoff (issue #145):
//! today's LZ4 tiles against H.264 from OpenH264, x264 and VA-API.
//!
//! Each case is a short clip of RGBA frames, made with ffmpeg and kept in
//! the work directory while it is measured. Every candidate encodes the
//! same frames and decodes them again; the harness reports the time per
//! frame for both, the bytes per frame, and how close the decoded frames are
//! to the source (PSNR over red, green and blue).
//!
//! The tiles and OpenH264 run in this process, frame by frame, as they would
//! in the compositor. x264 and VA-API run through the `ffmpeg` program: its
//! start-up time is measured with a one-frame run and taken off.

use std::{
    error::Error,
    fmt::Write as _,
    fs::File,
    io::{Read, Write as _},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use openh264::{
    OpenH264API, Timestamp,
    decoder::Decoder,
    encoder::{BitRate, Encoder, EncoderConfig, FrameRate, IntraFramePeriod, RateControlMode, UsageType},
    formats::{RgbaSliceU8, YUVBuffer},
};
use tileception_handoff::{Area, Canvas, Header, pack};

type Res<T> = Result<T, Box<dyn Error>>;

/// The grid damage is found on, the size of the tiles `pack` cuts.
const GRID: (u32, u32) = (128, 64);
/// What a tile costs on the wire besides its pixels (see `picture.rs`).
const TILE_OVERHEAD: usize = 25;

const TEXT: &str = include_str!("main.rs");

struct Options {
    work: PathBuf,
    sizes: Vec<(u32, u32)>,
    rates: Vec<u32>,
    contents: Vec<String>,
    candidates: Vec<String>,
    seconds: u32,
    runs: usize,
    vaapi_device: String,
    markdown: Option<PathBuf>,
}

const USAGE: &str = "handoff-video-poc [options]
  --work <dir>          where clips are kept while measured (default: work)
  --sizes <list>        default 1280x720,1920x1080
  --fps <list>          default 30,60
  --content <list>      video, mandelbrot, scroll, ui (default: all)
  --candidates <list>   tiles, openh264, openh264-screen, x264, x264-444,
                        vaapi (default: all but vaapi)
  --seconds <n>         length of each clip (default 2)
  --runs <n>            times each measurement is taken (default 3)
  --vaapi               the same as --candidates tiles,x264,vaapi
  --vaapi-device <path> default /dev/dri/renderD128
  --markdown <file>     also write the tables to this file";

fn options() -> Res<Options> {
    let mut options = Options {
        work: PathBuf::from("work"),
        sizes: vec![(1280, 720), (1920, 1080)],
        rates: vec![30, 60],
        contents: ["video", "mandelbrot", "scroll", "ui"].map(String::from).to_vec(),
        candidates: ["tiles", "openh264", "openh264-screen", "x264", "x264-444"].map(String::from).to_vec(),
        seconds: 2,
        runs: 3,
        vaapi_device: "/dev/dri/renderD128".into(),
        markdown: None,
    };
    let list = |value: &str| value.split(',').map(String::from).collect::<Vec<_>>();
    let mut arguments = std::env::args().skip(1);
    while let Some(argument) = arguments.next() {
        if argument == "--vaapi" {
            options.candidates = list("tiles,x264,vaapi");
            continue;
        }
        if argument == "--help" {
            println!("{USAGE}");
            std::process::exit(0);
        }
        let value = arguments.next().ok_or_else(|| format!("{argument} needs a value\n{USAGE}"))?;
        match argument.as_str() {
            "--work" => options.work = value.into(),
            "--sizes" => {
                options.sizes = list(&value)
                    .iter()
                    .map(|size| {
                        let (width, height) = size.split_once('x').ok_or("sizes look like 1280x720")?;
                        Ok((width.parse()?, height.parse()?))
                    })
                    .collect::<Res<_>>()?;
            }
            "--fps" => options.rates = list(&value).iter().map(|rate| rate.parse()).collect::<Result<_, _>>()?,
            "--content" => options.contents = list(&value),
            "--candidates" => options.candidates = list(&value),
            "--seconds" => options.seconds = value.parse()?,
            "--runs" => options.runs = value.parse::<usize>()?.max(1),
            "--vaapi-device" => options.vaapi_device = value,
            "--markdown" => options.markdown = Some(value.into()),
            _ => return Err(format!("unknown option {argument}\n{USAGE}").into()),
        }
    }
    Ok(options)
}

/// One clip: raw RGBA frames in a file.
struct Clip {
    path: PathBuf,
    width: u32,
    height: u32,
    rate: u32,
    frames: usize,
}

impl Clip {
    fn frame_bytes(&self) -> usize {
        self.width as usize * self.height as usize * 4
    }

    fn read(&self) -> Res<Frames> {
        Ok(Frames { file: File::open(&self.path)?, size: self.frame_bytes(), left: self.frames })
    }

    /// The bit rate the H.264 encoders aim for: 4 Mbit/s at 1280x720 and
    /// 30 frames a second, growing with the pixels and, half as fast, with
    /// the rate.
    fn target_bps(&self) -> u32 {
        let pixels = f64::from(self.width * self.height) / f64::from(1280 * 720);
        let rate = 1.0 + (f64::from(self.rate) / 30.0 - 1.0) * 0.5;
        (4_000_000.0 * pixels * rate) as u32
    }
}

struct Frames {
    file: File,
    size: usize,
    left: usize,
}

impl Frames {
    fn next_into(&mut self, frame: &mut Vec<u8>) -> Res<bool> {
        if self.left == 0 {
            return Ok(false);
        }
        frame.resize(self.size, 0);
        self.file.read_exact(frame)?;
        self.left -= 1;
        Ok(true)
    }
}

fn ffmpeg() -> Command {
    let mut command = Command::new("ffmpeg");
    command.args(["-hide_banner", "-loglevel", "error", "-nostdin", "-y"]);
    command.stdin(Stdio::null()).stdout(Stdio::null());
    command
}

fn run(command: &mut Command) -> Res<Duration> {
    let started = Instant::now();
    let output = command.stderr(Stdio::piped()).output()?;
    let took = started.elapsed();
    if !output.status.success() {
        return Err(format!("{command:?} failed: {}", String::from_utf8_lossy(&output.stderr)).into());
    }
    Ok(took)
}

/// The text the desktop clips show: this file, as a terminal or an editor
/// would show it, light on dark with one column in colour.
fn text_filter(work: &Path, width: u32, scroll: bool) -> Res<String> {
    let text = work.join("text.txt");
    let coloured = work.join("coloured.txt");
    // Enough lines to scroll through, cut where the coloured column starts.
    let lines: Vec<String> = TEXT.lines().take(300).map(|line| line.chars().take(96).collect()).collect();
    File::create(&text)?.write_all(lines.join("\n").as_bytes())?;
    let comments: Vec<String> = lines.iter().map(|line| format!("// {}", line.trim())).collect();
    File::create(&coloured)?.write_all(comments.join("\n").as_bytes())?;
    let font = "expansion=none:font=DejaVu Sans Mono:fontsize=14:line_spacing=3";
    // Four lines a frame at 60 frames a second would be a fast wheel; this
    // is a steady read-along scroll.
    let down = if scroll { "20-240*t" } else { "20" };
    Ok(format!(
        "drawtext=textfile={}:{font}:fontcolor=0xcdd6f4:x=16:y={down},\
         drawtext=textfile={}:{font}:fontcolor=0xf38ba8:x={}:y={down}",
        text.display(),
        coloured.display(),
        width * 2 / 3,
    ))
}

/// Makes a clip with ffmpeg's own sources.
fn make_clip(options: &Options, content: &str, (width, height): (u32, u32), rate: u32) -> Res<Clip> {
    let size = format!("{width}x{height}");
    let frames = (options.seconds * rate) as usize;
    let path = options.work.join(format!("{content}-{size}-{rate}.rgba"));
    let background = format!("color=c=0x1e1e2e:s={size}:r={rate}");
    let mut command = ffmpeg();
    command.args(["-f", "lavfi", "-i"]);
    match content {
        // Moving shapes, gradients and a counter: motion graphics.
        "video" => command.arg(format!("testsrc2=s={size}:r={rate}")),
        // A zoom into fine detail everywhere, the nearest to film here.
        "mandelbrot" => command.arg(format!("mandelbrot=s={size}:r={rate}")),
        // A page of text scrolling.
        "scroll" => command.arg(&background).args(["-vf", &text_filter(&options.work, width, true)?]),
        // The same page standing still, with a small animation in a corner.
        "ui" => command.arg(&background).args(["-f", "lavfi", "-i", &format!("testsrc2=s=160x96:r={rate}")]).args([
            "-filter_complex",
            &format!("[0]{}[page];[page][1]overlay=x=W-w-32:y=32", text_filter(&options.work, width, false)?),
        ]),
        _ => return Err(format!("unknown content {content}").into()),
    };
    command.args(["-frames:v", &frames.to_string(), "-pix_fmt", "rgba", "-f", "rawvideo"]).arg(&path);
    run(&mut command)?;
    let clip = Clip { path, width, height, rate, frames };
    let written = std::fs::metadata(&clip.path)?.len() as usize;
    if written != clip.frame_bytes() * frames {
        return Err(format!("{} has {written} bytes, not {frames} frames", clip.path.display()).into());
    }
    Ok(clip)
}

/// What one run of a candidate over a clip measured.
#[derive(Default, Clone)]
struct Run {
    /// Milliseconds per frame: the mean, and the slow end where frames are
    /// timed one by one.
    encode: f64,
    encode_p95: Option<f64>,
    decode: f64,
    decode_p95: Option<f64>,
    /// Bytes per frame: the mean and, where known, the largest.
    bytes: f64,
    largest: Option<usize>,
    /// Mean squared error over red, green and blue, and the worst frame's.
    error: f64,
    worst: f64,
    /// The share of the picture that changed per frame (tiles only).
    changed: Option<f64>,
}

fn milliseconds(times: &[Duration]) -> (f64, Option<f64>) {
    if times.is_empty() {
        return (0.0, None);
    }
    let mut sorted: Vec<f64> = times.iter().map(|time| time.as_secs_f64() * 1000.0).collect();
    sorted.sort_by(f64::total_cmp);
    let mean = sorted.iter().sum::<f64>() / sorted.len() as f64;
    (mean, Some(sorted[(sorted.len() * 95 / 100).min(sorted.len() - 1)]))
}

/// The squared error between two RGBA frames, over red, green and blue.
fn squared_error(one: &[u8], other: &[u8]) -> f64 {
    let mut sum = 0u64;
    for (left, right) in one.chunks_exact(4).zip(other.chunks_exact(4)) {
        for channel in 0..3 {
            let difference = i64::from(left[channel]) - i64::from(right[channel]);
            sum += (difference * difference) as u64;
        }
    }
    sum as f64 / (one.len() / 4 * 3) as f64
}

fn psnr(error: f64) -> f64 {
    if error <= 0.0 { f64::INFINITY } else { 10.0 * (255.0 * 255.0 / error).log10() }
}

/// The tiles of the grid that differ between two frames, as areas: runs of
/// changed tiles in a row. The compositor's damage is coarser at times (a
/// program may damage more than it changed), so this flatters the tiles.
fn damage(previous: Option<&[u8]>, frame: &[u8], width: u32, height: u32) -> Vec<Area> {
    let Some(previous) = previous else { return vec![Area { left: 0, top: 0, width, height }] };
    let stride = width as usize * 4;
    let mut areas = Vec::new();
    let mut top = 0;
    while top < height {
        let tall = GRID.1.min(height - top);
        let mut open: Option<Area> = None;
        let mut left = 0;
        while left < width {
            let wide = GRID.0.min(width - left);
            let differs = (top..top + tall).any(|line| {
                let start = line as usize * stride + left as usize * 4;
                previous[start..start + wide as usize * 4] != frame[start..start + wide as usize * 4]
            });
            match (&mut open, differs) {
                (Some(area), true) => area.width += wide,
                (None, true) => open = Some(Area { left, top, width: wide, height: tall }),
                (Some(_), false) => areas.extend(open.take()),
                (None, false) => {}
            }
            left += wide;
        }
        areas.extend(open);
        top += tall;
    }
    areas
}

/// Today's path: `pack` on the sender, `Canvas::paint` on the receiver.
fn tiles(clip: &Clip) -> Res<Run> {
    let header = |serial| Header {
        window: 1,
        serial,
        width: clip.width,
        height: clip.height,
        scale: 1.0,
        body: Area { left: 0, top: 0, width: clip.width, height: clip.height },
        popups: Vec::new(),
        grab: false,
    };
    let mut frames = clip.read()?;
    let (mut frame, mut previous) = (Vec::new(), Vec::new());
    let mut canvas = Canvas::default();
    let (mut encode, mut decode) = (Vec::new(), Vec::new());
    let (mut bytes, mut largest, mut error, mut worst, mut changed) = (0usize, 0usize, 0.0, 0.0f64, 0.0);
    let mut serial = 0;
    while frames.next_into(&mut frame)? {
        serial += 1;
        let before = (serial > 1).then_some(previous.as_slice());
        // Finding the damage is the renderer's work, not timed here.
        let areas = damage(before, &frame, clip.width, clip.height);
        let pixels: u64 = areas.iter().map(|area| u64::from(area.width) * u64::from(area.height)).sum();
        changed += pixels as f64 / f64::from(clip.width * clip.height);
        let started = Instant::now();
        let messages = pack(&header(serial), &frame, &areas);
        encode.push(started.elapsed());
        let size: usize =
            messages.iter().flat_map(|message| &message.tiles).map(|tile| tile.pixels.len() + TILE_OVERHEAD).sum();
        bytes += size;
        largest = largest.max(size);
        let started = Instant::now();
        for message in &messages {
            if !canvas.paint(message) {
                return Err("a picture was refused".into());
            }
        }
        decode.push(started.elapsed());
        let off = squared_error(&frame, &canvas.pixels);
        error += off;
        worst = worst.max(off);
        std::mem::swap(&mut frame, &mut previous);
    }
    let count = clip.frames as f64;
    let (encode, encode_p95) = milliseconds(&encode);
    let (decode, decode_p95) = milliseconds(&decode);
    Ok(Run {
        encode,
        encode_p95,
        decode,
        decode_p95,
        bytes: bytes as f64 / count,
        largest: Some(largest),
        error: error / count,
        worst,
        changed: Some(changed / count),
    })
}

/// OpenH264 in this process, one thread, no frames skipped, one key frame.
/// Encoding includes turning RGBA into YUV 4:2:0, decoding turning it back.
fn openh264(clip: &Clip, usage: UsageType) -> Res<Run> {
    let config = EncoderConfig::new()
        .bitrate(BitRate::from_bps(clip.target_bps()))
        .max_frame_rate(FrameRate::from_hz(clip.rate as f32))
        .rate_control_mode(RateControlMode::Bitrate)
        .usage_type(usage)
        .skip_frames(false)
        .intra_frame_period(IntraFramePeriod::from_num_frames(100_000))
        .num_threads(1);
    let mut encoder = Encoder::with_api_config(OpenH264API::from_source(), config)?;
    let mut decoder = Decoder::new()?;
    let size = (clip.width as usize, clip.height as usize);
    let mut yuv = YUVBuffer::new(size.0, size.1);
    let mut frames = clip.read()?;
    let mut frame = Vec::new();
    let mut decoded = vec![0u8; clip.frame_bytes()];
    let mut packet = Vec::new();
    let (mut encode, mut decode) = (Vec::new(), Vec::new());
    let (mut bytes, mut largest, mut error, mut worst) = (0usize, 0usize, 0.0, 0.0f64);
    let mut index = 0u64;
    while frames.next_into(&mut frame)? {
        let started = Instant::now();
        yuv.read_rgba8(RgbaSliceU8::new(&frame, size));
        let stream = encoder.encode_at(&yuv, Timestamp::from_millis(index * 1000 / u64::from(clip.rate)))?;
        packet.clear();
        stream.write_vec(&mut packet);
        encode.push(started.elapsed());
        index += 1;
        bytes += packet.len();
        largest = largest.max(packet.len());
        let started = Instant::now();
        let picture = decoder.decode(&packet)?.ok_or("a frame did not decode at once")?;
        picture.write_rgba8(&mut decoded);
        decode.push(started.elapsed());
        let off = squared_error(&frame, &decoded);
        error += off;
        worst = worst.max(off);
    }
    let count = clip.frames as f64;
    let (encode, encode_p95) = milliseconds(&encode);
    let (decode, decode_p95) = milliseconds(&decode);
    Ok(Run {
        encode,
        encode_p95,
        decode,
        decode_p95,
        bytes: bytes as f64 / count,
        largest: Some(largest),
        error: error / count,
        worst,
        changed: None,
    })
}

/// How ffmpeg is asked to encode and decode for one candidate.
struct Through<'a> {
    /// Before the input, when encoding and when decoding.
    encode_input: Vec<&'a str>,
    decode_input: Vec<&'a str>,
    encoder: Vec<String>,
}

fn through<'a>(candidate: &str, clip: &Clip, device: &'a str) -> Res<Through<'a>> {
    let bits = clip.target_bps();
    let rate = [
        "-b:v".to_string(),
        bits.to_string(),
        "-maxrate".into(),
        bits.to_string(),
        "-g".into(),
        "100000".into(),
        "-bf".into(),
        "0".into(),
    ];
    let x264 = |format: &str| {
        let mut encoder: Vec<String> =
            ["-c:v", "libx264", "-preset", "ultrafast", "-tune", "zerolatency", "-threads", "1", "-pix_fmt", format]
                .map(String::from)
                .to_vec();
        encoder.extend(rate.iter().cloned());
        // Half a second of buffer keeps frame sizes near the target.
        encoder.extend(["-bufsize".to_string(), (bits / 2).to_string()]);
        encoder
    };
    Ok(match candidate {
        "x264" => Through { encode_input: vec![], decode_input: vec!["-threads", "1"], encoder: x264("yuv420p") },
        "x264-444" => Through { encode_input: vec![], decode_input: vec!["-threads", "1"], encoder: x264("yuv444p") },
        "vaapi" => {
            let mut encoder: Vec<String> =
                ["-vf", "format=nv12,hwupload", "-c:v", "h264_vaapi"].map(String::from).to_vec();
            encoder.extend(rate.iter().cloned());
            Through {
                encode_input: vec!["-vaapi_device", device],
                decode_input: vec!["-hwaccel", "vaapi", "-hwaccel_device", device],
                encoder,
            }
        }
        _ => return Err(format!("unknown candidate {candidate}").into()),
    })
}

/// A candidate run by the ffmpeg program. Times are for the whole clip, less
/// a one-frame run, over the other frames: they include reading the raw
/// frames from a file and the change between RGBA and YUV (OpenH264's
/// include that change too).
fn with_ffmpeg(candidate: &str, clip: &Clip, options: &Options) -> Res<Run> {
    let how = through(candidate, clip, &options.vaapi_device)?;
    let encoded = options.work.join("encoded.h264");
    let decoded = options.work.join("decoded.rgba");
    let size = format!("{}x{}", clip.width, clip.height);
    let rate = clip.rate.to_string();
    let encode = |frames: usize| -> Res<Duration> {
        let mut command = ffmpeg();
        command.args(&how.encode_input);
        command.args(["-f", "rawvideo", "-pix_fmt", "rgba", "-s", &size, "-r", &rate, "-i"]).arg(&clip.path);
        command.args(["-frames:v", &frames.to_string()]).args(&how.encoder).args(["-f", "h264"]).arg(&encoded);
        run(&mut command)
    };
    // Timed without writing the frames anywhere; kept only to compare them.
    let decode = |frames: usize, keep: bool| -> Res<Duration> {
        let mut command = ffmpeg();
        command.args(&how.decode_input).arg("-i").arg(&encoded);
        command.args(["-frames:v", &frames.to_string(), "-pix_fmt", "rgba", "-f"]);
        if keep {
            command.arg("rawvideo").arg(&decoded)
        } else {
            command.args(["null", "-"])
        };
        run(&mut command)
    };
    let rest = (clip.frames - 1).max(1) as f64;
    let per_frame = |whole: Duration, one: Duration| (whole.saturating_sub(one)).as_secs_f64() * 1000.0 / rest;
    let one = encode(1)?;
    let whole = encode(clip.frames)?;
    let bytes = std::fs::metadata(&encoded)?.len() as f64 / clip.frames as f64;
    let whole_decode = decode(clip.frames, false)?;
    let one_decode = decode(1, false)?;
    decode(clip.frames, true)?;
    let (mut error, mut worst) = (0.0, 0.0f64);
    let mut source = clip.read()?;
    let mut result = Frames { file: File::open(&decoded)?, size: clip.frame_bytes(), left: clip.frames };
    let (mut frame, mut other) = (Vec::new(), Vec::new());
    while source.next_into(&mut frame)? {
        if result.next_into(&mut other).is_err() {
            return Err(format!("{candidate} gave back fewer than {} frames", clip.frames).into());
        }
        let off = squared_error(&frame, &other);
        error += off;
        worst = worst.max(off);
    }
    let _ = std::fs::remove_file(&encoded);
    let _ = std::fs::remove_file(&decoded);
    Ok(Run {
        encode: per_frame(whole, one),
        encode_p95: None,
        decode: per_frame(whole_decode, one_decode),
        decode_p95: None,
        bytes,
        largest: None,
        error: error / clip.frames as f64,
        worst,
        changed: None,
    })
}

fn median(mut values: Vec<f64>) -> f64 {
    values.sort_by(f64::total_cmp);
    values[values.len() / 2]
}

/// The median of each number over the runs.
fn summary(runs: &[Run]) -> Run {
    let of = |pick: &dyn Fn(&Run) -> f64| median(runs.iter().map(pick).collect());
    let maybe = |pick: &dyn Fn(&Run) -> Option<f64>| {
        let values: Vec<f64> = runs.iter().filter_map(pick).collect();
        (!values.is_empty()).then(|| median(values))
    };
    Run {
        encode: of(&|run| run.encode),
        encode_p95: maybe(&|run| run.encode_p95),
        decode: of(&|run| run.decode),
        decode_p95: maybe(&|run| run.decode_p95),
        bytes: of(&|run| run.bytes),
        largest: runs.iter().filter_map(|run| run.largest).max(),
        error: of(&|run| run.error),
        worst: of(&|run| run.worst),
        changed: maybe(&|run| run.changed),
    }
}

fn row(candidate: &str, clip: &Clip, run: &Run) -> String {
    let p95 = |value: Option<f64>| value.map_or_else(|| "n/a".to_string(), |value| format!("{value:.1}"));
    let decibels = |error: f64| if error <= 0.0 { "exact".to_string() } else { format!("{:.1}", psnr(error)) };
    format!(
        "| {candidate} | {:.1} | {} | {:.1} | {} | {:.1} | {} | {:.2} | {} | {} | {} |",
        run.encode,
        p95(run.encode_p95),
        run.decode,
        p95(run.decode_p95),
        run.bytes / 1000.0,
        run.largest.map_or_else(|| "n/a".to_string(), |largest| format!("{:.0}", largest as f64 / 1000.0)),
        run.bytes * 8.0 * f64::from(clip.rate) / 1e6,
        decibels(run.error),
        decibels(run.worst),
        run.changed.map_or_else(String::new, |changed| format!("{:.1}%", changed * 100.0)),
    )
}

fn main() -> Res<()> {
    let options = options()?;
    std::fs::create_dir_all(&options.work)?;
    let mut report = String::new();
    // Cases each candidate gave a result for, and cases it failed.
    let mut measured: std::collections::HashMap<String, (usize, usize)> = std::collections::HashMap::new();
    for content in &options.contents {
        for &size in &options.sizes {
            for &rate in &options.rates {
                let clip = make_clip(&options, content, size, rate)?;
                let mut table = String::new();
                writeln!(
                    table,
                    "\n### {content}, {}x{} at {rate} frames a second (H.264 aims for {:.1} Mbit/s)\n",
                    size.0,
                    size.1,
                    f64::from(clip.target_bps()) / 1e6
                )?;
                writeln!(
                    table,
                    "| candidate | encode ms | p95 | decode ms | p95 | kB/frame | largest kB | Mbit/s | PSNR dB | worst frame | changed |"
                )?;
                writeln!(table, "|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|")?;
                for candidate in &options.candidates {
                    let mut runs = Vec::new();
                    for _ in 0..options.runs {
                        let run = match candidate.as_str() {
                            "tiles" => tiles(&clip),
                            "openh264" => openh264(&clip, UsageType::CameraVideoRealTime),
                            "openh264-screen" => openh264(&clip, UsageType::ScreenContentRealTime),
                            _ => with_ffmpeg(candidate, &clip, &options),
                        };
                        match run {
                            Ok(run) => runs.push(run),
                            Err(error) => {
                                eprintln!("{candidate} on {}: {error}", clip.path.display());
                                break;
                            }
                        }
                    }
                    let counts = measured.entry(candidate.clone()).or_default();
                    if runs.len() == options.runs {
                        counts.0 += 1;
                        writeln!(table, "{}", row(candidate, &clip, &summary(&runs)))?;
                    } else {
                        counts.1 += 1;
                        writeln!(table, "| {candidate} | failed | | | | | | | | | |")?;
                    }
                }
                print!("{table}");
                std::io::stdout().flush()?;
                report.push_str(&table);
                let _ = std::fs::remove_file(&clip.path);
            }
        }
    }
    if let Some(path) = &options.markdown {
        std::fs::write(path, &report)?;
    }
    // ffmpeg lists h264_vaapi also where the GPU or its driver cannot encode
    // H.264: every run then fails, the tables hold only "failed" rows and a
    // quiet exit would pass for a measurement.
    if let Some(&(0, failed)) = measured.get("vaapi") {
        return Err(format!(
            "vaapi gave no result in any of {failed} cases on {}: nothing was measured on this GPU (see the messages above)",
            options.vaapi_device
        )
        .into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn damage_is_the_changed_tiles_in_runs() {
        let (width, height) = (300u32, 100u32);
        let before = vec![0u8; (width * height * 4) as usize];
        let mut after = before.clone();
        // One pixel in the second tile of the first row, one in the last
        // tile of the second row.
        after[(10 * width + 130) as usize * 4] = 1;
        after[(70 * width + 290) as usize * 4] = 1;
        assert_eq!(
            damage(Some(&before), &after, width, height),
            vec![
                Area { left: 128, top: 0, width: 128, height: 64 },
                Area { left: 256, top: 64, width: 44, height: 36 },
            ]
        );
        assert_eq!(damage(None, &after, width, height), vec![Area { left: 0, top: 0, width, height }]);
        assert!(damage(Some(&after), &after, width, height).is_empty());
    }

    #[test]
    fn error_leaves_alpha_out() {
        let one = [10u8, 20, 30, 255, 0, 0, 0, 255];
        let other = [13u8, 20, 30, 0, 0, 0, 0, 0];
        assert!((squared_error(&one, &other) - 9.0 / 6.0).abs() < 1e-9);
        assert!(psnr(0.0).is_infinite());
    }
}
