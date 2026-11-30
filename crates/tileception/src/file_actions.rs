//! What can be done with dragged files: the catalog behind the file-action
//! reel that opens beside a drag's card (see `drag_actions.rs`).
//!
//! Actions come in three families, each opened by tapping a modifier during
//! a drag: Shift converts, Ctrl offers tools, Alt offers file actions. The
//! catalog lists every action Tileception means to offer, filtered by what
//! is dragged: the kind of file, and how many. Most are not built yet and
//! say so; choosing one does nothing.
//!
//! The reel only talks to an [`ActionProvider`], so another provider (an
//! external converter with its own catalog) can replace [`LocalProvider`]
//! without touching the drag or its drawing. A provider describes outcomes
//! as [`Effect`]s, which the compositor carries out with its own clipboard
//! and launch helpers.

use std::path::{Path, PathBuf};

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

/// A file's extension in lower case, with common spellings made one.
fn extension(path: &Path) -> String {
    let extension = path.extension().map(|extension| extension.to_string_lossy().to_ascii_lowercase());
    match extension.as_deref() {
        Some("jpeg") => "jpg".into(),
        Some("tif") => "tiff".into(),
        Some("htm") => "html".into(),
        Some("aif") => "aiff".into(),
        Some("markdown") => "md".into(),
        Some(other) => other.into(),
        None => String::new(),
    }
}

/// The dragged files, in the order the program listed them.
#[derive(Debug, Clone)]
pub struct Selection {
    pub paths: Vec<PathBuf>,
    kinds: Vec<Kind>,
}

impl Selection {
    /// Looks at each path on disk; call it off the main thread.
    pub fn new(paths: Vec<PathBuf>) -> Selection {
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

    fn stem(&self) -> String {
        let Some(first) = self.paths.first() else { return String::new() };
        let name = display_name(first);
        for ending in [".tar.gz", ".tar.bz2", ".tar.xz"] {
            if let Some(stem) = name.strip_suffix(ending) {
                return stem.into();
            }
        }
        first.file_stem().map_or(name, |stem| stem.to_string_lossy().into_owned())
    }
}

fn display_name(path: &Path) -> String {
    path.file_name().map_or_else(|| path.display().to_string(), |name| name.to_string_lossy().into_owned())
}

/// Whether choosing an entry does something yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Ready,
    /// Listed so the catalog is complete, but not built: choosing it does
    /// nothing, and the drop is called off.
    NotYet,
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
}

/// What the compositor should do to carry out a chosen action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// Put this text on the clipboard.
    CopyText(String),
    /// Open the configured terminal in this folder.
    OpenTerminal(PathBuf),
    /// Show these files in the file manager; without one that answers,
    /// open the folder instead.
    Reveal { uris: Vec<String>, folder: PathBuf },
    /// Nothing at all: the action is not available yet.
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

/// The built-in provider: the full catalog, with copying paths, revealing
/// files and opening a terminal working, and everything else not yet.
pub struct LocalProvider;

impl ActionProvider for LocalProvider {
    fn actions(&self, selection: &Selection, family: Family) -> Vec<Entry> {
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
            .map(|spec| spec.entry(selection, family))
            .collect()
    }

    fn run(&self, selection: &Selection, entry: &Entry) -> Effect {
        if entry.status != Status::Ready || entry.family != Family::Actions {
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
                Some(folder) => Effect::Reveal {
                    uris: selection.paths.iter().map(|path| crate::drag::file_uri(path)).collect(),
                    folder,
                },
                None => Effect::Nothing,
            },
            _ => Effect::Nothing,
        }
    }
}

