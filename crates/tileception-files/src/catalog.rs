//! What can be done with dragged files: the catalog behind the file-action
//! reel that opens beside a drag's card (see `drag_actions.rs`).
//!
//! Actions come in three families, each opened by tapping a modifier during
//! a drag: Shift converts, Ctrl offers tools, Alt offers file actions. The
//! catalog lists every action Tileception means to offer, filtered by what
//! is dragged: the kind of file, and how many. Most run a helper program in
//! the background (see `jobs.rs`). One whose helper is not installed,
//! or that needs an editor Tileception does not have, says so; choosing it
//! does nothing.
//!
//! The reel only talks to an [`ActionProvider`], so another provider (an
//! external converter with its own catalog) can replace [`LocalProvider`]
//! without touching the drag or its drawing. A provider describes outcomes
//! as [`Effect`]s, which the compositor carries out with its own clipboard
//! and launch helpers.

use std::path::{Path, PathBuf};

use crate::{
    jobs::{Caps, Job, Naming, Pages, Recipe, extension},
    media::Cut,
};

/// The three groups of actions, in the order the wheel goes through them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    Convert,
    Tools,
    Actions,
}

impl Family {
    pub const ALL: [Family; 3] = [Family::Convert, Family::Tools, Family::Actions];

    pub fn index(self) -> usize {
        match self {
            Family::Convert => 0,
            Family::Tools => 1,
            Family::Actions => 2,
        }
    }

    /// The name it has in an action such as "convert:webp".
    pub fn name(self) -> &'static str {
        match self {
            Family::Convert => "convert",
            Family::Tools => "tools",
            Family::Actions => "actions",
        }
    }

    pub fn named(name: &str) -> Option<Family> {
        Family::ALL.into_iter().find(|family| family.name() == name)
    }

    pub fn label(self) -> &'static str {
        match self {
            Family::Convert => "Convert",
            Family::Tools => "Tools",
            Family::Actions => "Actions",
        }
    }

    /// The key that opens it, as printed on its cap.
    pub fn key(self) -> &'static str {
        match self {
            Family::Convert => "Shift",
            Family::Tools => "Ctrl",
            Family::Actions => "Alt",
        }
    }
}

/// What sort of file something is, from its name, or a folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Image,
    Audio,
    Video,
    Pdf,
    Document,
    Slides,
    Spreadsheet,
    Subtitles,
    Archive,
    Folder,
    Other,
}

impl Kind {
    fn from_path(path: &Path, is_dir: bool) -> Kind {
        if is_dir {
            return Kind::Folder;
        }
        let name = path.file_name().map(|name| name.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
        if [".tar.gz", ".tar.bz2", ".tar.xz"].iter().any(|ending| name.ends_with(ending)) {
            return Kind::Archive;
        }
        match extension(path).as_str() {
            "jpg" | "jpeg" | "png" | "webp" | "heic" | "heif" | "tif" | "tiff" | "avif" | "bmp" | "gif" | "svg" => {
                Kind::Image
            }
            "mp3" | "m4a" | "wav" | "flac" | "ogg" | "oga" | "opus" | "aif" | "aiff" | "wma" | "aac" => Kind::Audio,
            "mp4" | "m4v" | "mov" | "mkv" | "webm" | "avi" | "wmv" => Kind::Video,
            "pdf" => Kind::Pdf,
            "doc" | "docx" | "odt" | "rtf" | "rtfd" | "txt" | "md" | "markdown" | "html" | "htm" | "epub" | "pages" => {
                Kind::Document
            }
            "ppt" | "pptx" | "odp" | "key" => Kind::Slides,
            "xls" | "xlsx" | "ods" | "csv" | "tsv" | "numbers" => Kind::Spreadsheet,
            "srt" | "vtt" => Kind::Subtitles,
            "zip" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "rar" | "7z" => Kind::Archive,
            _ => Kind::Other,
        }
    }
}

/// The dragged files, in the order the program listed them.
#[derive(Debug, Clone)]
pub struct Selection {
    pub paths: Vec<PathBuf>,
    kinds: Vec<Kind>,
}

impl Selection {
    /// Looks at each path on disk, and at which helper programs are
    /// installed, so the catalog is quick to list; call it off the main thread.
    pub fn new(paths: Vec<PathBuf>) -> Selection {
        Caps::current();
        let kinds = paths.iter().map(|path| Kind::from_path(path, path.is_dir())).collect();
        Selection { paths, kinds }
    }

    pub fn count(&self) -> usize {
        self.paths.len()
    }

    /// The one kind every item shares, if they share one.
    pub fn kind(&self) -> Option<Kind> {
        let first = *self.kinds.first()?;
        self.kinds.iter().all(|kind| *kind == first).then_some(first)
    }

    /// The first item's name, for sentences.
    pub fn name(&self) -> String {
        self.paths.first().map(|path| display_name(path)).unwrap_or_default()
    }

    /// "report.pdf", or "3 files" (folders) for several.
    pub fn subject(&self) -> String {
        match self.count() {
            0 | 1 => self.name(),
            count if self.kind() == Some(Kind::Folder) => format!("{count} folders"),
            count => format!("{count} items"),
        }
    }

    /// The folder a terminal opens in: the first item if it is a folder,
    /// else the folder it is in.
    pub fn folder(&self) -> Option<PathBuf> {
        let first = self.paths.first()?;
        if self.kinds.first() == Some(&Kind::Folder) {
            return Some(first.clone());
        }
        first.parent().map(Path::to_path_buf)
    }

    /// Whether every item has this extension already.
    fn all_have(&self, wanted: &str) -> bool {
        !self.paths.is_empty() && self.paths.iter().all(|path| extension(path) == wanted)
    }
}

fn display_name(path: &Path) -> String {
    path.file_name().map_or_else(|| path.display().to_string(), |name| name.to_string_lossy().into_owned())
}

/// Whether choosing an entry does something.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Ready,
    /// Listed so the catalog is complete, but it cannot run here: a helper
    /// program is missing, or the action is not built. Says which, in a few
    /// words. Choosing it does nothing, and the drop is called off.
    Unavailable(String),
}

/// One action, worked out for the dragged files.
#[derive(Debug, Clone)]
pub struct Entry {
    /// Unique within its family.
    pub key: &'static str,
    pub family: Family,
    pub label: String,
    /// A word or two for the preview line.
    pub short: String,
    /// The output format's badge, for conversions.
    pub tag: Option<&'static str>,
    /// A line icon when there is no badge.
    pub icon: &'static str,
    pub status: Status,
    /// What the result would be called, or what would happen, for this
    /// selection: shown in the reel and the line under it.
    pub outcome: String,
    /// Whether `outcome` names a file or folder that would be made, rather
    /// than saying what happens.
    pub makes: bool,
    /// How the result is made, for actions that run a job.
    recipe: Option<Recipe>,
    /// What the compositor is asked for first, for actions that need it.
    asks: Option<Asks>,
    naming: Naming,
}

impl Entry {
    /// Marks the action as one that cannot run when it is carried out by
    /// the `tileception-files` program and that program is not installed.
    /// What the compositor does by itself, such as copying a path or
    /// opening the picture editor, stays as it is.
    pub fn without_program(&mut self) {
        let by_program = self.recipe.is_some()
            || matches!(self.asks, Some(Asks::Password { .. } | Asks::Device | Asks::Region { .. } | Asks::Range(_)))
            || (self.family == Family::Actions && self.key == "move");
        if by_program && self.status == Status::Ready {
            self.status = Status::Unavailable("Needs the tileception-files package".into());
        }
    }

    /// What happens first, for an action that asks the person for
    /// something before it makes its result.
    pub fn asks_first(&self) -> Option<&'static str> {
        Some(match self.asks? {
            Asks::Editor(_) => "Opens it in the screenshot editor. Save there puts the copy beside the original",
            Asks::Password { protect: true } => "Asks for a new password. The copy is saved beside the original",
            Asks::Password { protect: false } => "Asks for its password. The copy is saved beside the original",
            Asks::Device => "Looks for devices with LocalSend open, then asks which one",
            Asks::Region { redact: false } => {
                "Shows a frame of it to pick the area to keep. The copy is saved beside the original"
            }
            Asks::Region { redact: true } => {
                "Shows a frame of it to box what to hide. The copy is saved beside the original"
            }
            Asks::Range(Cut::Trim) => "Opens a selector for the part to keep. The copy is saved beside the original",
            Asks::Range(Cut::Bleep) => "Opens a selector for the part to bleep. The copy is saved beside the original",
            Asks::Range(Cut::Silence) => {
                "Opens a selector for the part to silence. The copy is saved beside the original"
            }
        })
    }
}

