//! Screenshots: decoded and written again as plain PNG, so only pictures
//! are hosted, and kept under names nobody can guess.

use std::{
    io::Cursor,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant},
};

use ring::rand::{SecureRandom as _, SystemRandom};

const SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

/// The picture in `bytes`, encoded again. Metadata, extra frames and
/// anything after the picture are left behind.
pub fn sanitize(bytes: &[u8], max_pixels: u64) -> Result<Vec<u8>, String> {
    if !bytes.starts_with(SIGNATURE) {
        return Err("the screenshot is not a PNG picture".into());
    }
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().map_err(|error| format!("the screenshot cannot be read: {error}"))?;
    let (width, height) = (reader.info().width, reader.info().height);
    if u64::from(width) * u64::from(height) > max_pixels {
        return Err(format!("the screenshot is too large: {width} x {height} pixels"));
    }
    let size = reader.output_buffer_size().ok_or("the screenshot is too large")?;
    let mut pixels = vec![0; size];
    let frame = reader.next_frame(&mut pixels).map_err(|error| format!("the screenshot cannot be read: {error}"))?;
    pixels.truncate(frame.buffer_size());
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, frame.width, frame.height);
    encoder.set_color(frame.color_type);
    encoder.set_depth(frame.bit_depth);
    let mut writer = encoder.write_header().map_err(|error| format!("the screenshot cannot be stored: {error}"))?;
    writer.write_image_data(&pixels).map_err(|error| format!("the screenshot cannot be stored: {error}"))?;
    writer.finish().map_err(|error| format!("the screenshot cannot be stored: {error}"))?;
    Ok(out)
}

