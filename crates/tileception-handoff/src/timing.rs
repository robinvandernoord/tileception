//! Rough timings of the picture and video paths, to compare before and after
//! a change. Not run with the other tests:
//!
//! ```sh
//! cargo plane test --release -p tileception-handoff --lib -- --ignored --nocapture timing
//! ```

use std::{
    hint::black_box,
    time::{Duration, Instant},
};

use crate::{
    picture::{Area, Canvas, Header, pack},
    video::{
        codec::Decoded,
        colour::{Planes, opaque, paint, to_planes},
        detect::Detector,
    },
};

const FRAME: Duration = Duration::from_millis(16);

/// Opaque noise: every pixel differs from its neighbours.
fn noise(width: u32, height: u32) -> Vec<u8> {
    let mut state = 1u32;
    (0..width * height)
        .flat_map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            let [red, green, blue, _] = state.to_le_bytes();
            [red, green, blue, 255]
        })
        .collect()
}

/// Prints the median time of `rounds` runs of `work`.
fn time(name: &str, rounds: usize, mut work: impl FnMut()) {
    // Fills the buffers that are kept.
    work();
    let mut took: Vec<Duration> = (0..rounds)
        .map(|_| {
            let started = Instant::now();
            work();
            started.elapsed()
        })
        .collect();
    took.sort_unstable();
    println!("  {name:<20} {:>10.1} us", took[rounds / 2].as_secs_f64() * 1e6);
}

#[test]
#[ignore = "prints timings and checks nothing; run it by hand"]
fn timing() {
    for (width, height) in [(1920, 1080), (3840, 2160)] {
        println!("{width}x{height}");
        let whole = Area { left: 0, top: 0, width, height };
        let pixels = noise(width, height);
        let flat = [40, 44, 52, 255].repeat(width as usize * height as usize);
        // Like a window with text: an even background with details on it.
        let mut text = flat.clone();
        for (index, pixel) in text.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let (column, line) = (index % width as usize, index / width as usize);
            if line % 20 < 12 && column % 9 < 6 && !(column / 9 * 7 + line / 20).is_multiple_of(5) {
                pixel.copy_from_slice(&pixels[(column / 9 % 40 * 6 + column % 9 + line % 20 * 240) * 4..][..4]);
            }
        }
        let header =
            Header { window: 1, serial: 1, width, height, scale: 1.0, body: whole, popups: Vec::new(), grab: false };

        for (kind, pixels) in [("noise", &pixels), ("text", &text), ("flat", &flat)] {
            time(&format!("pack {kind}"), 40, || {
                black_box(pack(&header, black_box(pixels), &[whole]));
            });
            let messages = pack(&header, pixels, &[whole]);
            let mut canvas = Canvas::default();
            time(&format!("Canvas::paint {kind}"), 40, || {
                assert!(messages.iter().all(|message| canvas.paint(black_box(message))));
            });
        }

        time("colour::opaque", 100, || assert!(opaque(black_box(&pixels), width, whole)));
        let mut planes = Planes::default();
        time("colour::to_planes", 100, || assert!(to_planes(black_box(&pixels), width, whole, &mut planes)));
        let decoded = Decoded {
            width,
            height,
            luma: &planes.luma,
            luma_stride: width as usize,
            blue: &planes.blue,
            red: &planes.red,
            chroma_stride: width as usize / 2,
        };
        let mut painted = pixels.clone();
        time("colour::paint", 100, || assert!(paint(black_box(&decoded), &mut painted, width, whole)));

        // Their window of pictures full, as during a video.
        for (kind, changed) in [("whole", whole), ("part", Area { left: 300, top: 200, width: 400, height: 40 })] {
            let mut detector = Detector::new(width, height);
            let mut when = Duration::ZERO;
            for _ in 0..100 {
                when += FRAME;
                detector.step(when, &[changed]);
            }
            time(&format!("Detector::step {kind}"), 1000, || {
                when += FRAME;
                black_box(detector.step(when, black_box(&[changed])));
            });
        }
    }
}