/// What the compositor should do to carry out a chosen action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// Put this text on the clipboard.
    CopyText(String),
    /// Put these files on the clipboard, to paste in a file manager.
    CopyFiles(Vec<PathBuf>),
    /// Open the configured terminal in this folder.
    OpenTerminal(PathBuf),
    /// Show these files in the file manager; without one that answers,
    /// open the folder instead.
    Reveal { uris: Vec<String>, folder: PathBuf },
    /// Ask for a folder, starting in this one, and move the files there.
    MoveTo { files: Vec<PathBuf>, from: Option<PathBuf> },
    /// Run this in the background (see `jobs.rs`).
    Run(Job),
    /// Open this picture in the screenshot picker's editor.
    Edit { file: PathBuf, editing: Editing },
    /// Ask for a password, then protect these PDFs with it or open them
    /// with it for copies without one.
    AskPassword { files: Vec<PathBuf>, protect: bool, label: String },
    /// Look for nearby devices and ask which one gets these files.
    Send { files: Vec<PathBuf> },
    /// Show a frame of this video in the screenshot picker to pick the
    /// area to crop to, or the areas to hide (`redact`), then make the
    /// copy with [`Job::video_region`].
    PickRegion { file: PathBuf, redact: bool },
    /// Ask which part of this clip or recording, then trim it to that
    /// part or cover its sound (see `media.rs`).
    PickRange { file: PathBuf, cut: Cut, label: String },
    /// Keep these files on the shelf, as one item, to drag out later.
    Shelf(Vec<PathBuf>),
    /// Nothing at all: the action is not available.
    Nothing,
}

/// Where the reel gets its actions from.
pub trait ActionProvider {
    /// What fits the selection in a family, in the order to show it.
    fn actions(&self, selection: &Selection, family: Family) -> Vec<Entry>;
    /// What carrying out an entry means. Must not change any file unless
    /// the entry is ready; the drop has been called off by then.
    fn run(&self, selection: &Selection, entry: &Entry) -> Effect;
}

/// The provider the reel uses. Replace this to back the reel with another
/// catalog and runner.
pub fn provider() -> &'static dyn ActionProvider {
    &LocalProvider
}

/// The built-in provider: the catalog, carried out with the helper programs
/// this machine has (see `jobs.rs`). What needs a helper that is not
/// installed, or an editor Tileception does not have, is listed with why.
pub struct LocalProvider;

impl LocalProvider {
    pub fn entries(selection: &Selection, family: Family, caps: &Caps) -> Vec<Entry> {
        if selection.count() == 0 {
            return Vec::new();
        }
        let specs = match family {
            Family::Convert => conversions(selection),
            Family::Tools => tools(selection),
            Family::Actions => actions(selection),
        };
        specs
            .into_iter()
            .filter(|spec| selection.count() >= spec.min_count)
            .map(|spec| spec.entry(selection, family, caps))
            .collect()
    }
}

impl ActionProvider for LocalProvider {
    fn actions(&self, selection: &Selection, family: Family) -> Vec<Entry> {
        LocalProvider::entries(selection, family, &Caps::current())
    }

    fn run(&self, selection: &Selection, entry: &Entry) -> Effect {
        if entry.status != Status::Ready {
            return Effect::Nothing;
        }
        if let Some(recipe) = &entry.recipe {
            return Effect::Run(Job {
                action: format!("{}:{}", entry.family.name(), entry.key),
                recipe: recipe.clone(),
                naming: entry.naming,
                inputs: selection.paths.clone(),
                label: entry.label.clone(),
            });
        }
        match (entry.asks, selection.paths.first()) {
            (Some(Asks::Editor(editing)), Some(file)) => return Effect::Edit { file: file.clone(), editing },
            (Some(Asks::Password { protect }), _) => {
                return Effect::AskPassword { files: selection.paths.clone(), protect, label: entry.label.clone() };
            }
            (Some(Asks::Device), _) => return Effect::Send { files: selection.paths.clone() },
            (Some(Asks::Region { redact }), Some(file)) => return Effect::PickRegion { file: file.clone(), redact },
            (Some(Asks::Range(cut)), Some(file)) => {
                return Effect::PickRange { file: file.clone(), cut, label: entry.label.clone() };
            }
            _ => {}
        }
        if entry.family != Family::Actions {
            return Effect::Nothing;
        }
        match entry.key {
            "path" => {
                let lines: Vec<String> =
                    selection.paths.iter().map(|path| path.to_string_lossy().into_owned()).collect();
                Effect::CopyText(lines.join("\n"))
            }
            "terminal" => selection.folder().map_or(Effect::Nothing, Effect::OpenTerminal),
            "reveal" => match selection.folder() {
                Some(folder) => {
                    Effect::Reveal { uris: selection.paths.iter().map(|path| crate::file_uri(path)).collect(), folder }
                }
                None => Effect::Nothing,
            },
            "copy_files" => Effect::CopyFiles(selection.paths.clone()),
            "shelf" => Effect::Shelf(selection.paths.clone()),
            "move" => Effect::MoveTo {
                files: selection.paths.clone(),
                from: selection.paths.first().and_then(|path| path.parent()).map(Path::to_path_buf),
            },
            _ => Effect::Nothing,
        }
    }
}

/// How an entry is carried out.
enum How {
    /// By the compositor itself (see [`ActionProvider::run`]).
    Builtin,
    Make(Recipe),
    /// By the compositor, which first asks the person for something.
    Ask(Asks),
    /// Not at all, and why.
    Cannot(&'static str),
}

/// What the compositor's picture editor is opened for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Editing {
    Crop,
    Annotate,
    Redact,
}

/// What the compositor asks before an action can run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Asks {
    /// The picture is opened in the screenshot picker, which can crop,
    /// draw and redact.
    Editor(Editing),
    /// A password, in the password prompt.
    Password { protect: bool },
    /// Which nearby device to send to, once they have been looked for.
    Device,
    /// The area of a video to crop to, or the areas to hide, picked on a
    /// frame of it in the screenshot picker.
    Region { redact: bool },
    /// Which part of a clip or a recording, in the range selector.
    Range(Cut),
}

/// The pictures the screenshot picker opens by itself.
const EDITOR_OPENS: [&str; 3] = ["png", "jpg", "webp"];

/// The range selector works on one file.
const ONE_AT_A_TIME: &str = "The selector takes one file at a time";

struct Spec {
    key: &'static str,
    label: &'static str,
    short: &'static str,
    tag: Option<&'static str>,
    icon: &'static str,
    how: How,
    naming: Naming,
    /// Items needed at least, for actions that combine several.
    min_count: usize,
}

impl Spec {
    fn entry(self, selection: &Selection, family: Family, caps: &Caps) -> Entry {
        let several = selection.count() > 1;
        let first = selection.paths.first().map_or(Path::new(""), PathBuf::as_path);
        // One result from everything, or one for each.
        let combines = matches!(
            self.how,
            How::Make(Recipe::Pack(_) | Recipe::ImagesToPdf | Recipe::Collage | Recipe::PdfMerge | Recipe::Join)
        );
        let outcome = match self.naming {
            Naming::Says(text) => text.into(),
            Naming::Format(extension) if combines && several => format!("Archive.{extension}"),
            naming if combines || !several => {
                let name = naming.name(first);
                if matches!(naming, Naming::Folder(_)) { format!("{name}/") } else { name }
            }
            Naming::Format(extension) => format!("{} as .{extension}", selection.subject()),
            Naming::Copy(word, extension) => {
                format!(
                    "{} {word}{}",
                    selection.subject(),
                    extension.map(|extension| format!(" as .{extension}")).unwrap_or_default()
                )
            }
            Naming::Folder(word) => format!("A “{word}” folder for each of {}", selection.subject()),
        };
        let mut asks = None;
        let (status, recipe) = match self.how {
            How::Builtin => (Status::Ready, None),
            How::Cannot(why) => (Status::Unavailable(why.into()), None),
            How::Ask(Asks::Editor(editing)) => {
                asks = Some(Asks::Editor(editing));
                let status = if several {
                    Status::Unavailable("The editor takes one picture at a time".into())
                } else if !EDITOR_OPENS.contains(&extension(first).as_str()) && caps.magick().is_none() {
                    // Other pictures are opened through ImageMagick.
                    Status::Unavailable("Needs ImageMagick to open this format".into())
                } else {
                    Status::Ready
                };
                (status, None)
            }
            How::Ask(Asks::Password { protect }) => {
                asks = Some(Asks::Password { protect });
                let status = if caps.has("qpdf") { Status::Ready } else { Status::Unavailable("Needs qpdf".into()) };
                (status, None)
            }
            How::Ask(Asks::Device) => {
                asks = Some(Asks::Device);
                (Status::Ready, None)
            }
            How::Ask(Asks::Region { redact }) => {
                asks = Some(Asks::Region { redact });
                let status = if several {
                    Status::Unavailable("Takes one video at a time".into())
                } else if !caps.has("ffmpeg") {
                    Status::Unavailable("Needs FFmpeg".into())
                } else {
                    Status::Ready
                };
                (status, None)
            }
            How::Ask(Asks::Range(cut)) => {
                asks = Some(Asks::Range(cut));
                let status = if several {
                    Status::Unavailable(ONE_AT_A_TIME.into())
                } else if !caps.has("ffmpeg") || !caps.has("ffprobe") {
                    Status::Unavailable("Needs FFmpeg".into())
                } else {
                    Status::Ready
                };
                (status, None)
            }
            How::Make(recipe) => {
                let status =
                    recipe.missing(&selection.paths, self.naming, caps).map_or(Status::Ready, Status::Unavailable);
                (status, Some(recipe))
            }
        };
        Entry {
            key: self.key,
            family,
            label: self.label.into(),
            short: self.short.into(),
            tag: self.tag,
            icon: self.icon,
            status,
            outcome,
            makes: !matches!(self.naming, Naming::Says(_)),
            recipe,
            asks,
            naming: self.naming,
        }
    }
}

