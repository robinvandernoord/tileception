//! The background image, from `wallpaper` in the `[theme]` section. It is
//! decoded and scaled to the output once, on a thread of its own so the
//! desktop carries on meanwhile, then drawn behind everything. The
//! lock screen uses the same image. The file is watched, so a tool that
//! swaps the picture by overwriting it (Variety and the like) is followed.
//!
//! `wallpaper` may also be a folder: a picture from it is picked at random
//! for every screen, once per session or every `wallpaper_interval`, and
//! `next-wallpaper` picks another. A new picture fades in over the old one.

use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

use image::{DynamicImage, GenericImageView, RgbaImage, imageops::FilterType};
use smithay::{
    backend::{allocator::Fourcc, renderer::element::memory::MemoryRenderBuffer},
    reexports::calloop::{
        LoopHandle, channel,
        timer::{TimeoutAction, Timer},
    },
    utils::Transform,
};

/// How the image is made to fit the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scaling {
    /// Cover the whole screen, cropping what sticks out (keeps proportions).
    Fill,
    /// Show the whole image, with bars where the proportions differ.
    Fit,
    /// Stretch to the screen, ignoring proportions.
    Stretch,
    /// Original size, centred.
    Center,
}

impl Scaling {
    pub fn parse(value: &str) -> Result<Scaling, String> {
        match value {
            "fill" => Ok(Scaling::Fill),
            "fit" => Ok(Scaling::Fit),
            "stretch" => Ok(Scaling::Stretch),
            "center" => Ok(Scaling::Center),
            other => Err(format!("wallpaper_fit {other:?} is not fill, fit, stretch or center")),
        }
    }

    /// The matching swaylock `--scaling` value.
    pub fn swaylock(self) -> &'static str {
        match self {
            Scaling::Fill => "fill",
            Scaling::Fit => "fit",
            Scaling::Stretch => "stretch",
            Scaling::Center => "center",
        }
    }
}

/// Everything a scaled wallpaper is made from. A picture is loaded again
/// only when one of these changes, so reloading the config keeps it.
#[derive(Debug, Clone, PartialEq)]
pub struct Source {
    pub path: PathBuf,
    pub fit: Scaling,
    /// In physical pixels, so a change of scale alone keeps the picture.
    pub size: (u32, u32),
    /// Fills what the picture leaves of the screen.
    pub background: [f32; 4],
    /// Counts changes to the file itself.
    pub version: u64,
}

/// A decoded wallpaper, scaled for one output size.
#[derive(Debug, Clone)]
pub struct Wallpaper {
    pub source: Source,
    pub buffer: MemoryRenderBuffer,
    /// The picture this one replaced, fading out over it, and since when.
    pub previous: Option<(MemoryRenderBuffer, Instant)>,
}

/// The wallpaper of one screen.
#[derive(Debug, Default)]
pub struct Shown {
    pub picture: Option<Wallpaper>,
    /// What could not be loaded, so it is not tried again every frame.
    failed: Option<Source>,
    /// A picture is being loaded on its thread; one at a time per screen.
    loading: bool,
}

impl Shown {
    /// No picture is on its way any more: its screen is gone.
    pub(crate) fn forget_loading(&mut self) {
        self.loading = false;
    }
}

/// Loads pictures away from the event loop.
#[derive(Debug, Default)]
pub struct Loader {
    /// Counts changes to the wallpaper file, for [`Source::version`].
    version: u64,
    /// Where loading threads send their pictures, once the first is asked for.
    sender: Option<channel::Sender<Loaded>>,
}

/// A picture loaded for a screen, or why it could not be.
#[derive(Debug)]
pub struct Loaded {
    output: String,
    source: Source,
    result: Result<MemoryRenderBuffer, String>,
}

/// How long a new picture takes to fade in over the one it replaces.
const CROSSFADE: f64 = 0.8;

/// What to draw for the wallpaper: the picture, and the one it replaced
/// over it with how much of that still shows.
pub struct Drawn {
    pub buffer: MemoryRenderBuffer,
    pub previous: Option<(MemoryRenderBuffer, f32)>,
}