/// `name` is one of ours: 32 hex digits and `.png`, never a path.
pub fn valid_name(name: &str) -> bool {
    name.strip_suffix(".png")
        .is_some_and(|stem| stem.len() == 32 && stem.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')))
}

#[derive(Debug)]
pub enum StoreError {
    Full,
    Io(std::io::Error),
}

/// How long the folder's size is trusted before it is counted again:
/// pictures deleted by hand must free their room without a restart.
const RECOUNT: Duration = Duration::from_secs(600);

/// 128 random bits as 32 hexadecimal digits.
pub fn random_id() -> std::io::Result<String> {
    let mut random = [0; 16];
    SystemRandom::new().fill(&mut random).map_err(|_| std::io::Error::other("no random numbers"))?;
    Ok(random.iter().map(|byte| format!("{byte:02x}")).collect())
}

pub struct Store {
    dir: PathBuf,
    max_bytes: u64,
    /// The bytes in use, and when they were last counted from the folder.
    used: Mutex<(u64, Instant)>,
}

fn count(dir: &Path) -> std::io::Result<u64> {
    let mut used = 0;
    for entry in std::fs::read_dir(dir)? {
        used += entry?.metadata()?.len();
    }
    Ok(used)
}

impl Store {
    /// Opens (and creates) the folder, counting what it holds already.
    pub fn open(dir: &Path, max_bytes: u64) -> std::io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        Ok(Self { dir: dir.to_path_buf(), max_bytes, used: Mutex::new((count(dir)?, Instant::now())) })
    }

    /// Stores a sanitized picture under a new random name, which it returns.
    pub fn save(&self, png: &[u8]) -> Result<String, StoreError> {
        let size = png.len() as u64;
        {
            let mut used = self.used.lock().map_err(|_| StoreError::Full)?;
            // Counted again now and then, and before saying it is full:
            // someone may have deleted pictures from the volume.
            if used.1.elapsed() >= RECOUNT || used.0 + size > self.max_bytes {
                *used = (count(&self.dir).map_err(StoreError::Io)?, Instant::now());
            }
            if used.0 + size > self.max_bytes {
                return Err(StoreError::Full);
            }
            used.0 += size;
        }
        let written = self.write(png);
        if written.is_err() {
            self.release(size);
        }
        written.map_err(StoreError::Io)
    }

    fn write(&self, png: &[u8]) -> std::io::Result<String> {
        let name = format!("{}.png", random_id()?);
        // Written beside it first: a half-written picture is never served.
        let temporary = self.dir.join(format!("{name}.new"));
        let written = std::fs::write(&temporary, png).and_then(|()| std::fs::rename(&temporary, self.dir.join(&name)));
        if written.is_err() {
            let _ = std::fs::remove_file(&temporary);
        }
        written.map(|()| name)
    }

    fn release(&self, size: u64) {
        if let Ok(mut used) = self.used.lock() {
            used.0 = used.0.saturating_sub(size);
        }
    }

    /// Takes back a picture whose issue could not be filed.
    pub fn remove(&self, name: &str) {
        let Some(path) = self.path(name) else { return };
        if let Ok(metadata) = std::fs::metadata(&path) {
            if std::fs::remove_file(&path).is_ok() {
                self.release(metadata.len());
            }
        }
    }

    /// The stored picture's path, for a name of ours.
    pub fn path(&self, name: &str) -> Option<PathBuf> {
        valid_name(name).then(|| self.dir.join(name))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "tests fail on unexpected values")]
    use super::*;

    pub(crate) fn picture(width: u32, height: u32) -> Vec<u8> {
        let mut out = Vec::new();
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.add_text_chunk("Comment".into(), "private note".into()).unwrap();
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&vec![120; (width * height * 4) as usize]).unwrap();
        writer.finish().unwrap();
        out
    }

    #[test]
    fn keeps_the_picture_and_nothing_else() {
        let mut original = picture(8, 4);
        original.extend_from_slice(b"<script>alert(1)</script>");
        let clean = sanitize(&original, 1000).unwrap();
        assert!(clean.starts_with(SIGNATURE));
        let find = |hay: &[u8], needle: &[u8]| hay.windows(needle.len()).any(|window| window == needle);
        assert!(find(&original, b"private note") && !find(&clean, b"private note"));
        assert!(!find(&clean, b"<script>"));
        let reader = png::Decoder::new(Cursor::new(&clean)).read_info().unwrap();
        assert_eq!((reader.info().width, reader.info().height), (8, 4));
    }

    #[test]
    fn refuses_what_is_not_a_picture() {
        assert!(sanitize(b"GIF89a", 1000).unwrap_err().contains("not a PNG"));
        let mut broken = SIGNATURE.to_vec();
        broken.extend_from_slice(b"#!/bin/sh\nrm -rf /\n");
        assert!(sanitize(&broken, 1000).unwrap_err().contains("cannot be read"));
        assert!(sanitize(&picture(40, 30), 1000).unwrap_err().contains("too large"));
    }

    #[test]
    fn stores_under_unguessable_names_up_to_a_cap() {
        let dir = std::env::temp_dir().join(format!("tileception-relay-store-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Store::open(&dir, 25).unwrap();
        let first = store.save(b"0123456789").unwrap();
        let second = store.save(b"0123456789").unwrap();
        assert!(valid_name(&first) && valid_name(&second) && first != second);
        assert!(matches!(store.save(b"0123456789"), Err(StoreError::Full)));
        store.remove(&first);
        assert!(!store.path(&first).unwrap().exists());
        store.save(b"0123456789").unwrap();
        // Room made by deleting a picture by hand is found without a restart.
        assert!(matches!(store.save(b"0123456789"), Err(StoreError::Full)));
        std::fs::remove_file(store.path(&second).unwrap()).unwrap();
        store.save(b"0123456789").unwrap();
        // What is there counts after a restart.
        assert!(matches!(Store::open(&dir, 25).unwrap().save(b"0123456789"), Err(StoreError::Full)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_serves_its_own_names() {
        assert!(valid_name("0123456789abcdef0123456789abcdef.png"));
        for name in [
            "../../etc/passwd",
            "0123456789abcdef0123456789abcdef.png.new",
            "0123456789ABCDEF0123456789abcdef.png",
            ".png",
        ] {
            assert!(!valid_name(name), "{name}");
        }
    }
}