/// A conversion to another format.
fn convert_to(key: &'static str, label: &'static str, tag: &'static str, naming: Naming, how: How) -> Spec {
    Spec { key, label, short: tag, tag: Some(tag), icon: icon::FILE, how, naming, min_count: 1 }
}

/// A tool or action.
fn tool(
    key: &'static str,
    label: &'static str,
    short: &'static str,
    icon: &'static str,
    naming: Naming,
    how: How,
) -> Spec {
    Spec { key, label, short, tag: None, icon, how, naming, min_count: 1 }
}

fn needs(mut spec: Spec, count: usize) -> Spec {
    spec.min_count = count;
    spec
}

fn magick(args: &'static [&'static str]) -> How {
    How::Make(Recipe::Magick(args))
}

fn ffmpeg(args: &'static [&'static str], encoders: &'static [&'static str]) -> How {
    How::Make(Recipe::Ffmpeg { args, encoders })
}

fn office(filter: &'static str) -> How {
    How::Make(Recipe::Office { filter, infilter: None })
}

const H264: [&str; 12] =
    ["-c:v", "libx264", "-crf", "21", "-preset", "medium", "-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "160k"];
const GIF: [&str; 4] =
    ["-vf", "fps=12,scale=480:-1:flags=lanczos,split[a][b];[a]palettegen[p];[b][p]paletteuse", "-loop", "0"];

/// Shift: other formats for what is dragged, leaving out the one it has.
fn conversions(selection: &Selection) -> Vec<Spec> {
    use Naming::{Copy, Folder, Format};
    let format = |key: &'static str, label: &'static str, tag: &'static str, how: How| {
        convert_to(key, label, tag, Format(key), how)
    };
    let document = |key: &'static str, label: &'static str, tag: &'static str| {
        convert_to(key, label, tag, Format(key), How::Make(Recipe::Document(key)))
    };
    let pdf_text = |key: &'static str, label: &'static str, tag: &'static str| {
        convert_to(key, label, tag, Format(key), How::Make(Recipe::PdfText(key)))
    };
    let pages = |format: &'static str, dpi: u32| How::Make(Recipe::Pages { format, dpi });
    let mut list = match selection.kind() {
        Some(Kind::Image) => vec![
            format("jpg", "JPEG", "JPG", magick(&["-background", "white", "-alpha", "remove", "-quality", "90"])),
            format("png", "PNG", "PNG", magick(&[])),
            format("webp", "WebP", "WEBP", magick(&["-quality", "85"])),
            format("heic", "HEIC", "HEIC", magick(&[])),
            format("avif", "AVIF", "AVIF", magick(&[])),
            format("tiff", "TIFF", "TIFF", magick(&[])),
            format("bmp", "BMP", "BMP", magick(&[])),
            format("gif", "GIF", "GIF", magick(&[])),
            format("pdf", "PDF", "PDF", magick(&[])),
        ],
        Some(Kind::Audio) => vec![
            format("mp3", "MP3", "MP3", ffmpeg(&["-vn", "-c:a", "libmp3lame", "-q:a", "2"], &["libmp3lame"])),
            format("m4a", "M4A (AAC)", "M4A", ffmpeg(&["-vn", "-c:a", "aac", "-b:a", "192k"], &["aac"])),
            format("wav", "WAV", "WAV", ffmpeg(&["-vn"], &[])),
            format("flac", "FLAC", "FLAC", ffmpeg(&["-vn", "-c:a", "flac"], &["flac"])),
            format("ogg", "Ogg Vorbis", "OGG", ffmpeg(&["-vn", "-c:a", "libvorbis", "-q:a", "5"], &["libvorbis"])),
            format("opus", "Opus", "OPUS", ffmpeg(&["-vn", "-c:a", "libopus", "-b:a", "128k"], &["libopus"])),
            format("aiff", "AIFF", "AIFF", ffmpeg(&["-vn"], &[])),
            format("wma", "WMA", "WMA", ffmpeg(&["-vn", "-c:a", "wmav2", "-b:a", "192k"], &["wmav2"])),
        ],
        Some(Kind::Video) => vec![
            format("mp4", "MP4", "MP4", ffmpeg(&H264, &["libx264", "aac"])),
            format("mov", "QuickTime", "MOV", ffmpeg(&H264, &["libx264", "aac"])),
            format("mkv", "Matroska", "MKV", ffmpeg(&H264, &["libx264", "aac"])),
            format(
                "webm",
                "WebM",
                "WEBM",
                ffmpeg(
                    &["-c:v", "libvpx-vp9", "-crf", "32", "-b:v", "0", "-c:a", "libopus"],
                    &["libvpx-vp9", "libopus"],
                ),
            ),
            format(
                "avi",
                "AVI",
                "AVI",
                ffmpeg(&["-c:v", "mpeg4", "-q:v", "4", "-c:a", "libmp3lame", "-q:a", "3"], &["mpeg4", "libmp3lame"]),
            ),
            format("wmv", "WMV", "WMV", ffmpeg(&["-c:v", "wmv2", "-q:v", "4", "-c:a", "wmav2"], &["wmv2", "wmav2"])),
            format("gif", "Animated GIF", "GIF", ffmpeg(&GIF, &["gif"])),
            format(
                "mp3",
                "MP3 audio only",
                "MP3",
                ffmpeg(&["-vn", "-map", "0:a:0", "-c:a", "libmp3lame", "-q:a", "2"], &["libmp3lame"]),
            ),
            format(
                "m4a",
                "M4A audio only",
                "M4A",
                ffmpeg(&["-vn", "-map", "0:a:0", "-c:a", "aac", "-b:a", "192k"], &["aac"]),
            ),
        ],
        Some(Kind::Pdf) => vec![
            convert_to("jpg", "Pages as JPEG, 300 DPI", "JPG", Folder("pages"), pages("jpeg", 300)),
            convert_to("png", "Pages as PNG, 300 DPI", "PNG", Folder("pages"), pages("png", 300)),
            format(
                "pptx",
                "Slides, one per page",
                "PPTX",
                How::Make(Recipe::Office {
                    filter: "pptx:Impress MS PowerPoint 2007 XML",
                    infilter: Some("impress_pdf_import"),
                }),
            ),
            pdf_text("txt", "Plain text", "TXT"),
            pdf_text("md", "Markdown", "MD"),
            pdf_text("rtf", "Rich text", "RTF"),
            pdf_text("html", "Web page", "HTML"),
            pdf_text("docx", "Word document", "DOCX"),
            pdf_text("odt", "OpenDocument text", "ODT"),
            format("xlsx", "Spreadsheet of its tables", "XLSX", How::Make(Recipe::PdfTables("xlsx"))),
            format("csv", "Its tables as CSV", "CSV", How::Make(Recipe::PdfTables("csv"))),
            pdf_text("epub", "E-book", "EPUB"),
        ],
        Some(Kind::Document) => vec![
            document("pdf", "PDF", "PDF"),
            document("docx", "Word document", "DOCX"),
            document("odt", "OpenDocument text", "ODT"),
            document("rtf", "Rich text", "RTF"),
            document("txt", "Plain text", "TXT"),
            document("md", "Markdown", "MD"),
            document("html", "Web page", "HTML"),
            document("epub", "E-book", "EPUB"),
            convert_to("png", "Pages as PNG", "PNG", Folder("pages"), pages("png", 150)),
            format("doc", "Word 97-2003 document", "DOC", office("doc:MS Word 97")),
        ],
        Some(Kind::Slides) => vec![
            format("pdf", "PDF", "PDF", office("pdf:impress_pdf_Export")),
            format("pptx", "PowerPoint", "PPTX", office("pptx:Impress MS PowerPoint 2007 XML")),
            format("odp", "OpenDocument slides", "ODP", office("odp:impress8")),
            convert_to("jpg", "Slides as JPEG", "JPG", Folder("slides"), pages("jpeg", 150)),
            convert_to("png", "Slides as PNG", "PNG", Folder("slides"), pages("png", 150)),
            format("ppt", "PowerPoint 97-2003", "PPT", office("ppt:MS PowerPoint 97")),
        ],
        Some(Kind::Spreadsheet) => vec![
            format("xlsx", "Excel workbook", "XLSX", office("xlsx:Calc MS Excel 2007 XML")),
            format("ods", "OpenDocument spreadsheet", "ODS", office("ods:calc8")),
            format(
                "csv",
                "Comma-separated values",
                "CSV",
                office("csv:Text - txt - csv (StarCalc):44,34,76,1,,0,false,true"),
            ),
            format("tsv", "Tab-separated values", "TSV", How::Make(Recipe::Sheet("tsv"))),
            format("md", "Markdown table", "MD", How::Make(Recipe::Sheet("md"))),
            format("html", "Web page", "HTML", office("html:HTML (StarCalc)")),
            format("json", "JSON", "JSON", How::Make(Recipe::Sheet("json"))),
            format("pdf", "PDF", "PDF", office("pdf:calc_pdf_Export")),
            format("xls", "Excel 97-2003 workbook", "XLS", office("xls:MS Excel 97")),
        ],
        Some(Kind::Subtitles) => vec![
            format("srt", "SubRip", "SRT", ffmpeg(&[], &[])),
            format("vtt", "WebVTT", "VTT", ffmpeg(&[], &[])),
            format("txt", "Plain text, without timings", "TXT", How::Make(Recipe::SubtitleText)),
        ],
        Some(Kind::Archive) => vec![
            convert_to("unpack", "Unpack into a folder", "DIR", Folder("unpacked"), How::Make(Recipe::Unpack)),
            convert_to("zip", "Repack as ZIP", "ZIP", Copy("repacked", Some("zip")), How::Make(Recipe::Repack("zip"))),
            convert_to("tar", "Repack as TAR", "TAR", Copy("repacked", Some("tar")), How::Make(Recipe::Repack("tar"))),
            convert_to(
                "gz",
                "Repack as TAR.GZ",
                "GZ",
                Copy("repacked", Some("tar.gz")),
                How::Make(Recipe::Repack("tar.gz")),
            ),
            convert_to(
                "bz2",
                "Repack as TAR.BZ2",
                "BZ2",
                Copy("repacked", Some("tar.bz2")),
                How::Make(Recipe::Repack("tar.bz2")),
            ),
            convert_to(
                "xz",
                "Repack as TAR.XZ",
                "XZ",
                Copy("repacked", Some("tar.xz")),
                How::Make(Recipe::Repack("tar.xz")),
            ),
        ],
        Some(Kind::Folder | Kind::Other) | None => Vec::new(),
    };
    // A format the files already have is no conversion.
    list.retain(|spec| !(matches!(spec.naming, Format(_)) && selection.all_have(spec.key)));
    if selection.kind() != Some(Kind::Archive) {
        let pack = |kind: &'static str| How::Make(Recipe::Pack(kind));
        list.extend([
            convert_to("zip", "Package as ZIP", "ZIP", Format("zip"), pack("zip")),
            convert_to("tar", "Package as TAR", "TAR", Format("tar"), pack("tar")),
            convert_to("gz", "Package as TAR.GZ", "GZ", Format("tar.gz"), pack("tar.gz")),
            convert_to("bz2", "Package as TAR.BZ2", "BZ2", Format("tar.bz2"), pack("tar.bz2")),
            convert_to("xz", "Package as TAR.XZ", "XZ", Format("tar.xz"), pack("tar.xz")),
        ]);
    }
    list
}