/// What an action makes, for its preview.
#[derive(Clone, Copy)]
enum Output {
    /// A file in another format, beside the original.
    Format(&'static str),
    /// A changed copy with a word added to its name, maybe in a new format.
    Copy(&'static str, Option<&'static str>),
    /// A folder of results.
    Folder(&'static str),
    /// A fixed description of what happens.
    Says(&'static str),
}

struct Spec {
    key: &'static str,
    label: &'static str,
    short: &'static str,
    tag: Option<&'static str>,
    icon: &'static str,
    status: Status,
    output: Output,
    /// Items needed at least, for actions that combine several.
    min_count: usize,
}

impl Spec {
    fn entry(self, selection: &Selection, family: Family) -> Entry {
        let several = selection.count() > 1;
        let outcome = match self.output {
            Output::Format(extension) if several => format!("{} as .{extension}", selection.subject()),
            Output::Format(extension) => format!("{}.{extension}", selection.stem()),
            Output::Copy(word, extension) if several => {
                format!(
                    "{} {word}{}",
                    selection.subject(),
                    extension.map(|ext| format!(" as .{ext}")).unwrap_or_default()
                )
            }
            Output::Copy(word, extension) => {
                let first = selection.paths.first().map(|path| extension_of_name(path)).unwrap_or_default();
                let extension = extension.map_or(first, String::from);
                if extension.is_empty() {
                    format!("{} {word}", selection.stem())
                } else {
                    format!("{} {word}.{extension}", selection.stem())
                }
            }
            Output::Folder(word) => format!("{} {word}/", selection.stem()),
            Output::Says(text) => text.into(),
        };
        Entry {
            key: self.key,
            family,
            label: self.label.into(),
            short: self.short.into(),
            tag: self.tag,
            icon: self.icon,
            status: self.status,
            outcome,
            makes: !matches!(self.output, Output::Says(_)),
        }
    }
}

fn extension_of_name(path: &Path) -> String {
    path.extension().map(|extension| extension.to_string_lossy().into_owned()).unwrap_or_default()
}

/// A conversion to another format, not built yet.
fn convert_to(key: &'static str, label: &'static str, tag: &'static str, output: Output) -> Spec {
    Spec { key, label, short: tag, tag: Some(tag), icon: icon::FILE, status: Status::NotYet, output, min_count: 1 }
}

/// A tool or action, not built yet.
fn later(key: &'static str, label: &'static str, short: &'static str, icon: &'static str, output: Output) -> Spec {
    Spec { key, label, short, tag: None, icon, status: Status::NotYet, output, min_count: 1 }
}

fn needs(mut spec: Spec, count: usize) -> Spec {
    spec.min_count = count;
    spec
}

/// Shift: other formats for what is dragged, leaving out the one it has.
fn conversions(selection: &Selection) -> Vec<Spec> {
    use Output::{Copy, Folder, Format};
    let format = |key: &'static str, label: &'static str, tag: &'static str| convert_to(key, label, tag, Format(key));
    let mut list = match selection.kind() {
        Some(Kind::Image) => vec![
            format("jpg", "JPEG", "JPG"),
            format("png", "PNG", "PNG"),
            format("webp", "WebP", "WEBP"),
            format("heic", "HEIC", "HEIC"),
            format("avif", "AVIF", "AVIF"),
            format("tiff", "TIFF", "TIFF"),
            format("bmp", "BMP", "BMP"),
            format("gif", "GIF", "GIF"),
            format("pdf", "PDF", "PDF"),
        ],
        Some(Kind::Audio) => vec![
            format("mp3", "MP3", "MP3"),
            format("m4a", "M4A (AAC)", "M4A"),
            format("wav", "WAV", "WAV"),
            format("flac", "FLAC", "FLAC"),
            format("ogg", "Ogg Vorbis", "OGG"),
            format("opus", "Opus", "OPUS"),
            format("aiff", "AIFF", "AIFF"),
            format("wma", "WMA", "WMA"),
        ],
        Some(Kind::Video) => vec![
            format("mp4", "MP4", "MP4"),
            format("mov", "QuickTime", "MOV"),
            format("mkv", "Matroska", "MKV"),
            format("webm", "WebM", "WEBM"),
            format("avi", "AVI", "AVI"),
            format("wmv", "WMV", "WMV"),
            convert_to("gif", "Animated GIF", "GIF", Format("gif")),
            convert_to("mp3", "MP3 audio only", "MP3", Format("mp3")),
            convert_to("m4a", "M4A audio only", "M4A", Format("m4a")),
        ],
        Some(Kind::Pdf) => vec![
            convert_to("jpg", "Pages as JPEG, 300 DPI", "JPG", Folder("pages")),
            convert_to("png", "Pages as PNG, 300 DPI", "PNG", Folder("pages")),
            convert_to("pptx", "Slides, one per page", "PPTX", Format("pptx")),
            format("txt", "Plain text", "TXT"),
            format("md", "Markdown", "MD"),
            format("rtf", "Rich text", "RTF"),
            format("html", "Web page", "HTML"),
            format("docx", "Word document", "DOCX"),
            format("xlsx", "Spreadsheet", "XLSX"),
            format("epub", "E-book", "EPUB"),
        ],
        Some(Kind::Document) => vec![
            format("pdf", "PDF", "PDF"),
            format("docx", "Word document", "DOCX"),
            format("odt", "OpenDocument text", "ODT"),
            format("rtf", "Rich text", "RTF"),
            format("txt", "Plain text", "TXT"),
            format("md", "Markdown", "MD"),
            format("html", "Web page", "HTML"),
            format("epub", "E-book", "EPUB"),
            convert_to("png", "Pages as PNG", "PNG", Folder("pages")),
            format("pages", "Apple Pages", "PAGES"),
        ],
        Some(Kind::Slides) => vec![
            format("pdf", "PDF", "PDF"),
            format("pptx", "PowerPoint", "PPTX"),
            format("odp", "OpenDocument slides", "ODP"),
            convert_to("jpg", "Slides as JPEG", "JPG", Folder("slides")),
            convert_to("png", "Slides as PNG", "PNG", Folder("slides")),
            format("key", "Apple Keynote", "KEY"),
        ],
        Some(Kind::Spreadsheet) => vec![
            format("xlsx", "Excel workbook", "XLSX"),
            format("ods", "OpenDocument spreadsheet", "ODS"),
            format("csv", "Comma-separated values", "CSV"),
            format("tsv", "Tab-separated values", "TSV"),
            format("md", "Markdown table", "MD"),
            format("html", "Web page", "HTML"),
            format("json", "JSON", "JSON"),
            format("pdf", "PDF", "PDF"),
            format("numbers", "Apple Numbers", "NUMBERS"),
        ],
        Some(Kind::Subtitles) => vec![
            format("srt", "SubRip", "SRT"),
            format("vtt", "WebVTT", "VTT"),
            convert_to("txt", "Plain text, without timings", "TXT", Format("txt")),
        ],
        Some(Kind::Archive) => vec![
            convert_to("unpack", "Unpack into a folder", "DIR", Folder("unpacked")),
            convert_to("zip", "Repack as ZIP", "ZIP", Copy("repacked", Some("zip"))),
            convert_to("tar", "Repack as TAR", "TAR", Copy("repacked", Some("tar"))),
            convert_to("gz", "Repack as TAR.GZ", "GZ", Copy("repacked", Some("tar.gz"))),
            convert_to("bz2", "Repack as TAR.BZ2", "BZ2", Copy("repacked", Some("tar.bz2"))),
            convert_to("xz", "Repack as TAR.XZ", "XZ", Copy("repacked", Some("tar.xz"))),
        ],
        Some(Kind::Folder | Kind::Other) | None => Vec::new(),
    };
    // A format the files already have is no conversion.
    list.retain(|spec| !(matches!(spec.output, Format(_)) && selection.all_have(spec.key)));
    if selection.kind() != Some(Kind::Archive) {
        list.extend([
            convert_to("zip", "Package as ZIP", "ZIP", Format("zip")),
            convert_to("tar", "Package as TAR", "TAR", Format("tar")),
            convert_to("gz", "Package as TAR.GZ", "GZ", Format("tar.gz")),
            convert_to("bz2", "Package as TAR.BZ2", "BZ2", Format("tar.bz2")),
            convert_to("xz", "Package as TAR.XZ", "XZ", Format("tar.xz")),
        ]);
    }
    list
}

/// Ctrl: tools for the kind of file.
fn tools(selection: &Selection) -> Vec<Spec> {
    use Output::{Copy, Folder, Says};
    let metadata = || {
        [
            later("strip", "Remove metadata", "No metadata", icon::CLEAN, Copy("clean", None)),
            later("tags", "Inspect or edit metadata", "Metadata", icon::TAG, Says("Opens an editor for its tags")),
        ]
    };
    let mut list = match selection.kind() {
        Some(Kind::Image) => vec![
            later("resize", "Resize", "Resize", icon::RESIZE, Copy("resized", None)),
            later("compress", "Compress", "Compress", icon::COMPRESS, Copy("compressed", None)),
            later("rotate", "Rotate", "Rotate", icon::ROTATE, Copy("rotated", None)),
            later("flip", "Mirror", "Mirror", icon::FLIP, Copy("mirrored", None)),
            later("gray", "Black and white", "B&W", icon::GRAY, Copy("bw", None)),
            later("adjust", "Adjust colour and light", "Adjust", icon::GRAY, Copy("adjusted", None)),
            later("crop", "Crop", "Crop", icon::CROP, Copy("cropped", None)),
            later("annotate", "Annotate", "Annotate", icon::TEXT, Copy("annotated", None)),
            later("background", "Add a background", "Background", icon::IMAGE, Copy("framed", None)),
            later("cutout", "Remove background", "Cut out", icon::CUTOUT, Copy("cutout", Some("png"))),
            later("redact", "Redact faces and text", "Redact", icon::REDACT, Copy("redacted", None)),
            later("ocr", "Text from picture", "Text", icon::TEXT, Copy("text", Some("txt"))),
            needs(later("combine", "Combine into one PDF", "One PDF", icon::MERGE, Copy("combined", Some("pdf"))), 2),
            needs(later("collage", "Make a collage", "Collage", icon::IMAGE, Copy("collage", Some("jpg"))), 2),
        ],
        Some(Kind::Pdf) => vec![
            later("compress", "Compress", "Compress", icon::COMPRESS, Copy("compressed", None)),
            needs(later("merge", "Merge into one PDF", "Merge", icon::MERGE, Copy("merged", None)), 2),
            later("split", "Split into pages", "Split", icon::SPLIT, Folder("pages")),
            later("organize", "Organize pages", "Pages", icon::SPLIT, Copy("organized", None)),
            later("rotate", "Rotate pages", "Rotate", icon::ROTATE, Copy("rotated", None)),
            later("extract", "Extract text", "Extract text", icon::TEXT, Copy("text", Some("txt"))),
            later("ocr", "Make searchable", "Searchable", icon::TEXT, Copy("searchable", None)),
            later("password", "Protect with a password", "Password", icon::LOCK, Copy("protected", None)),
            later("unlock", "Remove the password", "Unlock", icon::UNLOCK, Copy("unlocked", None)),
        ],
        Some(Kind::Video) => vec![
            later("compress", "Compress", "Compress", icon::COMPRESS, Copy("compressed", None)),
            later("trim", "Trim", "Trim", icon::TRIM, Copy("trimmed", None)),
            later("crop", "Crop", "Crop", icon::CROP, Copy("cropped", None)),
            later("speed", "Change speed", "Speed", icon::SPEED, Copy("faster", None)),
            needs(later("join", "Join clips", "Join", icon::MERGE, Copy("joined", None)), 2),
            later("split", "Split into parts", "Split", icon::SPLIT, Folder("parts")),
            later("mute", "Remove sound", "Mute", icon::MUTE, Copy("muted", None)),
            later("audio", "Extract audio", "Audio", icon::AUDIO, Copy("audio", Some("m4a"))),
            later("frame", "Save frames", "Frames", icon::IMAGE, Copy("frame", Some("jpg"))),
            later("rotate", "Rotate", "Rotate", icon::ROTATE, Copy("rotated", None)),
            later("redact", "Redact", "Redact", icon::REDACT, Copy("redacted", None)),
        ],
        Some(Kind::Audio) => vec![
            later("compress", "Compress", "Compress", icon::COMPRESS, Copy("compressed", None)),
            later("trim", "Trim", "Trim", icon::TRIM, Copy("trimmed", None)),
            later("normalize", "Normalize loudness", "Loudness", icon::AUDIO, Copy("normalized", None)),
            later("channels", "Mono or stereo", "Channels", icon::AUDIO, Copy("mono", None)),
            later("visualize", "Make a visualizer video", "Visualizer", icon::IMAGE, Copy("visualizer", Some("mp4"))),
            later("bleep", "Bleep parts", "Bleep", icon::MUTE, Copy("bleeped", None)),
        ],
        _ => Vec::new(),
    };
    if matches!(selection.kind(), Some(Kind::Image | Kind::Pdf | Kind::Video | Kind::Audio)) {
        list.extend(metadata());
    }
    list
}

/// Alt: things to do with the files themselves. The working ones first.
fn actions(selection: &Selection) -> Vec<Spec> {
    use Output::Says;
    let several = selection.count() > 1;
    let ready = |key, label, short, icon, says| Spec {
        key,
        label,
        short,
        tag: None,
        icon,
        status: Status::Ready,
        output: Says(says),
        min_count: 1,
    };
    vec![
        if several {
            ready("path", "Copy paths", "Paths", icon::PATH, "One path per line on the clipboard")
        } else {
            ready("path", "Copy path", "Path", icon::PATH, "The full path on the clipboard")
        },
        ready("reveal", "Show in file manager", "Show", icon::REVEAL, "Opens the folder with it selected"),
        ready("terminal", "Open a terminal here", "Terminal", icon::TERMINAL, "Starts in the folder it is in"),
        later("copy_files", "Copy to the clipboard", "Copy", icon::COPY, Says("Paste the files in a file manager")),
        later("move", "Move to a folder", "Move", icon::MOVE, Says("Asks where to")),
        later("send", "Send to a nearby device", "Send", icon::SEND, Says("Over the local network")),
        later("shelf", "Keep on a shelf", "Shelf", icon::SHELF, Says("Drag it out again later")),
        later("trash", "Move to Trash", "Trash", icon::TRASH, Says("Can be restored from the Trash")),
    ]
}

/// Line icons for the reel, drawn like `ui::glyph`.
pub mod icon {
    pub const FILE: &str = crate::ui::glyph::FILE;
    pub const COPY: &str = crate::ui::glyph::COPY;
    pub const TERMINAL: &str = crate::ui::glyph::TERMINAL;
    pub const LOCK: &str = crate::ui::glyph::LOCK;
    pub const TRASH: &str = crate::ui::glyph::CLEAR;
    pub const COMPRESS: &str = r#"<path d="M4 14h6v6M20 10h-6V4M14 10l7-7M3 21l7-7"/>"#;
    pub const RESIZE: &str = r#"<path d="M4 14v6h6M20 10V4h-6M4 20l7-7M20 4l-7 7"/>"#;
    pub const ROTATE: &str = r#"<path d="M20 11a8 8 0 1 0-2.3 5.7M20 4v7h-7"/>"#;
    pub const FLIP: &str = r#"<path d="M12 3v18M8 7l-5 5 5 5zM16 7l5 5-5 5z"/>"#;
    pub const GRAY: &str = r#"<path d="M12 3a9 9 0 1 0 0 18zM12 3a9 9 0 0 1 0 18"/>"#;
    pub const CUTOUT: &str = r#"<path d="M12 12a4 4 0 1 0 0-8 4 4 0 0 0 0 8zM4 21c1-4 4-6 8-6s7 2 8 6"/>"#;
    pub const TEXT: &str = r#"<path d="M4 6h16M4 12h10M4 18h13"/>"#;
    pub const CLEAN: &str = r#"<path d="M12 21s-7-6-7-11a7 7 0 0 1 14 0c0 5-7 11-7 11zM9 10h6"/>"#;
    pub const TAG: &str = r#"<path d="M3 3h8l10 10-8 8L3 11z"/><path d="M7.5 7.5h.01"/>"#;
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