/// Parses `wallpaper_interval`: a whole number of seconds, minutes, hours or
/// days (`90s`, `30m`, `2h`, `1d`), or empty for once per session.
pub fn parse_interval(text: &str) -> Result<Option<Duration>, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    let error = || format!("wallpaper_interval {text:?} is not a time such as \"90s\", \"30m\", \"2h\" or \"1d\"");
    let unit = text.chars().last().ok_or_else(error)?;
    let seconds = match unit {
        's' => 1,
        'm' => 60,
        'h' => 60 * 60,
        'd' => 24 * 60 * 60,
        _ => return Err(error()),
    };
    let count: u64 = text[..text.len() - 1].trim().parse().map_err(|_| error())?;
    if count == 0 {
        return Err(error());
    }
    Ok(Some(Duration::from_secs(count * seconds)))
}

/// The pictures in a wallpaper folder, by name. Hidden files and
/// subfolders are left out.
pub fn pictures(folder: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(folder) else { return Vec::new() };
    let mut found: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            let hidden = path.file_name().and_then(|name| name.to_str()).is_none_or(|name| name.starts_with('.'));
            let picture = path.extension().and_then(|extension| extension.to_str()).is_some_and(|extension| {
                matches!(extension.to_ascii_lowercase().as_str(), "png" | "jpg" | "jpeg" | "webp")
            });
            !hidden && picture && path.is_file()
        })
        .collect();
    found.sort();
    found
}

/// One of `pictures` other than `current`, by `random`; `current` only
/// when it is the only one.
fn pick(pictures: &[PathBuf], current: Option<&Path>, random: u64) -> Option<PathBuf> {
    let others: Vec<&PathBuf> = pictures.iter().filter(|path| Some(path.as_path()) != current).collect();
    if others.is_empty() {
        return pictures.first().cloned();
    }
    Some(others[(random % others.len() as u64) as usize].clone())
}

fn random() -> u64 {
    getrandom::u64().unwrap_or_else(|_| {
        SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|since| since.as_nanos() as u64).unwrap_or(0)
    })
}

/// The picture shown from a wallpaper folder, the same on every screen.
#[derive(Debug, Default)]
pub struct Rotation {
    /// The folder it was picked from.
    folder: Option<PathBuf>,
    current: Option<PathBuf>,
    picked: Option<Instant>,
}

impl Rotation {
    /// A first pick when `wallpaper` is a folder.
    pub fn new(wallpaper: Option<&Path>) -> Rotation {
        let mut rotation = Rotation::default();
        rotation.update(wallpaper, None, false);
        rotation
    }

    /// Picks another picture when the folder is new, the picture is gone,
    /// `interval` has passed since the last pick, or `next` asks. Whether
    /// the picture changed.
    fn update(&mut self, wallpaper: Option<&Path>, interval: Option<Duration>, next: bool) -> bool {
        let Some(folder) = wallpaper.filter(|path| path.is_dir()) else {
            let changed = self.current.is_some();
            *self = Rotation::default();
            return changed;
        };
        let same_folder = self.folder.as_deref() == Some(folder);
        let due = interval.zip(self.picked).is_some_and(|(interval, picked)| picked.elapsed() >= interval);
        // An empty folder is looked at again only when asked or due.
        let gone = self.current.as_deref().is_some_and(|path| !path.is_file());
        if same_folder && !next && !due && !gone {
            return false;
        }
        let found = pictures(folder);
        let current = if same_folder { self.current.as_deref() } else { None };
        let picked = pick(&found, current, random());
        if picked.is_none() && (!same_folder || next) {
            tracing::warn!("wallpaper: {} has no PNG, JPEG or WebP pictures", folder.display());
        }
        let changed = picked != self.current;
        *self = Rotation { folder: Some(folder.to_path_buf()), current: picked, picked: Some(Instant::now()) };
        changed
    }
}

/// Expands a leading `~/` to the home directory.
pub fn expand_home(path: &str) -> PathBuf {
    match (path.strip_prefix("~/"), std::env::var_os("HOME")) {
        (Some(rest), Some(home)) => PathBuf::from(home).join(rest),
        _ => PathBuf::from(path),
    }
}

/// Loads and scales `source.path` for its screen size, `source.background` filling any
/// bars (premultiplied RGBA).
fn load(source: &Source) -> Result<MemoryRenderBuffer, String> {
    let (width, height) = source.size;
    let img = image::open(&source.path).map_err(|error| format!("{}: {error}", source.path.display()))?;
    let canvas = compose(&img, source.fit, width, height, source.background);
    Ok(MemoryRenderBuffer::from_slice(
        canvas.as_raw(),
        Fourcc::Abgr8888,
        (width as i32, height as i32),
        1,
        Transform::Normal,
        None,
    ))
}