/// Ctrl: tools for the kind of file. A tool that would need a setting comes
/// as a few rows, one per choice.
fn tools(selection: &Selection) -> Vec<Spec> {
    use Naming::{Copy, Folder};
    let metadata =
        || tool("strip", "Remove metadata", "No metadata", icon::CLEAN, Copy("clean", None), How::Make(Recipe::Strip));

    let mut list = match selection.kind() {
        Some(Kind::Image) => vec![
            tool(
                "resize_half",
                "Resize to half",
                "Half size",
                icon::RESIZE,
                Copy("half", None),
                magick(&["-resize", "50%"]),
            ),
            tool(
                "resize_quarter",
                "Resize to a quarter",
                "Quarter size",
                icon::RESIZE,
                Copy("quarter", None),
                magick(&["-resize", "25%"]),
            ),
            tool(
                "resize_hd",
                "Resize to fit 1920 pixels",
                "1920 px",
                icon::RESIZE,
                Copy("1920", None),
                magick(&["-resize", "1920x1920>"]),
            ),
            tool(
                "compress",
                "Compress, smaller",
                "Compress",
                icon::COMPRESS,
                Copy("compressed", None),
                magick(&["-strip", "-quality", "80"]),
            ),
            tool(
                "compress_more",
                "Compress, smallest",
                "Smallest",
                icon::COMPRESS,
                Copy("small", None),
                magick(&["-strip", "-quality", "60"]),
            ),
            tool(
                "rotate_right",
                "Rotate right",
                "Rotate",
                icon::ROTATE,
                Copy("rotated", None),
                magick(&["-rotate", "90"]),
            ),
            tool(
                "rotate_left",
                "Rotate left",
                "Rotate left",
                icon::ROTATE,
                Copy("rotated", None),
                magick(&["-rotate", "-90"]),
            ),
            tool(
                "rotate_half",
                "Rotate upside down",
                "Upside down",
                icon::ROTATE,
                Copy("rotated", None),
                magick(&["-rotate", "180"]),
            ),
            tool("flip", "Mirror left to right", "Mirror", icon::FLIP, Copy("mirrored", None), magick(&["-flop"])),
            tool("flip_down", "Mirror top to bottom", "Flip", icon::FLIP, Copy("flipped", None), magick(&["-flip"])),
            tool("gray", "Black and white", "B&W", icon::GRAY, Copy("bw", None), magick(&["-colorspace", "Gray"])),
            tool("brighter", "Brighter", "Brighter", icon::GRAY, Copy("brighter", None), magick(&["-modulate", "118"])),
            tool("darker", "Darker", "Darker", icon::GRAY, Copy("darker", None), magick(&["-modulate", "85"])),
            tool(
                "contrast",
                "More contrast",
                "Contrast",
                icon::GRAY,
                Copy("contrast", None),
                magick(&["-sigmoidal-contrast", "4x50%"]),
            ),
            tool(
                "auto_levels",
                "Fix light automatically",
                "Auto",
                icon::GRAY,
                Copy("levelled", None),
                magick(&["-normalize"]),
            ),
            tool("vivid", "More colour", "Vivid", icon::GRAY, Copy("vivid", None), magick(&["-modulate", "100,135"])),
            tool("muted", "Less colour", "Muted", icon::GRAY, Copy("muted", None), magick(&["-modulate", "100,70"])),
            tool("crop", "Crop", "Crop", icon::CROP, Copy("edited", None), How::Ask(Asks::Editor(Editing::Crop))),
            tool(
                "annotate",
                "Annotate",
                "Annotate",
                icon::TEXT,
                Copy("edited", None),
                How::Ask(Asks::Editor(Editing::Annotate)),
            ),
            tool(
                "background",
                "Add a white background",
                "Background",
                icon::IMAGE,
                Copy("framed", None),
                magick(&["-background", "white", "-alpha", "remove", "-bordercolor", "white", "-border", "6%"]),
            ),
            tool(
                "cutout",
                "Remove background",
                "Cut out",
                icon::CUTOUT,
                Copy("cutout", Some("png")),
                How::Make(Recipe::Cutout),
            ),
            tool(
                "redact",
                "Redact parts",
                "Redact",
                icon::REDACT,
                Copy("edited", None),
                How::Ask(Asks::Editor(Editing::Redact)),
            ),
            tool("ocr", "Text from picture", "Text", icon::TEXT, Copy("text", Some("txt")), How::Make(Recipe::Ocr)),
            needs(
                tool(
                    "combine",
                    "Combine into one PDF",
                    "One PDF",
                    icon::MERGE,
                    Copy("combined", Some("pdf")),
                    How::Make(Recipe::ImagesToPdf),
                ),
                2,
            ),
            needs(
                tool(
                    "collage",
                    "Make a collage",
                    "Collage",
                    icon::IMAGE,
                    Copy("collage", Some("jpg")),
                    How::Make(Recipe::Collage),
                ),
                2,
            ),
        ],
        Some(Kind::Pdf) => {
            let compress = |setting: &'static str| How::Make(Recipe::PdfCompress(setting));
            let rotate = |angle: &'static str| How::Make(Recipe::PdfRotate(angle));
            let pages = |which| How::Make(Recipe::PdfPages(which));
            vec![
                tool(
                    "compress",
                    "Compress, smaller",
                    "Compress",
                    icon::COMPRESS,
                    Copy("compressed", None),
                    compress("/ebook"),
                ),
                tool(
                    "compress_more",
                    "Compress, smallest",
                    "Smallest",
                    icon::COMPRESS,
                    Copy("small", None),
                    compress("/screen"),
                ),
                tool(
                    "compress_lossless",
                    "Compress without losing quality",
                    "Lossless",
                    icon::COMPRESS,
                    Copy("packed", None),
                    compress("lossless"),
                ),
                needs(
                    tool(
                        "merge",
                        "Merge into one PDF",
                        "Merge",
                        icon::MERGE,
                        Copy("merged", None),
                        How::Make(Recipe::PdfMerge),
                    ),
                    2,
                ),
                tool("split", "Split into pages", "Split", icon::SPLIT, Folder("pages"), How::Make(Recipe::PdfSplit)),
                tool(
                    "drop_first",
                    "Remove the first page",
                    "No first page",
                    icon::SPLIT,
                    Copy("without first page", None),
                    pages(Pages::DropFirst),
                ),
                tool(
                    "drop_last",
                    "Remove the last page",
                    "No last page",
                    icon::SPLIT,
                    Copy("without last page", None),
                    pages(Pages::DropLast),
                ),
                tool(
                    "reverse",
                    "Reverse the page order",
                    "Reverse",
                    icon::SPLIT,
                    Copy("reversed", None),
                    pages(Pages::Reverse),
                ),
                tool("odd", "Keep odd pages", "Odd pages", icon::SPLIT, Copy("odd pages", None), pages(Pages::Odd)),
                tool(
                    "even",
                    "Keep even pages",
                    "Even pages",
                    icon::SPLIT,
                    Copy("even pages", None),
                    pages(Pages::Even),
                ),
                tool(
                    "rotate_right",
                    "Rotate pages right",
                    "Rotate",
                    icon::ROTATE,
                    Copy("rotated", None),
                    rotate("+90"),
                ),
                tool(
                    "rotate_left",
                    "Rotate pages left",
                    "Rotate left",
                    icon::ROTATE,
                    Copy("rotated", None),
                    rotate("-90"),
                ),
                tool(
                    "rotate_half",
                    "Rotate pages upside down",
                    "Upside down",
                    icon::ROTATE,
                    Copy("rotated", None),
                    rotate("+180"),
                ),
                tool(
                    "extract",
                    "Extract text",
                    "Extract text",
                    icon::TEXT,
                    Copy("text", Some("txt")),
                    How::Make(Recipe::PdfText("txt")),
                ),
                tool(
                    "ocr",
                    "Make searchable",
                    "Searchable",
                    icon::TEXT,
                    Copy("searchable", None),
                    How::Make(Recipe::PdfSearchable),
                ),
                tool(
                    "password",
                    "Protect with a password",
                    "Password",
                    icon::LOCK,
                    Copy("protected", None),
                    How::Ask(Asks::Password { protect: true }),
                ),
                tool(
                    "unlock",
                    "Remove the password",
                    "Unlock",
                    icon::UNLOCK,
                    Copy("unlocked", None),
                    How::Ask(Asks::Password { protect: false }),
                ),
            ]
        }
        Some(Kind::Video) => vec![
            tool(
                "compress",
                "Compress to 720p",
                "720p",
                icon::COMPRESS,
                Copy("720p", Some("mp4")),
                ffmpeg(
                    &[
                        "-vf",
                        "scale=-2:'min(720,ih)'",
                        "-c:v",
                        "libx264",
                        "-crf",
                        "26",
                        "-preset",
                        "medium",
                        "-pix_fmt",
                        "yuv420p",
                        "-c:a",
                        "aac",
                        "-b:a",
                        "128k",
                    ],
                    &["libx264", "aac"],
                ),
            ),
            tool(
                "compress_more",
                "Compress to 480p",
                "480p",
                icon::COMPRESS,
                Copy("480p", Some("mp4")),
                ffmpeg(
                    &[
                        "-vf",
                        "scale=-2:'min(480,ih)'",
                        "-c:v",
                        "libx264",
                        "-crf",
                        "28",
                        "-preset",
                        "medium",
                        "-pix_fmt",
                        "yuv420p",
                        "-c:a",
                        "aac",
                        "-b:a",
                        "96k",
                    ],
                    &["libx264", "aac"],
                ),
            ),
            tool("trim", "Trim", "Trim", icon::TRIM, Copy("trimmed", None), How::Ask(Asks::Range(Cut::Trim))),
            tool(
                "video_crop",
                "Crop",
                "Crop",
                icon::CROP,
                Copy("cropped", None),
                How::Ask(Asks::Region { redact: false }),
            ),
            tool(
                "speed_double",
                "Play twice as fast",
                "2× speed",
                icon::SPEED,
                Copy("fast", None),
                ffmpeg(&["-vf", "setpts=PTS/2", "-af", "atempo=2"], &[]),
            ),
            tool(
                "speed_half",
                "Play at half speed",
                "½ speed",
                icon::SPEED,
                Copy("slow", None),
                ffmpeg(&["-vf", "setpts=2*PTS", "-af", "atempo=0.5"], &[]),
            ),
            needs(
                tool("join", "Join clips", "Join", icon::MERGE, Copy("joined", Some("mp4")), How::Make(Recipe::Join)),
                2,
            ),
            tool(
                "split",
                "Split into one-minute parts",
                "1 min parts",
                icon::SPLIT,
                Folder("parts"),
                How::Make(Recipe::Segments(60)),
            ),
            tool(
                "split_long",
                "Split into ten-minute parts",
                "10 min parts",
                icon::SPLIT,
                Folder("parts"),
                How::Make(Recipe::Segments(600)),
            ),
            tool(
                "mute",
                "Remove sound",
                "Mute",
                icon::MUTE,
                Copy("muted", None),
                ffmpeg(&["-map", "0:v", "-c", "copy", "-an"], &[]),
            ),
            tool(
                "audio",
                "Extract audio",
                "Audio",
                icon::AUDIO,
                Copy("audio", Some("m4a")),
                ffmpeg(&["-vn", "-map", "0:a:0", "-c:a", "aac", "-b:a", "192k"], &["aac"]),
            ),
            tool(
                "frame",
                "Save a still frame",
                "Frame",
                icon::IMAGE,
                Copy("frame", Some("jpg")),
                ffmpeg(&["-vf", "thumbnail", "-frames:v", "1", "-q:v", "2"], &[]),
            ),
            tool(
                "rotate_right",
                "Rotate right",
                "Rotate",
                icon::ROTATE,
                Copy("rotated", None),
                ffmpeg(&["-vf", "transpose=1", "-c:a", "copy"], &[]),
            ),
            tool(
                "rotate_left",
                "Rotate left",
                "Rotate left",
                icon::ROTATE,
                Copy("rotated", None),
                ffmpeg(&["-vf", "transpose=2", "-c:a", "copy"], &[]),
            ),
            tool(
                "video_redact",
                "Redact",
                "Redact",
                icon::REDACT,
                Copy("redacted", None),
                How::Ask(Asks::Region { redact: true }),
            ),
        ],
        Some(Kind::Audio) => vec![
            tool(
                "compress",
                "Compress to AAC",
                "Compress",
                icon::COMPRESS,
                Copy("compressed", Some("m4a")),
                ffmpeg(&["-vn", "-c:a", "aac", "-b:a", "128k"], &["aac"]),
            ),
            tool("trim", "Trim", "Trim", icon::TRIM, Copy("trimmed", None), How::Ask(Asks::Range(Cut::Trim))),
            tool(
                "trim_silence",
                "Trim silence at the ends",
                "No silence",
                icon::TRIM,
                Copy("trimmed", None),
                ffmpeg(
                    &[
                        "-vn",
                        "-af",
                        "silenceremove=start_periods=1:start_silence=0.1:start_threshold=-50dB,areverse,\
                         silenceremove=start_periods=1:start_silence=0.1:start_threshold=-50dB,areverse",
                    ],
                    &[],
                ),
            ),
            tool(
                "normalize",
                "Normalize loudness",
                "Loudness",
                icon::AUDIO,
                Copy("normalized", None),
                ffmpeg(&["-vn", "-af", "loudnorm=I=-16:TP=-1.5:LRA=11"], &[]),
            ),
            tool("mono", "Make mono", "Mono", icon::AUDIO, Copy("mono", None), ffmpeg(&["-vn", "-ac", "1"], &[])),
            tool(
                "stereo",
                "Make stereo",
                "Stereo",
                icon::AUDIO,
                Copy("stereo", None),
                ffmpeg(&["-vn", "-ac", "2"], &[]),
            ),
            tool(
                "visualize",
                "Make a visualizer video",
                "Visualizer",
                icon::IMAGE,
                Copy("visualizer", Some("mp4")),
                ffmpeg(
                    &[
                        "-filter_complex",
                        "[0:a]showwaves=s=1280x720:mode=cline:colors=white,format=yuv420p[v]",
                        "-map",
                        "[v]",
                        "-map",
                        "0:a",
                        "-c:v",
                        "libx264",
                        "-c:a",
                        "aac",
                        "-shortest",
                    ],
                    &["libx264", "aac"],
                ),
            ),
            tool(
                "bleep",
                "Bleep a part",
                "Bleep",
                icon::MUTE,
                Copy("bleeped", None),
                How::Ask(Asks::Range(Cut::Bleep)),
            ),
            tool(
                "silence",
                "Silence a part",
                "Silence",
                icon::MUTE,
                Copy("silenced", None),
                How::Ask(Asks::Range(Cut::Silence)),
            ),
        ],
        _ => Vec::new(),
    };
    if matches!(selection.kind(), Some(Kind::Image | Kind::Pdf | Kind::Video | Kind::Audio)) {
        list.push(metadata());
    }
    list
}

