# Handoff video: a proof of concept

The investigation for [issue #145](https://github.com/robinvandernoord/tileception/issues/145).
Its recommendation was accepted and built: see "Handoff video" in
[Architecture and design decisions](architecture.md#decisions) for what was
decided and how it works now. The rest of this page is as it was written
before that decision.

A window shown on another machine through handoff is sent as compressed tiles. That is exact and cheap for ordinary windows, and far too
many bytes for a window that plays video. This page measures the tiles against
H.264 from three encoders, weighs what each would cost to ship, and
recommends a direction. The measuring code is a separate crate in
`poc/handoff-video`, not part of the shipped binary.

## Summary

What holds depends on the kind of content. All figures are 1920x1080 at 30
frames a second, from the tables below, and the encode times are for OpenH264
on one thread of a loaded virtual machine without a GPU (a frame at 60 frames
a second has 16.7 ms, at 30 frames a second 33.3 ms).

| Content (clip)                        | Tiles, Mbit/s | H.264, Mbit/s | OpenH264 encode, mean (95th percentile) |
| ------------------------------------- | ------------: | ------------: | --------------------------------------: |
| Mostly still window (`ui`)            |           5.2 |    0.7 to 3.8 |                          11.7 (17.4) ms |
| Motion graphics, a simple game (`video`) |         69.7 |    8.5 to 9.7 |                          15.8 (26.9) ms |
| Scrolling text (`scroll`)             |         133.7 |    1.0 to 4.3 |                          19.5 (26.3) ms |
| Film-like, every pixel changes (`mandelbrot`, a synthetic zoom) | 825.1 |    9.0 to 9.9 |                          27.7 (37.5) ms |

- **Tiles stay the default.** For a mostly still window they are exact, take
  0.2 ms a frame and 5 Mbit/s. H.264 would send fewer bits, but takes 50
  times as long and is not exact.
- **Tiles cannot carry content that changes everywhere.** Only the synthetic
  Mandelbrot zoom, where every pixel changes every frame, takes 3.4 MB a frame
  (825 Mbit/s at 30 frames a second, 1.8 Gbit/s at 60). Handoff waits for each
  picture to arrive before sending the next, so there the rate drops to 3 to 4
  frames a second over 100 Mbit/s Wi-Fi. Motion graphics, where about a
  quarter of the picture changes, take 70 Mbit/s at the same size and rate:
  too much for Wi-Fi, but not an order of magnitude beyond it. Scrolling text
  takes 134 Mbit/s.
- **H.264 fits all of them in 1 to 14 Mbit/s** (4 to 14 for the two video
  clips), at the cost of sharpness: text comes out at 36 to 45 dB instead of
  exact, and film-like content at 23 to 26 dB because the bit rate is too low
  for it.
- **Software encoding keeps up with 60 frames a second only for the lightest
  content.** At 1920x1080 and 60 frames a second (16.7 ms) OpenH264 averaged
  11.0 ms on `ui`, within the budget at the 95th percentile (15.6 ms); 13.6 ms
  on `video`, within it on average but over it at the 95th percentile
  (19.7 ms); and 19.5 and 28.3 ms on `scroll` and `mandelbrot`, over it on
  average. At 30 frames a second (33.3 ms) all four average within the
  budget, and only `mandelbrot` goes over it at the 95th percentile
  (37.5 ms). At 1280x720 it took 5 to
  12 ms. 1920x1080 at 60 is not within reach of one thread here, except for
  mostly still windows. This is where VA-API, or more than one thread, would
  have to help.
- **Recommended: OpenH264 for the video part of a window only, tiles for the
  rest, with VA-API as a later, optional encoder behind the same message.**
  Reasons and the owner's decisions are under [Recommendation](#recommendation).
- **Not measured: VA-API.** The machine these numbers come from has no GPU.
  `poc/handoff-video/vaapi.sh` takes them on real hardware with one command.

## How pictures travel today

`crates/tileception/src/handoff/stream.rs` draws each window shown elsewhere
into a texture of its own once a frame, with damage tracking. When something
changed it reads the whole texture back and hands the pixels and the damaged
rectangles to a worker thread. `tileception_handoff::pack`
(`crates/tileception-handoff/src/picture.rs`) cuts the damaged rectangles into
tiles of at most 128x64 pixels, compresses each tile's RGBA rows with LZ4
(`lz4_flex`) and fills messages of at most `PICTURE_BUDGET` bytes. The
receiver's `Canvas::paint` decompresses the tiles into its copy of the picture.
The next picture is not sent until the receiver acknowledged this one (or two
seconds passed), so a slow link lowers the frame rate instead of queueing
pictures. A picture dropped because the worker was busy is followed by a whole
one.

Two things follow for any codec:

- The link is reliable and ordered (encrypted TCP), so a codec needs no loss
  recovery. A key frame is needed only when a stream starts, when the picture
  changes size, after sharing was paused, and after a picture was dropped
  between the encoder and the wire.
- The whole picture is already read back to the CPU every frame. A software
  encoder adds no new copy; a hardware encoder could remove this one.

## Method

The harness is `poc/handoff-video` (`src/main.rs`). For each case it makes a
three-second clip of RGBA frames with ffmpeg, runs every candidate over the
same frames, decodes the result again and compares it with the source.

Clips, each at 1280x720 and 1920x1080, at 30 and 60 frames a second:

| Clip         | What it is                                                                                         | Stands for                         |
| ------------ | -------------------------------------------------------------------------------------------------- | ---------------------------------- |
| `video`      | ffmpeg's `testsrc2`: moving shapes, gradients and a counter; about 30% of the picture changes      | motion graphics, a simple game     |
| `mandelbrot` | ffmpeg's `mandelbrot`: a zoom into fine detail, every pixel changes every frame                    | film, the hard case                |
| `scroll`     | a page of 14-pixel monospaced text, light on dark with one column in colour, scrolling 240 pixels a second | reading a long page or a log |
| `ui`         | the same page standing still with a 160x96 animation in a corner                                   | an ordinary window with a spinner  |

All four are synthetic so that anyone can make them again without downloading
anything. `mandelbrot` has no film grain and no camera motion; real film is
likely to sit between `video` and `mandelbrot`.

Candidates:

| Name              | What runs                                                                                                                        |
| ----------------- | -------------------------------------------------------------------------------------------------------------------------------- |
| `tiles`           | Today's path: the real `pack` and `Canvas::paint`. Damage is found by comparing frames on the 128x64 grid, which is at least as tight as the renderer's damage, so this flatters the tiles a little. |
| `openh264`        | The `openh264` crate 0.9 (OpenH264 2.7 built from source with assembly), in process, one thread, camera mode, bit rate control. |
| `openh264-screen` | The same in OpenH264's screen content mode.                                                                                      |
| `x264`            | `ffmpeg -c:v libx264 -preset ultrafast -tune zerolatency -threads 1 -pix_fmt yuv420p`, decoded by ffmpeg's own H.264 decoder with one thread. |
| `x264-444`        | The same with `-pix_fmt yuv444p`: colour at full resolution.                                                                     |
| `vaapi`           | `ffmpeg -vaapi_device … -vf format=nv12,hwupload -c:v h264_vaapi`, decoded with `-hwaccel vaapi`. Not run here.                  |

All H.264 candidates use one key frame and no B-frames, and aim for the same
bit rate: 4 Mbit/s at 1280x720 and 30 frames a second, scaled with the number
of pixels and, half as fast, with the frame rate (9 Mbit/s at 1920x1080 and
30, 13.5 at 60).

What is reported:

- **Encode and decode ms**: the time per frame. For `tiles` and `openh264`
  each frame is timed in process, and the table shows the mean and the 95th
  percentile; both include changing RGBA to YUV 4:2:0 and back. For the
  tiles of a mostly still window the first, whole picture dominates the
  mean, which can then be above the 95th percentile. The ffmpeg
  candidates are timed as a whole run, less a one-frame run for start-up,
  divided by the other frames. That includes ffmpeg reading 8 MB frames from a
  file and its own colour conversion, so **the ffmpeg rows overstate x264
  against the in-process rows**; x264 linked into the process would be faster
  than shown.
- **kB/frame, largest kB, Mbit/s**: mean and largest frame size, and the bit
  rate they make at the clip's frame rate.
- **PSNR dB, worst frame**: peak signal-to-noise ratio over red, green and
  blue against the source, over the whole clip and for the worst frame.
  `exact` means every pixel is the same. Around 45 dB and up is hard to tell
  from the source; below 35 dB text is visibly smeared.
- **changed**: the share of the picture the tiles had to send per frame.

Every measurement was taken three times and the table shows the median. The
machine is a 4-core virtual machine without a GPU that ran other builds at the
same time (load average between 8 and 15): **absolute times are noisy and
pessimistic. Compare rows within a table, not tables with other machines.**
Sizes and PSNR do not depend on load.

Run it again with:

```sh
cd poc/handoff-video
cargo plane run --release -- --seconds 3 --markdown results.md   # every table below
cargo plane run --release -- --help                              # sizes, rates, clips, candidates
./vaapi.sh                                                       # tiles, x264 and VA-API on this machine's GPU
```

It needs `ffmpeg` with libx264, the DejaVu Sans Mono font, a C++ compiler and
`nasm` (for OpenH264's assembly), and about 4 GB of free disk: while the
largest clip (1920x1080 at 60 frames a second, three seconds) is measured, its
raw frames and the decoded ones are both on disk, 1.5 GB each, with the encoded
streams and some room beside them. Without `--seconds` the clips are two
seconds long, which is quicker and needs about 3 GB; the tables below were
made with three. `vaapi.sh` uses three seconds too.
ffmpeg lists `h264_vaapi` also where the GPU or its driver cannot encode
H.264: a case that fails gets a `failed` row, and when no VA-API case gave a
result the harness and `vaapi.sh` exit with an error and say so.

## Results

### video, 1280x720 at 30 frames a second (H.264 aims for 4.0 Mbit/s)

| candidate | encode ms | p95 | decode ms | p95 | kB/frame | largest kB | Mbit/s | PSNR dB | worst frame | changed |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| tiles | 0.9 | 1.1 | 0.8 | 1.2 | 136.6 | 158 | 32.78 | exact | exact | 32.4% |
| openh264 | 5.1 | 8.7 | 3.3 | 6.8 | 16.6 | 29 | 3.99 | 37.3 | 34.7 |  |
| openh264-screen | 10.5 | 16.3 | 4.1 | 7.7 | 16.3 | 29 | 3.91 | 37.6 | 37.0 |  |
| x264 | 9.8 | n/a | 3.0 | n/a | 17.9 | n/a | 4.29 | 36.6 | 35.2 |  |
| x264-444 | 12.7 | n/a | 9.7 | n/a | 17.9 | n/a | 4.29 | 36.0 | 34.3 |  |

### video, 1280x720 at 60 frames a second (H.264 aims for 6.0 Mbit/s)

| candidate | encode ms | p95 | decode ms | p95 | kB/frame | largest kB | Mbit/s | PSNR dB | worst frame | changed |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| tiles | 0.8 | 1.6 | 0.7 | 1.4 | 135.5 | 158 | 65.04 | exact | exact | 30.6% |
| openh264 | 5.3 | 8.7 | 3.1 | 6.4 | 12.5 | 29 | 6.00 | 35.9 | 34.1 |  |
| openh264-screen | 9.0 | 11.5 | 3.4 | 6.8 | 12.4 | 29 | 5.96 | 36.2 | 35.3 |  |
| x264 | 8.7 | n/a | 3.6 | n/a | 13.1 | n/a | 6.28 | 35.1 | 34.2 |  |
| x264-444 | 13.3 | n/a | 8.8 | n/a | 13.3 | n/a | 6.40 | 33.8 | 31.9 |  |

### video, 1920x1080 at 30 frames a second (H.264 aims for 9.0 Mbit/s)

| candidate | encode ms | p95 | decode ms | p95 | kB/frame | largest kB | Mbit/s | PSNR dB | worst frame | changed |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| tiles | 2.1 | 5.6 | 2.4 | 5.8 | 290.4 | 337 | 69.69 | exact | exact | 27.2% |
| openh264 | 15.8 | 26.9 | 7.3 | 10.7 | 37.3 | 55 | 8.95 | 38.1 | 35.0 |  |
| openh264-screen | 19.7 | 31.4 | 7.4 | 12.2 | 35.4 | 55 | 8.50 | 38.7 | 37.8 |  |
| x264 | 17.4 | n/a | 5.1 | n/a | 40.2 | n/a | 9.65 | 38.2 | 37.3 |  |
| x264-444 | 19.6 | n/a | 16.5 | n/a | 40.2 | n/a | 9.64 | 37.3 | 36.3 |  |

### video, 1920x1080 at 60 frames a second (H.264 aims for 13.5 Mbit/s)

| candidate | encode ms | p95 | decode ms | p95 | kB/frame | largest kB | Mbit/s | PSNR dB | worst frame | changed |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| tiles | 1.7 | 2.7 | 1.7 | 2.8 | 289.0 | 337 | 138.72 | exact | exact | 25.4% |
| openh264 | 13.6 | 19.7 | 6.7 | 10.9 | 28.0 | 55 | 13.46 | 36.7 | 34.7 |  |
| openh264-screen | 18.3 | 31.5 | 6.6 | 11.2 | 27.6 | 55 | 13.23 | 36.9 | 36.2 |  |
| x264 | 20.8 | n/a | 7.1 | n/a | 29.5 | n/a | 14.15 | 36.2 | 35.8 |  |
| x264-444 | 30.4 | n/a | 20.5 | n/a | 29.9 | n/a | 14.34 | 35.3 | 34.8 |  |

### mandelbrot, 1280x720 at 30 frames a second (H.264 aims for 4.0 Mbit/s)

| candidate | encode ms | p95 | decode ms | p95 | kB/frame | largest kB | Mbit/s | PSNR dB | worst frame | changed |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| tiles | 14.2 | 19.9 | 7.0 | 9.8 | 1700.7 | 1966 | 408.17 | exact | exact | 100.0% |
| openh264 | 11.6 | 19.1 | 5.1 | 9.1 | 16.7 | 38 | 4.00 | 25.2 | 23.5 |  |
| openh264-screen | 13.7 | 18.7 | 4.8 | 9.7 | 17.0 | 38 | 4.09 | 25.3 | 23.7 |  |
| x264 | 14.9 | n/a | 6.3 | n/a | 18.0 | n/a | 4.31 | 24.9 | 23.1 |  |
| x264-444 | 15.2 | n/a | 13.3 | n/a | 18.1 | n/a | 4.33 | 22.0 | 19.6 |  |

### mandelbrot, 1280x720 at 60 frames a second (H.264 aims for 6.0 Mbit/s)

| candidate | encode ms | p95 | decode ms | p95 | kB/frame | largest kB | Mbit/s | PSNR dB | worst frame | changed |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| tiles | 15.0 | 21.2 | 6.6 | 9.7 | 1873.0 | 2087 | 899.03 | exact | exact | 100.0% |
| openh264 | 12.1 | 19.0 | 5.8 | 9.2 | 12.5 | 38 | 6.00 | 23.5 | 22.1 |  |
| openh264-screen | 17.5 | 25.9 | 5.6 | 9.4 | 17.9 | 38 | 8.61 | 24.0 | 22.9 |  |
| x264 | 14.8 | n/a | 5.3 | n/a | 13.5 | n/a | 6.46 | 23.2 | 21.6 |  |
| x264-444 | 18.6 | n/a | 11.8 | n/a | 13.6 | n/a | 6.52 | 19.6 | 17.7 |  |

### mandelbrot, 1920x1080 at 30 frames a second (H.264 aims for 9.0 Mbit/s)

| candidate | encode ms | p95 | decode ms | p95 | kB/frame | largest kB | Mbit/s | PSNR dB | worst frame | changed |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| tiles | 28.4 | 40.2 | 14.9 | 24.4 | 3437.8 | 4050 | 825.06 | exact | exact | 100.0% |
| openh264 | 27.7 | 37.5 | 12.2 | 19.5 | 37.5 | 71 | 8.99 | 26.0 | 24.3 |  |
| openh264-screen | 34.8 | 48.4 | 11.8 | 16.0 | 37.3 | 71 | 8.96 | 26.1 | 24.5 |  |
| x264 | 28.6 | n/a | 7.4 | n/a | 40.6 | n/a | 9.73 | 25.8 | 24.0 |  |
| x264-444 | 35.9 | n/a | 22.3 | n/a | 41.1 | n/a | 9.88 | 23.4 | 20.4 |  |

### mandelbrot, 1920x1080 at 60 frames a second (H.264 aims for 13.5 Mbit/s)

| candidate | encode ms | p95 | decode ms | p95 | kB/frame | largest kB | Mbit/s | PSNR dB | worst frame | changed |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| tiles | 30.8 | 41.2 | 15.3 | 20.8 | 3843.3 | 4353 | 1844.80 | exact | exact | 100.0% |
| openh264 | 28.3 | 39.8 | 12.1 | 19.3 | 28.1 | 71 | 13.49 | 24.3 | 22.9 |  |
| openh264-screen | 40.4 | 59.9 | 12.8 | 18.7 | 37.0 | 71 | 17.76 | 24.8 | 23.6 |  |
| x264 | 30.7 | n/a | 6.2 | n/a | 30.3 | n/a | 14.54 | 24.0 | 22.5 |  |
| x264-444 | 41.7 | n/a | 22.9 | n/a | 30.5 | n/a | 14.63 | 20.4 | 18.5 |  |

### scroll, 1280x720 at 30 frames a second (H.264 aims for 4.0 Mbit/s)

| candidate | encode ms | p95 | decode ms | p95 | kB/frame | largest kB | Mbit/s | PSNR dB | worst frame | changed |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| tiles | 3.1 | 6.4 | 3.5 | 6.2 | 327.2 | 372 | 78.54 | exact | exact | 77.0% |
| openh264 | 8.7 | 11.0 | 3.6 | 6.9 | 7.3 | 97 | 1.75 | 41.0 | 35.2 |  |
| openh264-screen | 14.5 | 19.8 | 3.9 | 6.5 | 2.7 | 97 | 0.64 | 36.4 | 35.8 |  |
| x264 | 12.9 | n/a | 2.3 | n/a | 10.5 | n/a | 2.52 | 43.0 | 34.3 |  |
| x264-444 | 14.6 | n/a | 8.1 | n/a | 11.3 | n/a | 2.72 | 43.4 | 33.8 |  |

### scroll, 1280x720 at 60 frames a second (H.264 aims for 6.0 Mbit/s)

| candidate | encode ms | p95 | decode ms | p95 | kB/frame | largest kB | Mbit/s | PSNR dB | worst frame | changed |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| tiles | 3.2 | 6.6 | 2.7 | 6.1 | 327.1 | 372 | 157.02 | exact | exact | 76.5% |
| openh264 | 8.3 | 11.8 | 3.4 | 6.5 | 4.6 | 97 | 2.21 | 41.8 | 35.9 |  |
| openh264-screen | 13.8 | 21.3 | 3.1 | 6.5 | 1.8 | 97 | 0.86 | 36.5 | 35.9 |  |
| x264 | 10.9 | n/a | 2.5 | n/a | 6.2 | n/a | 2.99 | 43.3 | 32.9 |  |
| x264-444 | 16.3 | n/a | 6.1 | n/a | 7.4 | n/a | 3.53 | 44.4 | 33.3 |  |

### scroll, 1920x1080 at 30 frames a second (H.264 aims for 9.0 Mbit/s)

| candidate | encode ms | p95 | decode ms | p95 | kB/frame | largest kB | Mbit/s | PSNR dB | worst frame | changed |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| tiles | 6.1 | 8.8 | 5.7 | 8.3 | 556.9 | 597 | 133.66 | exact | exact | 55.5% |
| openh264 | 19.5 | 26.3 | 8.0 | 12.0 | 10.2 | 147 | 2.46 | 42.0 | 37.2 |  |
| openh264-screen | 31.6 | 43.0 | 7.4 | 12.4 | 4.2 | 147 | 1.00 | 37.3 | 37.0 |  |
| x264 | 31.0 | n/a | 5.3 | n/a | 17.0 | n/a | 4.07 | 45.2 | 38.0 |  |
| x264-444 | 33.1 | n/a | 16.2 | n/a | 17.8 | n/a | 4.28 | 47.1 | 38.3 |  |

### scroll, 1920x1080 at 60 frames a second (H.264 aims for 13.5 Mbit/s)

| candidate | encode ms | p95 | decode ms | p95 | kB/frame | largest kB | Mbit/s | PSNR dB | worst frame | changed |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| tiles | 6.7 | 9.5 | 5.8 | 9.0 | 556.6 | 598 | 267.17 | exact | exact | 54.9% |
| openh264 | 19.5 | 27.6 | 8.2 | 11.7 | 7.3 | 147 | 3.50 | 42.3 | 37.2 |  |
| openh264-screen | 25.9 | 37.2 | 5.9 | 9.3 | 3.2 | 147 | 1.55 | 37.4 | 37.2 |  |
| x264 | 25.9 | n/a | 5.0 | n/a | 11.6 | n/a | 5.55 | 45.2 | 36.0 |  |
| x264-444 | 34.8 | n/a | 20.6 | n/a | 12.5 | n/a | 6.00 | 46.2 | 35.9 |  |

### ui, 1280x720 at 30 frames a second (H.264 aims for 4.0 Mbit/s)

| candidate | encode ms | p95 | decode ms | p95 | kB/frame | largest kB | Mbit/s | PSNR dB | worst frame | changed |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| tiles | 0.2 | 0.2 | 0.2 | 0.1 | 19.7 | 366 | 4.73 | exact | exact | 4.1% |
| openh264 | 4.8 | 8.7 | 3.0 | 6.1 | 3.3 | 96 | 0.79 | 37.3 | 36.0 |  |
| openh264-screen | 14.7 | 22.2 | 3.4 | 6.9 | 2.1 | 96 | 0.51 | 36.3 | 36.0 |  |
| x264 | 10.3 | n/a | 2.8 | n/a | 9.7 | n/a | 2.33 | 42.6 | 34.7 |  |
| x264-444 | 12.9 | n/a | 9.0 | n/a | 10.7 | n/a | 2.58 | 43.3 | 34.0 |  |

### ui, 1280x720 at 60 frames a second (H.264 aims for 6.0 Mbit/s)

| candidate | encode ms | p95 | decode ms | p95 | kB/frame | largest kB | Mbit/s | PSNR dB | worst frame | changed |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| tiles | 0.2 | 0.2 | 0.2 | 0.1 | 17.7 | 366 | 8.49 | exact | exact | 3.5% |
| openh264 | 5.2 | 9.6 | 3.1 | 6.5 | 2.4 | 96 | 1.14 | 37.4 | 36.0 |  |
| openh264-screen | 14.0 | 21.3 | 3.0 | 6.3 | 1.5 | 96 | 0.70 | 36.2 | 36.0 |  |
| x264 | 11.8 | n/a | 3.0 | n/a | 6.6 | n/a | 3.18 | 42.7 | 32.8 |  |
| x264-444 | 15.5 | n/a | 8.4 | n/a | 7.1 | n/a | 3.41 | 44.5 | 33.3 |  |

### ui, 1920x1080 at 30 frames a second (H.264 aims for 9.0 Mbit/s)

| candidate | encode ms | p95 | decode ms | p95 | kB/frame | largest kB | Mbit/s | PSNR dB | worst frame | changed |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| tiles | 0.2 | 0.2 | 0.3 | 0.2 | 21.5 | 564 | 5.16 | exact | exact | 2.4% |
| openh264 | 11.7 | 17.4 | 5.9 | 10.2 | 4.1 | 146 | 0.98 | 38.6 | 37.2 |  |
| openh264-screen | 21.8 | 32.2 | 5.3 | 9.3 | 2.7 | 146 | 0.65 | 37.5 | 37.2 |  |
| x264 | 19.4 | n/a | 5.8 | n/a | 15.1 | n/a | 3.63 | 45.2 | 38.6 |  |
| x264-444 | 26.5 | n/a | 20.1 | n/a | 15.7 | n/a | 3.78 | 47.8 | 38.4 |  |

### ui, 1920x1080 at 60 frames a second (H.264 aims for 13.5 Mbit/s)

| candidate | encode ms | p95 | decode ms | p95 | kB/frame | largest kB | Mbit/s | PSNR dB | worst frame | changed |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| tiles | 0.2 | 0.2 | 0.2 | 0.2 | 18.4 | 564 | 8.82 | exact | exact | 1.9% |
| openh264 | 11.0 | 15.6 | 5.4 | 8.2 | 2.8 | 146 | 1.33 | 38.6 | 37.2 |  |
| openh264-screen | 23.1 | 33.1 | 5.4 | 8.7 | 1.8 | 146 | 0.84 | 37.5 | 37.2 |  |
| x264 | 18.7 | n/a | 4.1 | n/a | 10.5 | n/a | 5.04 | 45.0 | 36.0 |  |
| x264-444 | 26.7 | n/a | 15.5 | n/a | 11.2 | n/a | 5.36 | 46.8 | 36.0 |  |

### What the numbers say

Bit rates at 1920x1080 and 30 frames a second, from the tables above:

| Clip         | Tiles, Mbit/s | H.264, Mbit/s | Tiles encode, ms | OpenH264 encode, ms |
| ------------ | ------------: | ------------: | ---------------: | ------------------: |
| `ui`         |           5.2 |    0.7 to 3.8 |              0.2 |                11.7 |
| `video`      |          69.7 |    8.5 to 9.7 |              2.1 |                15.8 |
| `scroll`     |         133.7 |    1.0 to 4.3 |              6.1 |                19.5 |
| `mandelbrot` |         825.1 |    9.0 to 9.9 |             28.4 |                27.7 |

- **Bytes.** Where everything changes, tiles need 90 to 150 times the bytes
  of H.264 (`mandelbrot`: 3.4 MB against 37 kB a frame). Where a third
  changes and the content compresses well, 8 to 11 times (`video`). For a
  still window with a small animation the tiles are already small, and exact.
- **Time.** On content LZ4 cannot shrink, compressing the tiles costs as much
  CPU as encoding H.264 (28 ms against 28 ms at 1920x1080), so on film the
  tiles are no cheaper for the sender and 90 times heavier for the network.
  On everything else the tiles are 3 to 50 times cheaper than any encoder.
- **OpenH264 against x264.** On `video` and `mandelbrot` the two are within
  1 dB of each other at the same bit rate, and OpenH264 in process took the
  same time or less than x264 through ffmpeg (which the method overstates).
  On text x264 is better, 43 to 45 dB against 37 to 42 dB, and spends 1.4 to
  4 times the bits to get there. OpenH264 stops refining a still picture
  at about 37 to 39 dB however many bits it has left (`ui`: 1 Mbit/s used of
  9): a still area must go back to tiles to become sharp.
- **OpenH264's screen content mode** took 1.2 to 3 times as long to encode,
  used fewer bits on text and gave 1 to 5 dB less there, for at most 0.5 dB
  more on the other clips. It is not worth using here.
- **4:4:4** gains 0.4 to 2.6 dB on text and loses 0.6 to 3.6 dB on the two video clips at the
  same bit rate, and takes two to four times as long to decode. With tiles
  for text it has no place.
- **Frame time.** 60 frames a second leaves 16.7 ms a frame. OpenH264 on one
  thread of this loaded machine encodes 1280x720 in 5 to 12 ms and 1920x1080
  in 11 to 28 ms: 1280x720 at 60 is within reach in software, 1920x1080 at 60
  is not here, and at 30 only just for film. Decoding takes 3 to 12 ms. This
  is where VA-API, or more than one thread, would have to help.
- **Film quality** in `mandelbrot` is low for every encoder (23 to 26 dB):
  the clip is harder than the bit rate allows. It shows that the encoders are
  level, not what film will look like; real film at these rates looks far
  better.
- **Key frames** are 29 to 147 kB, against 0.16 to 4.4 MB for a whole picture
  as tiles: starting or restarting a video area is cheap.
- The `worst frame` of x264 on text is the first few frames, before its rate
  control settles.

## What each candidate would cost to ship

Tileception ships `.deb` packages for Debian 13 and Ubuntu 24.04 and newer, on
amd64 and arm64, and an ISO. `scripts/build-deb.sh` takes library dependencies
from `dpkg-shlibdeps`; build packages are listed in `deps/debian.txt`.

### OpenH264

- **Licence**: the source is BSD-2-Clause, which fits Tileception's MIT.
  H.264 itself is covered by patents licensed through a pool. Cisco pays those
  royalties only for the binaries Cisco itself builds, and only when the
  product downloads that binary from Cisco onto the user's machine and lets
  the user switch it off. A copy built from source, which is what the
  `openh264` crate does by default and what Debian's `libopenh264` package is,
  is not covered by Cisco's licence. Debian and Ubuntu ship such builds
  regardless; Fedora does not and uses Cisco's binary. Whether that matters
  for Tileception is the owner's call, see the decisions below.
- **Three ways to link it**, all with the same crate:
  1. Build from source into the binary (`source` feature, as the harness
     does). Adds `g++` and `nasm` to the build packages and roughly 1 MB to
     the binary (the four static libraries are 2.7 MB before linking; the
     whole harness with the handoff crate is 2.4 MB). No runtime package.
     The crate only has assembly for x86: **an arm64 build falls back to
     plain C** and must be measured before it is shipped there.
  2. Load `libopenh264.so` at run time (`libloading` feature) from the
     distribution's package (`libopenh264-7` on Ubuntu 24.04, 1 MB installed,
     in `universe`; Debian 13 has a newer one). No build packages, no size in
     the binary, NEON on arm64, and the package can be a `Recommends`: without
     it, windows stay on tiles. The crate checks a hash of Cisco's known
     binaries by default, so a distribution's build needs
     `from_blob_path_unchecked`, an `unsafe` call, in a workspace that denies
     `unsafe_code`; and the library (2.4 on Ubuntu 24.04) must match the
     crate's bindings (2.7), which is not checked here.
  3. Load Cisco's binary, downloaded on first use, for the patent cover. Needs
     a download step, a setting to switch it off and Cisco's notice in the
     interface.
- **Latency**: no B-frames at all, one frame in gives one frame out. A key
  frame on demand is `Encoder::force_intra_frame`. It has no rolling intra
  refresh, which a reliable link does not need. Rate control wants frame
  skipping switched on to hold a bit rate strictly; handoff's own
  acknowledgements already pace the stream.
- **Limits**: 4:2:0 only, no lossless mode. Decoding is included, so both
  ends need nothing else.

### x264 through ffmpeg (libavcodec)

- **Licence**: x264 is GPL-2.0-or-later. Debian's and Ubuntu's ffmpeg is built
  with `--enable-gpl` (checked here: `ffmpeg -buildconf`), so their
  `libavcodec` is GPL too. Linking either into `tileception` makes the
  distributed binary a GPL work; MIT allows that, but the packages would then
  be GPL as a whole. Running the `ffmpeg` program as a separate process, as
  the harness does, keeps Tileception's own licence but adds a process, pipes
  and a copy per frame. An LGPL build of ffmpeg with only `h264_vaapi` or
  `libopenh264` would avoid the GPL, but nobody packages one: Tileception
  would have to build and ship ffmpeg itself. Ubuntu's ffmpeg has no
  `libopenh264` encoder (checked on 24.04).
- **Build and packages**: `ffmpeg-next` needs `libavcodec-dev`,
  `libavutil-dev`, `libswscale-dev` and `clang` (bindgen) at build time, and
  ties each package to that release's ffmpeg major version, which the
  per-release builds already handle. At run time `libavcodec60` is 16 MB
  installed and depends on about 45 more packages; most desktops have it already, the
  ISO would grow.
- **Latency**: `-tune zerolatency` removes B-frames, lookahead and frame
  threads. Key frames on demand and rolling intra refresh
  (`intra-refresh=1`) are both there.
- **Quality**: the only candidate with 4:4:4 and a lossless mode, so the only
  one that could carry text without the tiles. 4:4:4 decodes in software
  only: hardware decoders take 4:2:0.

### VA-API

Not measured: no GPU here. How it would be wired:

- **Through ffmpeg**: `h264_vaapi` with an `AVHWFramesContext`. This is the
  least code and brings the GPL question above with it, because of the
  distribution's ffmpeg build, although VA-API itself has no such strings.
- **Directly**: `libva` (MIT, `libva2` is 0.2 MB) through the `cros-libva`
  bindings, with the H.264 bitstream headers written by `cros-codecs`, which has
  an H.264 encoder on VA-API, or by hand. More code, no ffmpeg, no GPL, and only `libva-dev` at build time.
- **At run time** the sender needs a driver that encodes H.264
  (`VAEntrypointEncSlice` or `EncSliceLP` in `vainfo`): `intel-media-va-driver`
  on Intel, `mesa-va-drivers` on AMD (Debian and Ubuntu build Mesa with the
  H.264 encoder; Fedora does not). The receiver needs one that decodes it.
  NVIDIA's own driver has no VA-API encoder, and `nvidia-vaapi-driver` only
  decodes. Virtual machines, the headless backend and most ARM boards have
  none. So VA-API can only ever be an addition: **a software path must exist
  on both ends**, and the two ends must agree on what each can do when they
  link (`PROTOCOL` in `wire.rs` already covers version differences).
- **Zero copy**: today the window is drawn into a GL texture and read back.
  With VA-API the sender could draw into a dmabuf from GBM instead, import
  that as a VA surface (`VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2`), let the
  GPU's video processor turn RGB into NV12 and encode it, with no pixels
  crossing to the CPU. The receiver could decode to a VA surface, export it
  (`vaExportSurfaceHandle`) and import the NV12 dmabuf into the renderer as
  a texture, as it does for programs' own dmabufs. Both are the real gain of
  VA-API, and both are work in the renderer that the PoC does not attempt.
- **Latency**: set B-frames to none (`-bf 0`; some drivers default to two)
  and use the low-power encoder on Intel where there is one. Key frames on
  demand work; intra refresh depends on the driver.
- **The harness** measures the simple, copying way (`hwupload` from RGBA in
  system memory), which is the upper bound for what VA-API costs.

## How it would fit into handoff

Not built; this is the shape the numbers point to.

- **A video area inside the picture, not a video window.** The tiles already
  update any rectangle. A new message would carry H.264 for one rectangle of
  the picture (aligned to 16 pixels), which the receiver decodes and paints
  into the same `Canvas`. Everything outside that rectangle stays tiles and
  stays exact: the title bar, the controls under a video, a chat next to a
  stream.
- **Finding the video area.** Per cell of the 128x64 grid, count in how many
  of the last 30 pictures it was damaged. Cells damaged in more than half of
  them are busy. When the busy cells' bounding rectangle is at least 256x144
  and has stayed put for a second, it becomes the video area. In the clips
  above that picks all of `mandelbrot`, the moving third of `video`, and
  nothing in `ui` (its animation is 160x96, below the limit, and costs the
  tiles 5 to 9 Mbit/s). `scroll` would be picked too; see the next point.
- **Text stays sharp by going back to tiles.** H.264 at 4:2:0 halves the
  colour resolution, and the encoders above leave text at 36 to 45 dB. When
  the video area has been still for a few hundred milliseconds, the sender
  sends it once more as tiles, which makes it exact, and leaves video mode
  after two seconds without change. A scrolling page is then blurred only
  while it moves and snaps sharp when it stops, as remote desktops do. The
  alternative, never using video for text, keeps scrolling at tens to
  hundreds of Mbit/s.
- **Key frames** when the area starts, moves or changes size, after a pause
  (`Stream::restart`), and after a picture was dropped between encoder and
  wire. Dropping a picture before it is encoded costs nothing.
- **Pacing** stays as it is: one picture in flight. The encoder's target
  could later follow the measured time between send and acknowledgement.
- **Negotiation**: each side says which decoders it has when linking; a
  sender only uses video for a receiver that can decode it.

## Recommendation

1. **Keep tiles as the default path and add H.264 only for a detected video
   area**, as sketched above. The measurements leave no doubt about the need
   (two orders of magnitude in bytes for film) nor about the limits (text
   must not stay in H.264).
2. **Start with OpenH264 as the software codec on both ends.** It is the only
   candidate that is permissively licensed, needs no GPU, includes a decoder,
   has no frame delay, and can be confined to a small dependency. In these
   measurements it is as fast as x264 at `ultrafast` run through ffmpeg, at
   the same quality on film; x264's advantages (4:4:4, lossless, better text
   at the same rate) are what the tiles already provide.
3. **Do not link x264 or the distributions' libavcodec** unless the owner is
   content to distribute Tileception's packages under the GPL.
4. **Add VA-API later, behind the same message and the same detection**,
   talking to `libva` directly rather than through ffmpeg, for machines where
   software encoding at 1920x1080 and 60 frames a second is too slow. Decide
   after the numbers below exist.

## Still to measure on real hardware

- `./vaapi.sh` on at least one Intel and one AMD machine: encode and decode
  time per frame, and quality at the same bit rate, against `x264` and
  `tiles` on the same machine. Add `--candidates tiles,openh264,x264,vaapi`
  to have OpenH264 in the same table.
- The same on an idle machine without VA-API, to replace the noisy absolute
  times above.
- OpenH264 on arm64, built from source (no assembly) and from the
  distribution's library (NEON).
- Glass-to-glass latency between two real machines over Ethernet and Wi-Fi,
  with tiles and with the video area: the harness measures the codecs, not
  the readback, the network or the upload to a texture.
- Zero-copy VA-API (dmabuf in, dmabuf out) against the copying path the
  harness measures.
- A real film clip and a real game, next to the synthetic ones.
- Power drawn on a laptop while a video window is shared, software against
  VA-API.