fn compose(img: &DynamicImage, fit: Scaling, width: u32, height: u32, background: [f32; 4]) -> RgbaImage {
    let (image_width, image_height) = img.dimensions();
    let background_pixel = background.map(|channel| (channel * 255.0).round() as u8);
    let mut canvas = RgbaImage::from_pixel(width, height, image::Rgba(background_pixel));
    let place = |canvas: &mut RgbaImage, part: &RgbaImage| {
        let offset_x = (width as i64 - part.width() as i64) / 2;
        let offset_y = (height as i64 - part.height() as i64) / 2;
        image::imageops::overlay(canvas, part, offset_x, offset_y);
    };
    match fit {
        Scaling::Stretch => canvas = img.resize_exact(width, height, FilterType::Triangle).to_rgba8(),
        Scaling::Fill => canvas = img.resize_to_fill(width, height, FilterType::Triangle).to_rgba8(),
        Scaling::Fit => place(&mut canvas, &img.resize(width, height, FilterType::Triangle).to_rgba8()),
        Scaling::Center => {
            let part = img
                .crop_imm(
                    image_width.saturating_sub(width) / 2,
                    image_height.saturating_sub(height) / 2,
                    image_width.min(width),
                    image_height.min(height),
                )
                .to_rgba8();
            place(&mut canvas, &part);
        }
    }
    // Photos are opaque; premultiplying is a no-op for them, but keeps PNGs
    // with transparency right.
    for pixel in canvas.pixels_mut() {
        let alpha = pixel.0[3] as u32;
        for channel in &mut pixel.0[..3] {
            *channel = ((*channel as u32 * alpha + 127) / 255) as u8;
        }
    }
    canvas
}

/// What tells one version of the file from the next: when it was written
/// and how long it is. Symlinks are followed, so a link that is pointed at
/// another picture counts as a change too.
type Stamp = (SystemTime, u64);

fn stamp(path: &Path) -> Option<Stamp> {
    let metadata = std::fs::metadata(path).ok()?;
    Some((metadata.modified().ok()?, metadata.len()))
}

/// Notices that the wallpaper's file has been replaced or rewritten.
#[derive(Debug, Default)]
struct Watch {
    /// The file on screen, as it was when it was last looked at.
    shown: Option<(PathBuf, Stamp)>,
    /// A change seen on the previous look, which may still be being written.
    pending: Option<Stamp>,
}

impl Watch {
    /// Takes a look at the file; true when the picture should be loaded
    /// again. A change must be seen unchanged on two looks in a row, so a
    /// file is not read while it is still being written. A file that is
    /// missing (a tool may remove it before writing the next) leaves the
    /// picture as it is.
    fn look(&mut self, path: Option<&Path>, stamp: Option<Stamp>) -> bool {
        let Some(path) = path else {
            *self = Watch::default();
            return false;
        };
        let Some(stamp) = stamp else { return false };
        match &self.shown {
            // Another path comes from the theme, which loads it itself.
            Some((shown, _)) if shown != path => {}
            Some((_, shown)) if *shown == stamp => {
                self.pending = None;
                return false;
            }
            Some(_) if self.pending != Some(stamp) => {
                self.pending = Some(stamp);
                return false;
            }
            Some(_) => {
                self.shown = Some((path.to_path_buf(), stamp));
                self.pending = None;
                return true;
            }
            None => {}
        }
        self.shown = Some((path.to_path_buf(), stamp));
        self.pending = None;
        false
    }
}

/// Loads the wallpaper again whenever its file changes, and picks the next
/// picture from a wallpaper folder when it is time.
pub fn watch(handle: &LoopHandle<'static, crate::state::Tileception>) {
    let mut watch = Watch::default();
    let _ = handle.insert_source(Timer::from_duration(Duration::from_secs(1)), move |_, _, state| {
        state.rotate_wallpaper(false);
        let path = state.wallpaper_path();
        if watch.look(path.as_deref(), path.as_deref().and_then(stamp)) {
            tracing::info!("wallpaper file changed");
            state.reload_wallpaper();
        }
        TimeoutAction::ToDuration(Duration::from_secs(1))
    });
}