/// Alt: things to do with the files themselves.
fn actions(selection: &Selection) -> Vec<Spec> {
    use Naming::Says;
    let several = selection.count() > 1;
    let ready = |key, label, short, icon, says| tool(key, label, short, icon, Says(says), How::Builtin);
    vec![
        if several {
            ready("path", "Copy paths", "Paths", icon::PATH, "One path per line on the clipboard")
        } else {
            ready("path", "Copy path", "Path", icon::PATH, "The full path on the clipboard")
        },
        ready("reveal", "Show in file manager", "Show", icon::REVEAL, "Opens the folder with it selected"),
        ready("terminal", "Open a terminal here", "Terminal", icon::TERMINAL, "Starts in the folder it is in"),
        ready("copy_files", "Copy to the clipboard", "Copy", icon::COPY, "Paste the files in a file manager"),
        ready("move", "Move to a folder", "Move", icon::MOVE, "Asks where to"),
        tool(
            "send",
            "Send to a nearby device",
            "Send",
            icon::SEND,
            Says("To a device with LocalSend open"),
            How::Ask(Asks::Device),
        ),
        ready("shelf", "Keep on a shelf", "Shelf", icon::SHELF, "At the right edge, to drag out again later"),
        tool(
            "trash",
            "Move to Trash",
            "Trash",
            icon::TRASH,
            Says("Can be restored from the Trash"),
            How::Make(Recipe::Trash),
        ),
    ]
}

