//! The server half of the browser handoff proof of concept: a WebTransport
//! endpoint with the derived certificate (`cert`), which answers pings,
//! sends H.264 of a synthetic moving picture from Tileception's own encoder
//! (`tileception_handoff::video::codec`), and sends bulk bytes to measure
//! throughput. The page in `public/` is the other half.
//!
//! The streams carry a small format of their own, not handoff messages: this
//! measures the transport and the decoder, not the protocol.
//!
//! - Control, the one bidirectional stream the page opens: frames of a kind
//!   byte, a big-endian u32 length and the payload.
//! - Video, a unidirectional stream from the server that starts with `V`:
//!   per frame a key byte, the capture time (f64 Unix milliseconds,
//!   big-endian), a big-endian u32 length and the Annex B bytes.
//! - Bulk, a unidirectional stream from the server that starts with `B`:
//!   the requested number of bytes, then the end of the stream.

mod cert;

use std::{
    error::Error,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use tileception_handoff::video::codec::{Codec, Encoder};
use tokio::sync::{Mutex, mpsc};
use wtransport::{
    Connection, Endpoint, Identity, ServerConfig,
    endpoint::IncomingSession,
    tls::{Certificate, CertificateChain, PrivateKey},
};

type Res<T> = Result<T, Box<dyn Error + Send + Sync>>;

const DEFAULT_PORT: u16 = 4433;
const PATH: &str = "/handoff";

// Control frames, page to server.
const PING: u8 = 1;
const START: u8 = 2;
const STOP: u8 = 3;
const KEY: u8 = 4;
const BULK: u8 = 6;
// Control frames, server to page.
const PONG: u8 = 1;
const INFO: u8 = 5;

const USAGE: &str = "\
usage: handoff-web-poc serve [--port N]
       handoff-web-poc hashes [--weeks N]   the page's table of certificate hashes, as JavaScript
       handoff-web-poc show                 this week's certificate, as base64 DER and its hash
       handoff-web-poc frames <file>        a second of 1920x1080 H.264 (Annex B), to inspect";

fn main() -> Res<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let value = |name: &str| args.iter().position(|arg| arg == name).and_then(|at| args.get(at + 1)).cloned();
    match args.first().map(String::as_str) {
        Some("serve") => {
            let port = value("--port").map(|port| port.parse()).transpose()?.unwrap_or(DEFAULT_PORT);
            tokio::runtime::Runtime::new()?.block_on(serve(port))
        }
        Some("hashes") => {
            let weeks: u64 = value("--weeks").map(|weeks| weeks.parse()).transpose()?.unwrap_or(160);
            print!("{}", hashes(weeks));
            Ok(())
        }
        Some("show") => {
            let certificate = cert::for_week(cert::week_of(unix_seconds()));
            println!("{}", hex(&cert::hash(&certificate)));
            println!("{}", base64(&certificate.der));
            Ok(())
        }
        Some("frames") => {
            let path = args.get(1).ok_or(USAGE)?;
            let codec = Codec::load().map_err(|error| error.to_string())?;
            let (width, height) = (1920, 1080);
            let bit_rate =
                tileception_handoff::video::bit_rate(tileception_handoff::Area { left: 0, top: 0, width, height });
            let mut encoder = Encoder::new(&codec, width, height, bit_rate, 60.0).map_err(|error| error.0)?;
            let mut picture = Synthetic::new(width, height, 0);
            let mut out = Vec::new();
            for frame in 0..60u64 {
                picture.draw(frame);
                if let Some(encoded) =
                    encoder.encode(&picture.luma, &picture.blue, &picture.red, frame * 16).map_err(|error| error.0)?
                {
                    out.extend_from_slice(encoded.bytes);
                }
            }
            std::fs::write(path, out)?;
            Ok(())
        }
        _ => {
            eprintln!("{USAGE}");
            std::process::exit(2)
        }
    }
}

fn unix_seconds() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|since| since.as_secs()).unwrap_or(0)
}