impl crate::state::Tileception {
    /// The picture to show: the `wallpaper` file, or the one picked from the
    /// `wallpaper` folder.
    pub fn wallpaper_path(&self) -> Option<PathBuf> {
        let configured = self.theme.wallpaper.as_ref()?;
        if self.wallpaper_rotation.folder.as_ref() == Some(configured) {
            self.wallpaper_rotation.current.clone()
        } else {
            Some(configured.clone())
        }
    }

    /// The wallpaper folder, when `wallpaper` is one.
    pub fn wallpaper_rotation_folder(&self) -> Option<&Path> {
        self.wallpaper_rotation.folder.as_deref()
    }

    /// Returns `Due::Every` while a new wallpaper fades in on the current
    /// screen.
    pub(crate) fn wallpaper_due(&self, _now: Instant) -> crate::redraw::Due {
        let fading = self
            .wallpaper
            .picture
            .as_ref()
            .and_then(|picture| picture.previous.as_ref())
            .is_some_and(|(_, since)| since.elapsed().as_secs_f64() < CROSSFADE);
        crate::redraw::Due::every(fading)
    }

    /// Picks another picture from the wallpaper folder when it is due, or
    /// at once with `next`, and shows it on every screen.
    pub fn rotate_wallpaper(&mut self, next: bool) {
        let interval = self.theme.wallpaper_interval;
        if self.wallpaper_rotation.update(self.theme.wallpaper.as_deref(), interval, next) {
            if let Some(path) = self.wallpaper_path() {
                tracing::info!("wallpaper {} from the folder", path.display());
            }
            for output in self.all_outputs() {
                self.with_output(&output, |state| state.wallpaper.failed = None);
            }
            self.publish_greeter_card();
            self.schedule_render();
        }
    }

    /// Reads the file again for every screen. A file that cannot be read
    /// (gone again, or not a picture) leaves the picture that is showing.
    fn reload_wallpaper(&mut self) {
        self.wallpaper_loader.version += 1;
        self.schedule_render();
    }

    /// What the current output's wallpaper is to be made from.
    fn wanted_wallpaper(&self) -> Option<Source> {
        let path = self.wallpaper_path()?;
        let (width, height) = self.output_pixels();
        if width <= 0 || height <= 0 {
            return None;
        }
        Some(Source {
            path,
            fit: self.theme.wallpaper_fit,
            size: (width as u32, height as u32),
            background: self.theme.background.0,
            version: self.wallpaper_loader.version,
        })
    }

    /// The wallpaper scaled for the current output's pixels. One that is
    /// missing or out of date is loaded on a thread; until it arrives, the
    /// picture before it stays when it fits the screen, and nothing shows
    /// otherwise. Another picture at the same size fades in over the one
    /// before.
    pub fn wallpaper_buffer(&mut self) -> Option<Drawn> {
        let wanted = self.wanted_wallpaper()?;
        let shown = &self.wallpaper;
        let current = shown.picture.as_ref().is_some_and(|picture| picture.source == wanted);
        if !current && !shown.loading && shown.failed.as_ref() != Some(&wanted) {
            self.load_wallpaper(wanted.clone());
        }
        let wallpaper = self.wallpaper.picture.as_mut().filter(|picture| picture.source.size == wanted.size)?;
        let previous = match &wallpaper.previous {
            Some((buffer, since)) => {
                let shown = crate::ui::ease_out(since.elapsed().as_secs_f64() / CROSSFADE);
                if shown >= 1.0 {
                    wallpaper.previous = None;
                    None
                } else {
                    Some((buffer.clone(), (1.0 - shown) as f32))
                }
            }
            None => None,
        };
        Some(Drawn { buffer: wallpaper.buffer.clone(), previous })
    }