/// Line icons for the reel, drawn like `ui::glyph`.
pub mod icon {
    pub const FILE: &str = r#"<path d="M14 3H6.5A1.5 1.5 0 0 0 5 4.5v15A1.5 1.5 0 0 0 6.5 21h11a1.5 1.5 0 0 0 1.5-1.5V8z"/><path d="M14 3v5h5"/>"#;
    pub const COPY: &str = r#"<rect x="9" y="9" width="12" height="12" rx="2"/><path d="M5 15H4.5A1.5 1.5 0 0 1 3 13.5v-9A1.5 1.5 0 0 1 4.5 3h9A1.5 1.5 0 0 1 15 4.5V5"/>"#;
    pub const TERMINAL: &str = r#"<path d="M5 8l4 4-4 4M12 17h7"/><rect x="2" y="3" width="20" height="18" rx="2"/>"#;
    pub const LOCK: &str = r#"<rect x="5" y="11" width="14" height="10" rx="2"/><path d="M8 11V7a4 4 0 0 1 8 0v4"/>"#;
    pub const TRASH: &str = r#"<path d="M4 7h16M10 11v6M14 11v6M6 7l1 13h10l1-13M9 7V4h6v3"/>"#;
    pub const COMPRESS: &str = r#"<path d="M4 14h6v6M20 10h-6V4M14 10l7-7M3 21l7-7"/>"#;
    pub const RESIZE: &str = r#"<path d="M4 14v6h6M20 10V4h-6M4 20l7-7M20 4l-7 7"/>"#;
    pub const ROTATE: &str = r#"<path d="M20 11a8 8 0 1 0-2.3 5.7M20 4v7h-7"/>"#;
    pub const FLIP: &str = r#"<path d="M12 3v18M8 7l-5 5 5 5zM16 7l5 5-5 5z"/>"#;
    pub const GRAY: &str = r#"<path d="M12 3a9 9 0 1 0 0 18zM12 3a9 9 0 0 1 0 18"/>"#;
    pub const CUTOUT: &str = r#"<path d="M12 12a4 4 0 1 0 0-8 4 4 0 0 0 0 8zM4 21c1-4 4-6 8-6s7 2 8 6"/>"#;
    pub const TEXT: &str = r#"<path d="M4 6h16M4 12h10M4 18h13"/>"#;
    pub const CLEAN: &str = r#"<path d="M12 21s-7-6-7-11a7 7 0 0 1 14 0c0 5-7 11-7 11zM9 10h6"/>"#;
    pub const CROP: &str = r#"<path d="M6 2v16h16M2 6h16v16"/>"#;
    pub const MERGE: &str = r#"<path d="M8 4h10v13M4 8h10v12H4z"/>"#;
    pub const SPLIT: &str = r#"<path d="M4 4h7v16H4zM13 4h7v16h-7z"/>"#;
    pub const UNLOCK: &str = r#"<path d="M6 11h12v9H6zM8 11V8a4 4 0 0 1 7.5-2"/>"#;
    pub const AUDIO: &str =
        r#"<path d="M9 18V5l11-2v13M9 18a3 3 0 1 1-6 0 3 3 0 0 1 6 0zM20 16a3 3 0 1 1-6 0 3 3 0 0 1 6 0z"/>"#;
    pub const MUTE: &str = r#"<path d="M11 5 6 9H3v6h3l5 4zM22 9l-6 6M16 9l6 6"/>"#;
    pub const IMAGE: &str = r#"<path d="M3 5h18v14H3zM3 16l5-5 4 4 3-3 6 6"/>"#;
    pub const TRIM: &str = r#"<path d="M6 9a3 3 0 1 0 0-6 3 3 0 0 0 0 6zM6 21a3 3 0 1 0 0-6 3 3 0 0 0 0 6zM8.5 7.5 20 18M8.5 16.5 20 6"/>"#;
    pub const SPEED: &str = r#"<path d="M4 18a8 8 0 1 1 16 0M12 18l4-6"/>"#;
    pub const REDACT: &str = r#"<path d="M3 5h18v14H3z"/><path d="M7 10h10v4H7z"/>"#;
    pub const SEND: &str = r#"<path d="M3 11 21 3l-8 18-2-8z"/>"#;
    pub const MOVE: &str = r#"<path d="M3 6h6l2 2h10v11H3zM10 14h7M14 11l3 3-3 3"/>"#;
    pub const PATH: &str = r#"<path d="M10 14a4 4 0 0 0 5.7 0l3-3a4 4 0 0 0-5.7-5.7l-1 1M14 10a4 4 0 0 0-5.7 0l-3 3a4 4 0 0 0 5.7 5.7l1-1"/>"#;
    pub const REVEAL: &str =
        r#"<path d="M2 12s4-7 10-7 10 7 10 7-4 7-10 7S2 12 2 12zM12 15a3 3 0 1 0 0-6 3 3 0 0 0 0 6z"/>"#;
    pub const SHELF: &str = r#"<path d="M3 17h18M6 17V9h5v8M13 17V5h5v12"/>"#;
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "tests unwrap their setup")]
mod tests {
    use std::process::Command;