fn unix_milliseconds() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|since| since.as_secs_f64() * 1000.0).unwrap_or(0.0)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (at, byte)| n | u32::from(*byte) << (16 - 8 * at));
        for at in 0..4 {
            if at <= chunk.len() {
                out.push(ALPHABET[(n >> (18 - 6 * at) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// The certificate hashes of the weeks from a little before now on, for the
/// page: it works out the week from its own clock and offers that week's
/// hash and its neighbours'.
fn hashes(weeks: u64) -> String {
    let first = cert::week_of(unix_seconds()).saturating_sub(4);
    let mut out = String::from(
        "// Generated by `handoff-web-poc hashes`: the SHA-256 of the derived\n\
         // certificate of each week, from week FIRST on (weeks since the Unix epoch).\n",
    );
    out.push_str(&format!(
        "export const WEEK = {};\nexport const FIRST = {first};\nexport const HASHES = [\n",
        cert::WEEK
    ));
    for week in first..first + weeks {
        out.push_str(&format!("  \"{}\",\n", hex(&cert::hash(&cert::for_week(week)))));
    }
    out.push_str("];\n");
    out
}

async fn serve(port: u16) -> Res<()> {
    let week = cert::week_of(unix_seconds());
    let certificate = cert::for_week(week);
    let identity = Identity::new(
        CertificateChain::single(Certificate::from_der(certificate.der.clone())?),
        PrivateKey::from_der_pkcs8(certificate.key.clone()),
    );
    let config = ServerConfig::builder()
        .with_bind_default(port)
        .with_identity(identity)
        .keep_alive_interval(Some(Duration::from_secs(2)))
        .build();
    let endpoint = Endpoint::server(config)?;
    eprintln!(
        "listening on UDP port {port}, week {week}, certificate {} (valid {} to {} Unix seconds)",
        hex(&cert::hash(&certificate)),
        certificate.not_before,
        certificate.not_after
    );
    eprintln!("the certificate is not rotated: restart the server in a new week");
    loop {
        let incoming = endpoint.accept().await;
        tokio::spawn(async move {
            if let Err(error) = session(incoming).await {
                eprintln!("session ended: {error}");
            }
        });
    }
}

async fn session(incoming: IncomingSession) -> Res<()> {
    let request = incoming.await?;
    let origin = request.origin().unwrap_or("(no origin)").to_owned();
    eprintln!("session from {} for {} (origin {origin})", request.remote_address(), request.path());
    if request.path() != PATH {
        request.not_found().await;
        return Ok(());
    }
    let connection = Arc::new(request.accept().await?);
    let (send, mut receive) = connection.accept_bi().await?;
    let send = Arc::new(Mutex::new(send));
    let video: Arc<Mutex<Option<Video>>> = Arc::new(Mutex::new(None));
    let codec = Codec::load();
    let info = match &codec {
        Ok(codec) => format!("OpenH264 {} on the server", codec.version()),
        Err(error) => format!("no H.264 on the server: {error}"),
    };
    write_frame(&send, INFO, info.as_bytes()).await?;

    loop {
        let mut head = [0u8; 5];
        if receive.read_exact(&mut head).await.is_err() {
            break;
        }
        let length = u32::from_be_bytes([head[1], head[2], head[3], head[4]]) as usize;
        if length > 1 << 16 {
            return Err("control frame too large".into());
        }
        let mut payload = vec![0u8; length];
        receive.read_exact(&mut payload).await?;
        match head[0] {
            PING => {
                let mut reply = payload.clone();
                reply.extend_from_slice(&unix_milliseconds().to_be_bytes());
                write_frame(&send, PONG, &reply).await?;
            }
            START if payload.len() >= 6 => {
                let width = u32::from(u16::from_be_bytes([payload[0], payload[1]])) & !1;
                let height = u32::from(u16::from_be_bytes([payload[2], payload[3]])) & !1;
                let rate = u32::from(payload[4]).clamp(1, 120);
                let content = payload[5];
                if let Some(old) = video.lock().await.take() {
                    old.stop.store(true, Ordering::Relaxed);
                }
                match &codec {
                    Ok(codec) => {
                        let started = start_video(&connection, codec, width, height, rate, content).await;
                        match started {
                            Ok(started) => {
                                let bit_rate = tileception_handoff::video::bit_rate(tileception_handoff::Area {
                                    left: 0,
                                    top: 0,
                                    width,
                                    height,
                                });
                                let text = format!("video {width}x{height} at {rate} fps, {bit_rate} bit/s");
                                write_frame(&send, INFO, text.as_bytes()).await?;
                                *video.lock().await = Some(started);
                            }
                            Err(error) => write_frame(&send, INFO, format!("video failed: {error}").as_bytes()).await?,
                        }
                    }
                    Err(error) => write_frame(&send, INFO, format!("no H.264: {error}").as_bytes()).await?,
                }
            }
            STOP => {
                if let Some(old) = video.lock().await.take() {
                    old.stop.store(true, Ordering::Relaxed);
                }
            }
            KEY => {
                if let Some(video) = video.lock().await.as_ref() {
                    video.key.store(true, Ordering::Relaxed);
                }
            }
            BULK if payload.len() >= 4 => {
                let bytes = u32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]]) as usize;
                let connection = connection.clone();
                tokio::spawn(async move {
                    if let Err(error) = bulk(&connection, bytes).await {
                        eprintln!("bulk transfer failed: {error}");
                    }
                });
            }
            other => eprintln!("unknown control frame {other}"),
        }
    }
    if let Some(old) = video.lock().await.take() {
        old.stop.store(true, Ordering::Relaxed);
    }
    Ok(())
}

async fn write_frame(send: &Mutex<wtransport::SendStream>, kind: u8, payload: &[u8]) -> Res<()> {
    let mut frame = Vec::with_capacity(5 + payload.len());
    frame.push(kind);
    frame.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    frame.extend_from_slice(payload);
    send.lock().await.write_all(&frame).await?;
    Ok(())
}

async fn bulk(connection: &Connection, bytes: usize) -> Res<()> {
    let mut stream = connection.open_uni().await?.await?;
    stream.write_all(b"B").await?;
    let block = vec![0x5au8; 64 * 1024];
    let started = Instant::now();
    let mut left = bytes;
    while left > 0 {
        let now = left.min(block.len());
        stream.write_all(&block[..now]).await?;
        left -= now;
    }
    stream.finish().await?;
    eprintln!("sent {bytes} bulk bytes in {:.0} ms", started.elapsed().as_secs_f64() * 1000.0);
    Ok(())
}

struct Video {
    stop: Arc<AtomicBool>,
    key: Arc<AtomicBool>,
}

/// One encoded frame on its way to the page.
struct Frame {
    key: bool,
    captured: f64,
    bytes: Vec<u8>,
}

async fn start_video(
    connection: &Connection,
    codec: &Codec,
    width: u32,
    height: u32,
    rate: u32,
    content: u8,
) -> Res<Video> {
    let bit_rate = tileception_handoff::video::bit_rate(tileception_handoff::Area { left: 0, top: 0, width, height });
    let mut encoder = Encoder::new(codec, width, height, bit_rate, rate as f32).map_err(|error| error.0)?;
    let mut stream = connection.open_uni().await?.await?;
    stream.write_all(b"V").await?;
    let stop = Arc::new(AtomicBool::new(false));
    let key = Arc::new(AtomicBool::new(false));
    // A short queue: when the network falls behind, the encoder waits for
    // it instead of piling up frames, as one picture in flight does in
    // handoff.
    let (frames, mut queued) = mpsc::channel::<Frame>(2);

    let (thread_stop, thread_key) = (stop.clone(), key.clone());
    std::thread::spawn(move || {
        let mut picture = Synthetic::new(width, height, content);
        let interval = Duration::from_secs_f64(1.0 / f64::from(rate));
        let started = Instant::now();
        let mut next = started;
        let mut frame = 0u64;
        while !thread_stop.load(Ordering::Relaxed) {
            picture.draw(frame);
            if thread_key.swap(false, Ordering::Relaxed) {
                encoder.force_key();
            }
            let captured = unix_milliseconds();
            let when = started.elapsed().as_millis() as u64;
            match encoder.encode(&picture.luma, &picture.blue, &picture.red, when) {
                Ok(Some(encoded)) => {
                    let out = Frame { key: encoded.key, captured, bytes: encoded.bytes.to_vec() };
                    if frames.blocking_send(out).is_err() {
                        break;
                    }
                }
                Ok(None) => {}
                Err(error) => {
                    eprintln!("encoding failed: {error}");
                    break;
                }
            }
            frame += 1;
            next += interval;
            let now = Instant::now();
            if next > now {
                std::thread::sleep(next - now);
            } else {
                next = now;
            }
        }
    });

    tokio::spawn(async move {
        while let Some(frame) = queued.recv().await {
            let mut head = Vec::with_capacity(13);
            head.push(u8::from(frame.key));
            head.extend_from_slice(&frame.captured.to_be_bytes());
            head.extend_from_slice(&(frame.bytes.len() as u32).to_be_bytes());
            if stream.write_all(&head).await.is_err() || stream.write_all(&frame.bytes).await.is_err() {
                break;
            }
        }
    });
    Ok(Video { stop, key })
}

/// A moving test picture in I420, drawn straight into the planes.
struct Synthetic {
    width: usize,
    height: usize,
    content: u8,
    luma: Vec<u8>,
    blue: Vec<u8>,
    red: Vec<u8>,
}

impl Synthetic {
    fn new(width: u32, height: u32, content: u8) -> Synthetic {
        let (width, height) = (width as usize, height as usize);
        let chroma = (width / 2) * (height / 2);
        Synthetic {
            width,
            height,
            content,
            luma: vec![0; width * height],
            blue: vec![128; chroma],
            red: vec![128; chroma],
        }
    }

    /// Content 0: everything moves (a scrolling gradient with a bouncing
    /// square), like film. Content 1: lines of "text" scrolling up, like a
    /// scrolled page.
    fn draw(&mut self, frame: u64) {
        let (width, height) = (self.width, self.height);
        let t = frame as usize;
        if self.content == 1 {
            let scroll = t * 3;
            for y in 0..height {
                let line = (y + scroll) / 24;
                let in_line = (y + scroll) % 24;
                let row = &mut self.luma[y * width..(y + 1) * width];
                for (x, pixel) in row.iter_mut().enumerate() {
                    let glyph = (x / 9).wrapping_mul(2_654_435_761).wrapping_add(line.wrapping_mul(40_503)) % 7;
                    let ink = in_line > 4 && in_line < 18 && x % 9 < 6 && glyph > 1 && x < width * 3 / 4;
                    *pixel = if ink { 30 } else { 235 };
                }
            }
            self.blue.fill(128);
            self.red.fill(128);
        } else {
            for y in 0..height {
                let row = &mut self.luma[y * width..(y + 1) * width];
                for (x, pixel) in row.iter_mut().enumerate() {
                    *pixel = ((x + y + t * 4) % 220 + 16) as u8;
                }
            }
            let (chroma_width, chroma_height) = (width / 2, height / 2);
            for y in 0..chroma_height {
                for x in 0..chroma_width {
                    let at = y * chroma_width + x;
                    self.blue[at] = ((x * 255 / chroma_width.max(1) + t) % 256) as u8;
                    self.red[at] = ((y * 255 / chroma_height.max(1) + t * 2) % 256) as u8;
                }
            }
            let size = height / 4;
            let span_x = (width - size).max(1);
            let span_y = (height - size).max(1);
            let bounce = |position: usize, span: usize| {
                let p = position % (2 * span);
                if p < span { p } else { 2 * span - p }
            };
            let (left, top) = (bounce(t * 7, span_x), bounce(t * 5, span_y));
            for y in top..(top + size).min(height) {
                self.luma[y * width + left..y * width + (left + size).min(width)].fill(250);
            }
        }
    }
}