    /// Starts loading `source` for the current output.
    fn load_wallpaper(&mut self, source: Source) {
        let Some(output) = self.output.as_ref().map(smithay::output::Output::name) else { return };
        let sender = match &self.wallpaper_loader.sender {
            Some(sender) => sender.clone(),
            None => {
                let (sender, receiver) = channel::channel();
                let inserted = self.loop_handle.insert_source(receiver, |event, _, state| {
                    if let channel::Event::Msg(loaded) = event {
                        state.wallpaper_loaded(loaded);
                    }
                });
                if let Err(error) = inserted {
                    tracing::error!("wallpaper: could not listen for pictures: {error}");
                    self.wallpaper.failed = Some(source);
                    return;
                }
                self.wallpaper_loader.sender = Some(sender.clone());
                sender
            }
        };
        let job = source.clone();
        let spawned = std::thread::Builder::new().name("wallpaper".into()).spawn(move || {
            let result = load(&job);
            let _ = sender.send(Loaded { output, source: job, result });
        });
        match spawned {
            Ok(_) => self.wallpaper.loading = true,
            Err(error) => {
                tracing::error!("wallpaper: could not start loading: {error}");
                self.wallpaper.failed = Some(source);
            }
        }
    }

    /// Shows a picture a thread has loaded. When something changed while it
    /// was loading, the next frame asks for the picture wanted now.
    fn wallpaper_loaded(&mut self, Loaded { output, source, result }: Loaded) {
        let Some(output) = self.output_named(&output) else { return };
        self.with_output(&output, |state| {
            let shown = &mut state.wallpaper;
            shown.loading = false;
            match result {
                Ok(buffer) => {
                    tracing::info!("wallpaper {} at {}x{}", source.path.display(), source.size.0, source.size.1);
                    let previous = shown
                        .picture
                        .take()
                        .filter(|old| old.source.size == source.size && old.source.path != source.path)
                        .map(|old| (old.buffer, Instant::now()));
                    shown.picture = Some(Wallpaper { source, buffer, previous });
                    shown.failed = None;
                }
                Err(error) => {
                    tracing::warn!("wallpaper: {error}");
                    shown.failed = Some(source);
                }
            }
        });
        self.schedule_render();
    }

    /// A lock command line with `{wallpaper}` filled in, quoted.
    pub fn expand_wallpaper(&self, line: &str) -> String {
        let wallpaper = self.wallpaper_path().map(|path| path.display().to_string());
        line.replace("{wallpaper}", &shell_quote(wallpaper.as_deref().unwrap_or("")))
    }

    /// The shell command that locks the screen, showing the wallpaper.
    pub fn lock_command(&self) -> String {
        let wallpaper = self.wallpaper_path().map(|path| path.display().to_string());
        if let Some(custom) = &self.config.file.general.lock_command {
            return self.expand_wallpaper(custom);
        }
        let [red, green, blue, _] = self.theme.background.straight_rgba8();
        let [accent_red, accent_green, accent_blue, _] = self.theme.accent.straight_rgba8();
        let mut cmd = format!(
            "swaylock -f -c {red:02x}{green:02x}{blue:02x} --indicator-idle-visible --show-failed-attempts \
             --ring-color {accent_red:02x}{accent_green:02x}{accent_blue:02x} --key-hl-color {accent_red:02x}{accent_green:02x}{accent_blue:02x}"
        );
        if let Some(wallpaper) = wallpaper {
            cmd += &format!(" -i {} -s {}", shell_quote(&wallpaper), self.theme.wallpaper_fit.swaylock());
        }
        cmd
    }
}

/// Quotes a string for `sh`.
fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test setup and assertions should fail immediately on unexpected errors")]
mod tests {
    use super::*;

    #[test]
    fn fits_keep_the_requested_size() {
        let img = DynamicImage::ImageRgba8(RgbaImage::from_pixel(400, 100, image::Rgba([255, 0, 0, 255])));
        for fit in [Scaling::Fill, Scaling::Fit, Scaling::Stretch, Scaling::Center] {
            let canvas = compose(&img, fit, 200, 200, [0.0, 0.0, 0.0, 1.0]);
            assert_eq!(canvas.dimensions(), (200, 200), "{fit:?}");
        }
        // Fit leaves bars above and below a wide image.
        let canvas = compose(&img, Scaling::Fit, 200, 200, [0.0, 0.0, 1.0, 1.0]);
        assert_eq!(canvas.get_pixel(100, 10).0, [0, 0, 255, 255]);
        assert_eq!(canvas.get_pixel(100, 100).0, [255, 0, 0, 255]);
        assert_eq!(expand_home("/a/b"), PathBuf::from("/a/b"));
        assert!(Scaling::parse("zoom").is_err());
    }