    use super::*;
    use crate::jobs::{Outcome, start};

    fn selection(paths: &[&str]) -> Selection {
        Selection::new(paths.iter().map(PathBuf::from).collect())
    }

    fn keys(entries: &[Entry]) -> Vec<&'static str> {
        entries.iter().map(|entry| entry.key).collect()
    }

    #[test]
    fn the_catalog_fits_what_is_dragged() {
        let caps = Caps::everything();
        let photo = selection(&["/p/photo.jpeg"]);
        let convert = LocalProvider::entries(&photo, Family::Convert, &caps);
        // No conversion to the format it has; packaging comes last.
        assert!(!keys(&convert).contains(&"jpg"));
        assert!(keys(&convert).starts_with(&["png", "webp"]));
        assert!(keys(&convert).ends_with(&["zip", "tar", "gz", "bz2", "xz"]));
        let tools = LocalProvider::entries(&photo, Family::Tools, &caps);
        // Tools that combine files need more than one.
        assert!(!keys(&tools).contains(&"combine"));
        let photos = selection(&["/p/one.png", "/p/two.png"]);
        assert!(keys(&LocalProvider::entries(&photos, Family::Tools, &caps)).contains(&"combine"));
        // Mixed kinds share only packaging and the file actions.
        let mixed = selection(&["/p/one.png", "/d/report.pdf"]);
        assert_eq!(keys(&LocalProvider::entries(&mixed, Family::Convert, &caps)), ["zip", "tar", "gz", "bz2", "xz"]);
        assert!(LocalProvider::entries(&mixed, Family::Tools, &caps).is_empty());
        assert_eq!(LocalProvider::entries(&mixed, Family::Actions, &caps).len(), 8);
    }

    #[test]
    fn keys_are_unique_within_a_family() {
        let caps = Caps::everything();
        let samples = [
            "/s/a.png",
            "/s/a.mp3",
            "/s/a.mp4",
            "/s/a.pdf",
            "/s/a.docx",
            "/s/a.pptx",
            "/s/a.xlsx",
            "/s/a.srt",
            "/s/a.zip",
            "/s/a.bin",
        ];
        for sample in samples {
            let files = selection(&[sample, sample]);
            for family in Family::ALL {
                let entries = LocalProvider::entries(&files, family, &caps);
                let mut seen = std::collections::HashSet::new();
                for entry in &entries {
                    assert!(seen.insert(entry.key), "{} twice for {sample} in {family:?}", entry.key);
                }
            }
        }
    }

    #[test]
    fn entries_say_what_they_make_and_why_not() {
        let report = selection(&["/d/report.pdf"]);
        let convert = LocalProvider::entries(&report, Family::Convert, &Caps::everything());
        let entry = |key: &str| convert.iter().find(|entry| entry.key == key).unwrap();
        assert_eq!(entry("docx").outcome, "report.docx");
        assert_eq!(entry("png").outcome, "report pages/");
        assert_eq!(entry("docx").status, Status::Ready);
        assert_eq!(entry("xlsx").status, Status::Ready);
        assert_eq!(entry("csv").outcome, "report.csv");
        // Nothing installed: everything that runs a helper names it.
        let bare = LocalProvider::entries(&report, Family::Convert, &Caps::nothing());
        let docx = bare.iter().find(|entry| entry.key == "docx").unwrap();
        assert_eq!(docx.status, Status::Unavailable("Needs poppler-utils".into()));
        assert_eq!(LocalProvider.run(&report, docx), Effect::Nothing);
        let several = selection(&["/p/one.png", "/q/two.png"]);
        let tools = LocalProvider::entries(&several, Family::Tools, &Caps::everything());
        let tool = |key: &str| tools.iter().find(|entry| entry.key == key).unwrap();
        assert_eq!(tool("rotate_left").outcome, "2 items rotated");
        assert_eq!(tool("combine").outcome, "one combined.pdf");
        let zip = LocalProvider::entries(&several, Family::Convert, &Caps::everything());
        assert_eq!(zip.iter().find(|entry| entry.key == "zip").unwrap().outcome, "Archive.zip");
    }

    #[test]
    fn ready_entries_run_as_jobs_on_the_dragged_files() {
        let photo = selection(&["/p/photo.png"]);
        let caps = Caps::everything();
        let tools = LocalProvider::entries(&photo, Family::Tools, &caps);
        let rotate = tools.iter().find(|entry| entry.key == "rotate_left").unwrap();
        let Effect::Run(job) = LocalProvider.run(&photo, rotate) else { panic!("rotating runs no job") };
        assert_eq!(job.inputs, photo.paths);
        assert_eq!(job.recipe, Recipe::Magick(&["-rotate", "-90"]));
        assert_eq!(job.naming.name(&photo.paths[0]), "photo rotated.png");
        let actions = LocalProvider::entries(&photo, Family::Actions, &caps);
        let action = |key: &str| actions.iter().find(|entry| entry.key == key).unwrap();
        assert_eq!(LocalProvider.run(&photo, action("copy_files")), Effect::CopyFiles(photo.paths.clone()));
        assert_eq!(LocalProvider.run(&photo, action("path")), Effect::CopyText("/p/photo.png".into()));
        assert!(matches!(LocalProvider.run(&photo, action("trash")), Effect::Run(Job { recipe: Recipe::Trash, .. })));
        assert_eq!(action("shelf").status, Status::Ready);
        assert_eq!(LocalProvider.run(&photo, action("shelf")), Effect::Shelf(photo.paths.clone()));
    }

    #[test]
    fn editing_and_passwords_go_through_what_tileception_has() {
        let caps = Caps::everything();
        let tool = |files: &Selection, key: &str| {
            LocalProvider::entries(files, Family::Tools, &caps).into_iter().find(|entry| entry.key == key).unwrap()
        };
        let photo = selection(&["/p/photo.jpeg"]);
        let crop = tool(&photo, "crop");
        assert_eq!(crop.status, Status::Ready);
        assert!(crop.asks_first().is_some());
        let expected = Effect::Edit { file: "/p/photo.jpeg".into(), editing: Editing::Crop };
        assert_eq!(LocalProvider.run(&photo, &crop), expected);
        // The picker opens one picture. One it does not read by itself
        // comes through ImageMagick.
        assert!(matches!(tool(&selection(&["/p/a.png", "/p/b.png"]), "redact").status, Status::Unavailable(_)));
        let scan = selection(&["/p/scan.tiff"]);
        assert_eq!(tool(&scan, "annotate").status, Status::Ready);
        let bare = LocalProvider::entries(&scan, Family::Tools, &Caps::nothing());
        let annotate = bare.iter().find(|entry| entry.key == "annotate").unwrap();
        assert_eq!(annotate.status, Status::Unavailable("Needs ImageMagick to open this format".into()));
        // Without the program that carries actions out, only what the
        // compositor does itself is left.
        let mut alone = LocalProvider::entries(&photo, Family::Tools, &caps);
        alone.extend(LocalProvider::entries(&photo, Family::Actions, &caps));
        alone.iter_mut().for_each(Entry::without_program);
        let state = |key: &str| alone.iter().find(|entry| entry.key == key).unwrap().status.clone();
        let needs = Status::Unavailable("Needs the tileception-files package".into());
        assert_eq!(state("crop"), Status::Ready);
        assert_eq!(state("path"), Status::Ready);
        assert_eq!(state("copy_files"), Status::Ready);
        assert_eq!(state("brighter"), needs);
        assert_eq!(state("move"), needs);
        assert_eq!(state("send"), needs);
        assert_eq!(state("trash"), needs);
        // Light and colour are presets.
        let brighter = tool(&photo, "brighter");
        assert!(matches!(LocalProvider.run(&photo, &brighter), Effect::Run(Job { recipe: Recipe::Magick(_), .. })));
        // A nearby device is asked for after looking for them.
        let actions = LocalProvider::entries(&photo, Family::Actions, &caps);
        let send = actions.iter().find(|entry| entry.key == "send").unwrap();
        assert_eq!(LocalProvider.run(&photo, send), Effect::Send { files: photo.paths.clone() });
        let report = selection(&["/d/report.pdf"]);
        let protect = tool(&report, "password");
        assert!(matches!(
            LocalProvider.run(&report, &protect),
            Effect::AskPassword { protect: true, ref files, .. } if *files == report.paths
        ));
        let bare = LocalProvider::entries(&report, Family::Tools, &Caps::nothing());
        let unlock = bare.iter().find(|entry| entry.key == "unlock").unwrap();
        assert_eq!(unlock.status, Status::Unavailable("Needs qpdf".into()));
        // Trimming and bleeping ask for the part in the range selector.
        let clip = selection(&["/v/clip.mp4"]);
        let trim = tool(&clip, "trim");
        assert_eq!(trim.status, Status::Ready);
        assert!(trim.asks_first().is_some_and(|first| first.contains("part to keep")));
        let expected = Effect::PickRange { file: "/v/clip.mp4".into(), cut: Cut::Trim, label: "Trim".into() };
        assert_eq!(LocalProvider.run(&clip, &trim), expected);
        let song = selection(&["/a/song.mp3"]);
        assert!(matches!(LocalProvider.run(&song, &tool(&song, "bleep")), Effect::PickRange { cut: Cut::Bleep, .. }));
        assert!(matches!(
            LocalProvider.run(&song, &tool(&song, "silence")),
            Effect::PickRange { cut: Cut::Silence, .. }
        ));
        let two = selection(&["/v/one.mp4", "/v/two.mp4"]);
        assert_eq!(tool(&two, "trim").status, Status::Unavailable(ONE_AT_A_TIME.into()));
        assert_eq!(LocalProvider.run(&two, &tool(&two, "trim")), Effect::Nothing);
        let bare = LocalProvider::entries(&clip, Family::Tools, &Caps::nothing());
        let trim = bare.iter().find(|entry| entry.key == "trim").unwrap();
        assert_eq!(trim.status, Status::Unavailable("Needs FFmpeg".into()));
    }

    #[test]
    fn video_areas_are_picked_on_a_frame_first() {
        let caps = Caps::everything();
        let clip = selection(&["/v/clip.mp4"]);
        let tools = LocalProvider::entries(&clip, Family::Tools, &caps);
        let tool = |key: &str| tools.iter().find(|entry| entry.key == key).unwrap();
        // The picture editor's rows are not offered for videos.
        assert!(!keys(&tools).contains(&"crop") && !keys(&tools).contains(&"redact"));
        let crop = tool("video_crop");
        assert_eq!(crop.status, Status::Ready);
        assert_eq!(crop.outcome, "clip cropped.mp4");
        assert!(crop.asks_first().is_some_and(|first| first.contains("area to keep")));
        let expected = Effect::PickRegion { file: "/v/clip.mp4".into(), redact: false };
        assert_eq!(LocalProvider.run(&clip, crop), expected);
        let redact = tool("video_redact");
        assert_eq!(redact.outcome, "clip redacted.mp4");
        let expected = Effect::PickRegion { file: "/v/clip.mp4".into(), redact: true };
        assert_eq!(LocalProvider.run(&clip, redact), expected);
        // One video at a time, with FFmpeg, through the files program.
        let two = selection(&["/v/one.mp4", "/v/two.mkv"]);
        let several = LocalProvider::entries(&two, Family::Tools, &caps);
        let crop = several.iter().find(|entry| entry.key == "video_crop").unwrap();
        assert_eq!(crop.status, Status::Unavailable("Takes one video at a time".into()));
        assert_eq!(LocalProvider.run(&two, crop), Effect::Nothing);
        let bare = LocalProvider::entries(&clip, Family::Tools, &Caps::nothing());
        let redact = bare.iter().find(|entry| entry.key == "video_redact").unwrap();
        assert_eq!(redact.status, Status::Unavailable("Needs FFmpeg".into()));
        let mut alone = tools.clone();
        alone.iter_mut().for_each(Entry::without_program);
        let crop = alone.iter().find(|entry| entry.key == "video_crop").unwrap();
        assert_eq!(crop.status, Status::Unavailable("Needs the tileception-files package".into()));
    }

    /// Runs every entry that is ready on this machine against a small file
    /// of each kind, made with the same helpers. Slow (LibreOffice starts a
    /// dozen times), so only on request:
    /// `cargo plane test -p tileception catalog_runs -- --ignored --nocapture`.
    #[test]
    #[ignore = "runs every installed helper; takes minutes"]
    fn catalog_runs_on_real_files() {
        let caps = Caps::current();
        let root = std::env::temp_dir().join(format!("tileception-catalog-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let sources = root.join("sources");
        std::fs::create_dir_all(&sources).unwrap();
        let made = |program: &str, args: &[&str], out: &Path| {
            let status = Command::new(program).args(args).arg(out).stderr(std::process::Stdio::null()).status();
            status.is_ok_and(|status| status.success()) && out.exists()
        };
        let mut samples: Vec<Vec<PathBuf>> = Vec::new();
        let magick = caps.magick().unwrap_or("convert");
        let (one, two) = (sources.join("one.png"), sources.join("two.png"));
        if made(magick, &["-size", "320x240", "gradient:teal-white"], &one)
            && made(magick, &["-size", "320x240", "gradient:white-navy"], &two)
        {
            samples.push(vec![one.clone(), two.clone()]);
            let pdf = sources.join("paper.pdf");
            if made(magick, &[one.to_str().unwrap(), two.to_str().unwrap()], &pdf) {
                samples.push(vec![pdf.clone(), pdf]);
            }
        }
        let tone = sources.join("tone.wav");
        if made("ffmpeg", &["-loglevel", "error", "-f", "lavfi", "-i", "sine=frequency=440:duration=2"], &tone) {
            samples.push(vec![tone]);
        }
        let clip = sources.join("clip.mkv");
        let clip_args = [
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc=duration=2:size=320x240:rate=10",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=2",
            "-c:v",
            "mpeg4",
            "-c:a",
            "pcm_s16le",
        ];
        if made("ffmpeg", &clip_args, &clip) {
            samples.push(vec![clip.clone(), clip]);
        }
        let notes = sources.join("notes.md");
        std::fs::write(&notes, "# Notes\n\nA *short* note.\n\n| a | b |\n| - | - |\n| 1 | 2 |\n").unwrap();
        samples.push(vec![notes.clone()]);
        for (target, name) in [("docx", "letter.docx"), ("pptx", "talk.pptx")] {
            let out = sources.join(name);
            if made("pandoc", &[notes.to_str().unwrap(), "-t", target, "-o"], &out) {
                samples.push(vec![out]);
            }
        }
        let table = sources.join("stock.csv");
        std::fs::write(&table, "name,qty\nPear,3\nPlum,5\n").unwrap();
        samples.push(vec![table]);
        let subtitles = sources.join("talk.srt");
        std::fs::write(&subtitles, "1\n00:00:01,000 --> 00:00:02,000\nHello\n").unwrap();
        samples.push(vec![subtitles]);
        let archive = sources.join("bundle.tar.gz");
        let packed = Command::new("tar").arg("-czf").arg(&archive).arg("-C").arg(&sources).arg("notes.md").status();
        if packed.is_ok_and(|status| status.success()) {
            samples.push(vec![archive]);
        }

        let (mut ran, mut failed, mut skipped) = (0, Vec::new(), Vec::new());
        for files in samples {
            // The files, then one alone, so tools for several run too.
            let alone = (files.len() > 1).then(|| files[..1].to_vec());
            for files in std::iter::once(files).chain(alone) {
                let selection = Selection::new(files);
                for family in Family::ALL {
                    for entry in LocalProvider::entries(&selection, family, &caps) {
                        let what = format!(
                            "{} {}:{} ({} files)",
                            selection.name(),
                            family.label(),
                            entry.key,
                            selection.count()
                        );
                        if let Status::Unavailable(why) = &entry.status {
                            skipped.push(format!("{what}: {why}"));
                            continue;
                        }
                        let Effect::Run(job) = LocalProvider.run(&selection, &entry) else { continue };
                        if matches!(job.recipe, Recipe::Trash | Recipe::MoveTo(_)) {
                            continue;
                        }
                        ran += 1;
                        let stage = root.join(format!("stage-{ran}"));
                        let (sender, receiver) = std::sync::mpsc::channel();
                        start(job, stage, move |outcome| sender.send(outcome).unwrap());
                        match receiver.recv_timeout(std::time::Duration::from_secs(300)) {
                            Ok(Outcome::Done(outputs)) if !outputs.is_empty() => println!("ok      {what}"),
                            other => {
                                println!("FAILED  {what}: {other:?}");
                                failed.push(what);
                            }
                        }
                    }
                }
            }
        }
        skipped.sort();
        skipped.dedup();
        println!("\n{ran} ran, {} failed. Not available here:\n{}", failed.len(), skipped.join("\n"));
        std::fs::remove_dir_all(&root).unwrap();
        assert!(failed.is_empty(), "failed: {failed:#?}");
    }
}