    #[test]
    fn a_source_loads_or_names_its_file() {
        let path = std::env::temp_dir().join(format!("tileception-wallpaper-{}.png", std::process::id()));
        RgbaImage::from_pixel(40, 10, image::Rgba([0, 255, 0, 255])).save(&path).unwrap();
        let source = Source { path: path.clone(), fit: Scaling::Fit, size: (20, 20), background: [0.0; 4], version: 0 };
        assert!(load(&source).is_ok());
        std::fs::remove_file(&path).unwrap();
        let missing = load(&source).unwrap_err();
        assert!(missing.contains(&path.display().to_string()), "{missing}");
    }

    #[test]
    fn intervals_read_as_times() {
        assert_eq!(parse_interval(""), Ok(None));
        assert_eq!(parse_interval("90s"), Ok(Some(Duration::from_secs(90))));
        assert_eq!(parse_interval("30m"), Ok(Some(Duration::from_secs(30 * 60))));
        assert_eq!(parse_interval(" 2h "), Ok(Some(Duration::from_secs(2 * 3600))));
        assert_eq!(parse_interval("1d"), Ok(Some(Duration::from_secs(86_400))));
        for wrong in ["30", "0m", "m", "1.5h", "-1m", "1w"] {
            assert!(parse_interval(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn a_folder_gives_one_of_its_pictures() {
        let folder = std::env::temp_dir().join(format!("tileception-wallpapers-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(folder.join("nested.png")).unwrap();
        for name in ["b.JPG", "a.png", "c.webp", ".hidden.png", "notes.txt"] {
            std::fs::write(folder.join(name), b"").unwrap();
        }
        let names: Vec<_> = pictures(&folder).iter().map(|path| path.file_name().unwrap().to_owned()).collect();
        assert_eq!(names, ["a.png", "b.JPG", "c.webp"]);

        let found = pictures(&folder);
        // Never the one showing, while there is another.
        for random in 0..6 {
            assert_ne!(pick(&found, Some(&found[1]), random).as_ref(), Some(&found[1]));
        }
        assert_eq!(pick(&found[..1], Some(&found[0]), 7).as_ref(), Some(&found[0]));
        assert_eq!(pick(&[], None, 7), None);

        let mut rotation = Rotation::new(Some(&folder));
        let first = rotation.current.clone().unwrap();
        assert!(found.contains(&first));
        assert!(!rotation.update(Some(&folder), None, false), "once per session");
        assert!(rotation.update(Some(&folder), None, true), "next asks for another");
        assert_ne!(rotation.current.as_ref(), Some(&first));
        // Due at once: a zero interval has always passed.
        assert!(rotation.update(Some(&folder), Some(Duration::ZERO), false));
        // A file is not a folder; nothing is picked.
        assert!(rotation.update(Some(&found[0]), None, false));
        assert_eq!(rotation.current, None);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_changed_file_is_loaded_again_once_it_settles() {
        let seen = |seconds: u64, length: u64| Some((SystemTime::UNIX_EPOCH + Duration::from_secs(seconds), length));
        let path = Path::new("/pictures/wallpaper.jpg");
        let mut watch = Watch::default();
        // The first look only notes what is on screen.
        assert!(!watch.look(Some(path), seen(1, 100)));
        assert!(!watch.look(Some(path), seen(1, 100)));
        // Still being written: the stamp keeps moving.
        assert!(!watch.look(Some(path), seen(2, 40)));
        assert!(!watch.look(Some(path), seen(3, 90)));
        // Settled: load it, once.
        assert!(watch.look(Some(path), seen(3, 90)));
        assert!(!watch.look(Some(path), seen(3, 90)));
        // Removed for a moment, then written anew.
        assert!(!watch.look(Some(path), None));
        assert!(!watch.look(Some(path), seen(4, 70)));
        assert!(watch.look(Some(path), seen(4, 70)));
        // A change that is undone before it settles is no change.
        assert!(!watch.look(Some(path), seen(5, 10)));
        assert!(!watch.look(Some(path), seen(4, 70)));
        assert!(!watch.look(Some(path), seen(5, 10)));
        assert!(watch.look(Some(path), seen(5, 10)));
        // Another path is the theme's doing; no wallpaper forgets the file.
        let other = Path::new("/pictures/other.jpg");
        assert!(!watch.look(Some(other), seen(9, 1)));
        assert!(!watch.look(Some(other), seen(9, 1)));
        assert!(!watch.look(None, None));
        assert!(!watch.look(Some(other), seen(10, 2)));
    }
}
