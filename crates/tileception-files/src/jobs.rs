//! Carrying out a file action: which programs make the result, and running
//! them off the main thread.
//!
//! A [`Recipe`] says how a result is made. [`plan`] turns it, with the
//! dragged files, into [`Step`]s: mostly other programs (FFmpeg,
//! ImageMagick, LibreOffice, Pandoc, Poppler, qpdf, tar and so on), and a few
//! small conversions done here. [`start`] runs the steps on a thread, in a
//! staging folder of the job's own, so the originals are never written to
//! and a cancelled or failed job leaves nothing behind. What the compositor
//! does with the staged results is in `file_delivery.rs`.
//!
//! Which helper programs this machine has is in [`Caps`]; an action whose
//! helper is missing is listed with the reason instead of being offered.

use std::{
    collections::HashSet,
    ffi::OsString,
    io::Write,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

/// How long what was found on this machine is believed.
const CAPS_AGE: Duration = Duration::from_secs(20);

/// The helper programs looked for in `PATH`.
const TOOLS: [&str; 27] = [
    "ffmpeg",
    "ffprobe",
    "magick",
    "convert",
    "montage",
    "pdftoppm",
    "pdftotext",
    "pdfunite",
    "pdfseparate",
    "qpdf",
    "gs",
    "soffice",
    "libreoffice",
    "pandoc",
    "tesseract",
    "ocrmypdf",
    "exiftool",
    "img2pdf",
    "rembg",
    "zip",
    "unzip",
    "tar",
    "gzip",
    "bzip2",
    "xz",
    "7z",
    "gio",
];

/// What this machine can run.
#[derive(Debug, Default)]
pub struct Caps {
    tools: HashSet<String>,
    /// FFmpeg's encoders; empty when they could not be listed.
    encoders: HashSet<String>,
    /// Formats ImageMagick can write, in upper case; empty when unknown.
    magick_writes: HashSet<String>,
    /// For tests: everything is there.
    everything: bool,
}

impl Caps {
    /// What is installed, looked up again after a while. The first call
    /// runs two short commands; make it off the main thread.
    pub fn current() -> Arc<Caps> {
        static CACHE: Mutex<Option<(Instant, Arc<Caps>)>> = Mutex::new(None);
        let mut cache = CACHE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((probed, caps)) = cache.as_ref()
            && probed.elapsed() < CAPS_AGE
        {
            return caps.clone();
        }
        let caps = Arc::new(Caps::probe());
        *cache = Some((Instant::now(), caps.clone()));
        caps
    }

    fn probe() -> Caps {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let tools: HashSet<String> = TOOLS
            .iter()
            .filter(|tool| std::env::split_paths(&path).any(|folder| folder.join(tool).is_file()))
            .map(|tool| (*tool).to_string())
            .collect();
        let mut caps = Caps { tools, ..Caps::default() };
        if caps.has("ffmpeg") {
            // " V....D libx264   H.264 ..." after a legend that ends in "------".
            let listed = output_of("ffmpeg", &["-hide_banner", "-encoders"]);
            let rows = listed.lines().skip_while(|line| !line.trim_start().starts_with("---")).skip(1);
            caps.encoders = rows.filter_map(|line| line.split_whitespace().nth(1)).map(String::from).collect();
        }
        if let Some(magick) = caps.magick() {
            // "     WEBP* WEBP      rw-   WebP Image Format".
            let listed = output_of(magick, &["-list", "format"]);
            caps.magick_writes = listed
                .lines()
                .filter_map(|line| {
                    let mut words = line.split_whitespace();
                    let (name, _module, mode) = (words.next()?, words.next()?, words.next()?);
                    (mode.len() == 3 && mode.as_bytes()[1] == b'w')
                        .then(|| name.trim_end_matches('*').to_ascii_uppercase())
                })
                .collect();
        }
        caps
    }

    pub fn has(&self, tool: &str) -> bool {
        self.everything || self.tools.contains(tool)
    }

    /// ImageMagick's command: `magick` since version 7, `convert` before.
    pub fn magick(&self) -> Option<&'static str> {
        ["magick", "convert"].into_iter().find(|tool| self.has(tool))
    }

    pub fn office(&self) -> Option<&'static str> {
        ["soffice", "libreoffice"].into_iter().find(|tool| self.has(tool))
    }

    fn encodes(&self, encoder: &str) -> bool {
        self.everything || self.encoders.is_empty() || self.encoders.contains(encoder)
    }

    fn magick_writes(&self, extension: &str) -> bool {
        let name = match extension {
            "jpg" => "JPEG",
            "tiff" => "TIFF",
            other => &other.to_ascii_uppercase(),
        };
        self.everything || self.magick_writes.is_empty() || self.magick_writes.contains(name)
    }

    #[cfg(test)]
    pub fn everything() -> Caps {
        Caps { everything: true, ..Caps::default() }
    }

    #[cfg(test)]
    pub fn nothing() -> Caps {
        Caps::default()
    }
}

fn output_of(program: &str, args: &[&str]) -> String {
    let output = Command::new(program).args(args).stdin(Stdio::null()).stderr(Stdio::null()).output();
    output.map(|output| String::from_utf8_lossy(&output.stdout).into_owned()).unwrap_or_default()
}

/// What an action makes, and what it is called.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Naming {
    /// A file in another format: `report.docx`.
    Format(&'static str),
    /// A changed copy with a word added to its name, maybe in a new
    /// format: `photo rotated.jpg`.
    Copy(&'static str, Option<&'static str>),
    /// A folder of results: `report pages`.
    Folder(&'static str),
    /// Nothing is made; this says what happens.
    Says(&'static str),
}

impl Naming {
    /// What the result for `input` is called.
    pub fn name(&self, input: &Path) -> String {
        let stem = stem_of(input);
        match self {
            Naming::Format(extension) => format!("{stem}.{extension}"),
            Naming::Copy(word, extension) => {
                let extension = extension.map_or_else(|| extension_as_written(input), String::from);
                if extension.is_empty() { format!("{stem} {word}") } else { format!("{stem} {word}.{extension}") }
            }
            Naming::Folder(word) => format!("{stem} {word}"),
            Naming::Says(_) => stem,
        }
    }
}

/// A file's name without its extension; `.tar.gz` and its like count as one.
pub fn stem_of(path: &Path) -> String {
    let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    for ending in [".tar.gz", ".tar.bz2", ".tar.xz"] {
        if name.len() > ending.len() && name.to_ascii_lowercase().ends_with(ending) {
            return name[..name.len() - ending.len()].into();
        }
    }
    if path.is_dir() {
        return name;
    }
    path.file_stem().map_or(name, |stem| stem.to_string_lossy().into_owned())
}

fn extension_as_written(path: &Path) -> String {
    path.extension().map(|extension| extension.to_string_lossy().into_owned()).unwrap_or_default()
}

/// A file's extension in lower case, with common spellings made one.
pub fn extension(path: &Path) -> String {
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

/// How a result is made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Recipe {
    /// ImageMagick, a file at a time: `convert IN ARGS OUT`.
    Magick(&'static [&'static str]),
    /// FFmpeg, a file at a time: `ffmpeg -i IN ARGS OUT`, with the encoders
    /// it must have.
    Ffmpeg {
        args: &'static [&'static str],
        encoders: &'static [&'static str],
    },
    /// LibreOffice's `--convert-to` with this filter, and maybe a filter to
    /// read the file with.
    Office {
        filter: &'static str,
        infilter: Option<&'static str>,
    },
    /// A text document into this format: Pandoc, with LibreOffice for PDF
    /// and for what Pandoc cannot read.
    Document(&'static str),
    /// Each page as a picture (`png` or `jpeg`) in a folder, at this
    /// resolution; other documents become a PDF first.
    Pages {
        format: &'static str,
        dpi: u32,
    },
    /// A PDF's text, as plain text or through Pandoc into this format.
    PdfText(&'static str),
    /// The tables in a PDF's text, as `csv` or `xlsx`.
    PdfTables(&'static str),
    /// A spreadsheet's first sheet as `tsv`, `md` or `json`.
    Sheet(&'static str),
    /// Subtitles without their numbers and timings.
    SubtitleText,
    /// Everything dragged into one archive: `zip`, `tar`, `tar.gz`,
    /// `tar.bz2` or `tar.xz`.
    Pack(&'static str),
    Unpack,
    /// An archive's contents in another kind of archive.
    Repack(&'static str),
    ImagesToPdf,
    Collage,
    /// The text in a picture.
    Ocr,
    /// A picture without its background.
    Cutout,
    PdfMerge,
    PdfSplit,
    /// Ghostscript's `/ebook` or `/screen`, or `lossless` with qpdf.
    PdfCompress(&'static str),
    /// qpdf's `--rotate`: `+90`, `-90` or `+180`.
    PdfRotate(&'static str),
    /// A copy with some of the pages, or in another order.
    PdfPages(Pages),
    /// A text layer over a scanned PDF.
    PdfSearchable,
    /// A copy that needs this password to open.
    PdfProtect(Secret),
    /// A copy without the password, opened with it.
    PdfUnlock(Secret),
    /// A copy without metadata.
    Strip,
    /// Clips one after another.
    Join,
    /// Parts of this many seconds.
    Segments(u32),
    /// The video cut to this area (`video_region.rs`).
    VideoCrop(crate::video_region::Region),
    /// The video with these areas pixelated, for the whole clip.
    VideoRedact(Vec<crate::video_region::Region>),
    /// Only this part of a clip or a recording (`media.rs`).
    Trim(crate::media::Span),
    /// The sound of this part replaced with a tone, or with silence.
    Bleep {
        span: crate::media::Span,
        tone: bool,
    },
    Trash,
    /// The files themselves into this folder.
    MoveTo(PathBuf),
    /// The files themselves to a nearby device (`local_send.rs`).
    Send(crate::local_send::Peer, Option<Secret>),
}

/// Which pages a PDF copy keeps, and in what order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pages {
    DropFirst,
    DropLast,
    Reverse,
    Odd,
    Even,
    /// qpdf's page ranges, as `Pages::order` has checked them.
    Order(String),
}

impl Pages {
    /// An order the caller wrote, such as `3,1,2` or `z-1`: only what a
    /// qpdf page range may hold, and nothing a qpdf option could be.
    pub fn order(text: &str) -> Result<Pages, String> {
        let bad = || format!("{text:?} is not a page order; write pages like 3,1,2 or 5-8,z (z is the last page)");
        for group in text.split(',') {
            let numbers = group.strip_suffix(":odd").or_else(|| group.strip_suffix(":even")).unwrap_or(group);
            let starts =
                numbers.chars().next().is_some_and(|first| first.is_ascii_digit() || first == 'z' || first == 'r');
            if !starts || !numbers.chars().all(|letter| letter.is_ascii_digit() || matches!(letter, 'z' | 'r' | '-')) {
                return Err(bad());
            }
        }
        Ok(Pages::Order(text.to_string()))
    }

    /// The range to give qpdf for a PDF of this many pages, or why nothing
    /// would be left of it.
    pub fn range(&self, count: u32) -> Result<String, &'static str> {
        const LONELY: &str = "has only one page, so nothing would be left";
        match self {
            Pages::DropFirst if count < 2 => Err(LONELY),
            Pages::DropFirst => Ok("2-z".into()),
            Pages::DropLast if count < 2 => Err(LONELY),
            Pages::DropLast => Ok("1-r2".into()),
            Pages::Reverse if count < 2 => Err("has only one page, so there is no order to reverse"),
            Pages::Reverse => Ok("z-1".into()),
            Pages::Odd => Ok("1-z:odd".into()),
            Pages::Even if count < 2 => Err("has only one page, so it has no even pages"),
            Pages::Even => Ok("1-z:even".into()),
            Pages::Order(range) => Ok(range.clone()),
        }
    }
}

/// qpdf's arguments to copy these pages of `input` into `out`.
fn pages_arguments(input: &Path, out: &Path, range: &str) -> Vec<OsString> {
    vec![input.into(), "--pages".into(), ".".into(), range.into(), "--".into(), out.into()]
}

/// A password on its way to a helper. It is never printed.
#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
pub struct Secret(pub String);

impl std::fmt::Debug for Secret {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Secret")
    }
}

/// What kind of file a recipe is asked to work on, as far as it matters to
/// which helper it needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Media {
    Image,
    Sound,
    Pdf,
    Other,
}

impl Media {
    pub fn from_path(path: &Path) -> Media {
        match extension(path).as_str() {
            "jpg" | "png" | "webp" | "heic" | "heif" | "tiff" | "avif" | "bmp" | "gif" | "svg" => Media::Image,
            "pdf" => Media::Pdf,
            "mp3" | "m4a" | "wav" | "flac" | "ogg" | "oga" | "opus" | "aiff" | "wma" | "aac" | "mp4" | "m4v"
            | "mov" | "mkv" | "webm" | "avi" | "wmv" => Media::Sound,
            _ => Media::Other,
        }
    }
}

const PANDOC_READS: [&str; 7] = ["md", "txt", "html", "epub", "docx", "odt", "rtf"];
const OFFICE_TEXT: [&str; 6] = ["doc", "docx", "odt", "rtf", "txt", "html"];

impl Recipe {
    /// Why this cannot run here for these files and this result, if it
    /// cannot: the helper to install, in a few words.
    pub fn missing(&self, inputs: &[PathBuf], naming: Naming, caps: &Caps) -> Option<String> {
        let need = |tool: &str, name: &str| (!caps.has(tool)).then(|| format!("Needs {name}"));
        let office = || caps.office().is_none().then(|| "Needs LibreOffice".to_string());
        let magick = || caps.magick().is_none().then(|| "Needs ImageMagick".to_string());
        let sources: Vec<String> = inputs.iter().map(|path| extension(path)).collect();
        let all_in = |known: &[&str]| sources.iter().all(|source| known.contains(&source.as_str()));
        match self {
            Recipe::Magick(_) => magick().or_else(|| {
                let target = match naming {
                    Naming::Format(extension) | Naming::Copy(_, Some(extension)) => extension,
                    _ => return None,
                };
                (!caps.magick_writes(target))
                    .then(|| format!("This ImageMagick cannot write {}", target.to_ascii_uppercase()))
            }),
            Recipe::Ffmpeg { encoders, .. } => need("ffmpeg", "FFmpeg").or_else(|| {
                let lacking = encoders.iter().find(|encoder| !caps.encodes(encoder))?;
                Some(format!("This FFmpeg has no {lacking} encoder"))
            }),
            Recipe::Office { .. } => office(),
            Recipe::Document(target) => {
                let pandoc = || need("pandoc", "Pandoc");
                match (*target == "pdf", all_in(&PANDOC_READS), all_in(&OFFICE_TEXT)) {
                    (true, _, true) => office(),
                    (true, ..) => office().or_else(pandoc),
                    (false, true, _) => pandoc(),
                    (false, false, _) if *target == "docx" => office(),
                    (false, false, _) => office().or_else(pandoc),
                }
            }
            Recipe::Pages { .. } => {
                let poppler = need("pdftoppm", "poppler-utils");
                if all_in(&["pdf"]) { poppler } else { office().or(poppler) }
            }
            Recipe::PdfText(target) => need("pdftotext", "poppler-utils")
                .or_else(|| if *target == "txt" { None } else { need("pandoc", "Pandoc") }),
            Recipe::PdfTables("csv") => need("pdftotext", "poppler-utils"),
            Recipe::PdfTables(_) => need("pdftotext", "poppler-utils").or_else(office),
            Recipe::Sheet(_) if all_in(&["csv", "tsv"]) => None,
            Recipe::Sheet(_) => office(),
            Recipe::SubtitleText => None,
            Recipe::Pack(kind) => pack_need(kind, caps),
            Recipe::Unpack => sources.iter().zip(inputs).find_map(|(source, input)| unpack_need(source, input, caps)),
            Recipe::Repack(kind) => sources
                .iter()
                .zip(inputs)
                .find_map(|(source, input)| unpack_need(source, input, caps))
                .or_else(|| pack_need(kind, caps)),
            Recipe::ImagesToPdf if caps.has("img2pdf") => None,
            Recipe::ImagesToPdf => magick().map(|_| "Needs img2pdf or ImageMagick".to_string()),
            Recipe::Collage => need("montage", "ImageMagick"),
            Recipe::Ocr => need("tesseract", "Tesseract"),
            Recipe::Cutout => need("rembg", "rembg"),
            Recipe::PdfMerge if caps.has("pdfunite") || caps.has("qpdf") => None,
            Recipe::PdfMerge => Some("Needs poppler-utils or qpdf".into()),
            Recipe::PdfSplit if caps.has("pdfseparate") || caps.has("qpdf") => None,
            Recipe::PdfSplit => Some("Needs poppler-utils or qpdf".into()),
            Recipe::PdfCompress("lossless")
            | Recipe::PdfRotate(_)
            | Recipe::PdfPages(_)
            | Recipe::PdfProtect(_)
            | Recipe::PdfUnlock(_) => need("qpdf", "qpdf"),
            Recipe::PdfCompress(_) => need("gs", "Ghostscript"),
            Recipe::PdfSearchable => need("ocrmypdf", "OCRmyPDF"),
            Recipe::Strip => inputs.iter().find_map(|input| match Media::from_path(input) {
                Media::Sound => need("ffmpeg", "FFmpeg"),
                Media::Pdf => need("exiftool", "ExifTool").or_else(|| need("qpdf", "qpdf")),
                Media::Image if caps.has("exiftool") => None,
                Media::Image => magick().map(|_| "Needs ExifTool or ImageMagick".to_string()),
                Media::Other => need("exiftool", "ExifTool"),
            }),
            Recipe::Join
            | Recipe::Segments(_)
            | Recipe::VideoCrop(_)
            | Recipe::VideoRedact(_)
            | Recipe::Bleep { .. } => need("ffmpeg", "FFmpeg"),
            Recipe::Trim(span) => need("ffmpeg", "FFmpeg").or_else(|| {
                // A video part that starts later is encoded again.
                let encoders = inputs.iter().filter(|input| span.start > 0 && crate::media::is_video(input));
                let mut needed = encoders.flat_map(|input| crate::media::encoders(input).1.iter());
                let lacking = needed.find(|encoder| !caps.encodes(encoder))?;
                Some(format!("This FFmpeg has no {lacking} encoder"))
            }),
            Recipe::Trash => need("gio", "gio (libglib2.0-bin)"),
            Recipe::MoveTo(_) => None,
            Recipe::Send(..) => None,
        }
    }
}

fn pack_need(kind: &str, caps: &Caps) -> Option<String> {
    let need = |tool: &str| (!caps.has(tool)).then(|| format!("Needs {tool}"));
    match kind {
        "zip" => need("zip"),
        "tar.gz" => need("tar").or_else(|| need("gzip")),
        "tar.bz2" => need("tar").or_else(|| need("bzip2")),
        "tar.xz" => need("tar").or_else(|| need("xz")),
        _ => need("tar"),
    }
}

/// How an archive is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Packed {
    Zip,
    Tar,
    /// One compressed file, read with this program.
    Stream(&'static str),
    SevenZip,
}

fn packed(source: &str, input: &Path) -> Packed {
    let name = input.file_name().map(|name| name.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    let tarred = [".tar.gz", ".tar.bz2", ".tar.xz"].iter().any(|ending| name.ends_with(ending));
    match source {
        "zip" => Packed::Zip,
        "tar" | "tgz" => Packed::Tar,
        "gz" | "bz2" | "xz" if tarred => Packed::Tar,
        "gz" => Packed::Stream("gzip"),
        "bz2" => Packed::Stream("bzip2"),
        "xz" => Packed::Stream("xz"),
        _ => Packed::SevenZip,
    }
}

fn unpack_need(source: &str, input: &Path, caps: &Caps) -> Option<String> {
    let need = |tool: &str, name: &str| (!caps.has(tool)).then(|| format!("Needs {name}"));
    match packed(source, input) {
        Packed::Zip => need("unzip", "unzip"),
        Packed::Tar => need("tar", "tar"),
        Packed::Stream(tool) => need(tool, tool),
        Packed::SevenZip => need("7z", "7-Zip"),
    }
}

/// An action to carry out on the dragged files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    /// The action as the catalog names it: "convert:webp", "tools:crop".
    pub action: String,
    pub recipe: Recipe,
    pub naming: Naming,
    pub inputs: Vec<PathBuf>,
    /// The action's name, for notifications: "WebP", "Rotate left".
    pub label: String,
}

/// One thing to do on the way to a result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Mkdir(PathBuf),
    Run {
        program: String,
        args: Vec<OsString>,
        /// The folder to run in, when the program names files from there.
        dir: Option<PathBuf>,
        /// Where its output goes, for a program that writes the result there.
        stdout: Option<PathBuf>,
    },
    Rename {
        from: PathBuf,
        into: PathBuf,
    },
    SubtitleText {
        from: PathBuf,
        into: PathBuf,
    },
    /// A delimited table as a Markdown table or JSON.
    Table {
        from: PathBuf,
        into: PathBuf,
        delimiter: u8,
        json: bool,
    },
    /// A PDF's pages by qpdf, once it is known how many it has.
    PdfPages {
        input: PathBuf,
        out: PathBuf,
        pages: Pages,
    },
    /// The tables in the words `pdftotext -tsv` found, as comma-separated rows.
    PdfTables {
        from: PathBuf,
        into: PathBuf,
    },
    /// qpdf's arguments in a file only this user can read, so the password
    /// is in no command line; run as `qpdf @file`.
    QpdfArguments {
        into: PathBuf,
        password: Secret,
        protect: bool,
        input: PathBuf,
        out: PathBuf,
    },
    /// The list FFmpeg's concat reader wants.
    ConcatList {
        inputs: Vec<PathBuf>,
        into: PathBuf,
    },
    /// Sends the files to a device, which asks its user first.
    Send {
        peer: crate::local_send::Peer,
        /// The PIN the device asks for, once it has asked.
        pin: Option<Secret>,
        inputs: Vec<PathBuf>,
    },
}

/// A result in the staging folder, and the folder it is saved in when
/// nothing takes it: the one its original is in.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Output {
    pub staged: PathBuf,
    pub beside: PathBuf,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Plan {
    pub steps: Vec<Step>,
    pub outputs: Vec<Output>,
}

fn run<I, A>(program: &str, args: I) -> Step
where
    I: IntoIterator<Item = A>,
    A: Into<OsString>,
{
    Step::Run { program: program.into(), args: args.into_iter().map(Into::into).collect(), dir: None, stdout: None }
}

fn run_in<I, A>(dir: &Path, program: &str, args: I) -> Step
where
    I: IntoIterator<Item = A>,
    A: Into<OsString>,
{
    Step::Run {
        program: program.into(),
        args: args.into_iter().map(Into::into).collect(),
        dir: Some(dir.into()),
        stdout: None,
    }
}

/// `program FIXED... PATHS...`.
fn run_on(program: &str, fixed: &[&str], paths: &[&Path]) -> Step {
    let fixed = fixed.iter().map(OsString::from);
    run(program, fixed.chain(paths.iter().map(|path| path.as_os_str().to_os_string())))
}

fn parent_of(path: &Path) -> PathBuf {
    path.parent().map_or_else(|| PathBuf::from("/"), Path::to_path_buf)
}

/// The steps for a job, and what they make, in `stage`.
pub fn plan(job: &Job, stage: &Path, caps: &Caps) -> Result<Plan, String> {
    let first = job.inputs.first().ok_or("nothing to work on")?;
    let scratch = stage.join("tmp");
    let mut plan = Plan { steps: vec![Step::Mkdir(scratch.clone())], outputs: Vec::new() };
    // One result from everything dragged.
    let whole = |plan: &mut Plan, name: String| {
        let folder = stage.join("0");
        plan.steps.push(Step::Mkdir(folder.clone()));
        let staged = folder.join(name);
        plan.outputs.push(Output { staged: staged.clone(), beside: parent_of(first) });
        staged
    };
    let inputs: Vec<&Path> = job.inputs.iter().map(PathBuf::as_path).collect();
    let several = job.inputs.len() > 1;
    match &job.recipe {
        Recipe::Pack(kind) => {
            let stem = if several { "Archive".to_string() } else { stem_of(first) };
            let out = whole(&mut plan, format!("{stem}.{kind}"));
            plan.steps.extend(pack(kind, &inputs, &out));
        }
        Recipe::ImagesToPdf => {
            let out = whole(&mut plan, job.naming.name(first));
            if caps.has("img2pdf") {
                let mut args: Vec<OsString> = inputs.iter().map(|input| input.as_os_str().to_os_string()).collect();
                args.extend(["-o".into(), out.into_os_string()]);
                plan.steps.push(run("img2pdf", args));
            } else {
                let magick = caps.magick().ok_or("ImageMagick is not installed")?;
                let mut paths = inputs.clone();
                paths.push(&out);
                plan.steps.push(run_on(magick, &[], &paths));
            }
        }
        Recipe::Collage => {
            let out = whole(&mut plan, job.naming.name(first));
            let mut args: Vec<OsString> = inputs.iter().map(|input| input.as_os_str().to_os_string()).collect();
            args.extend(["-geometry", "1000x1000>+12+12", "-background", "white"].map(OsString::from));
            args.push(out.into_os_string());
            plan.steps.push(run("montage", args));
        }
        Recipe::PdfMerge => {
            let out = whole(&mut plan, job.naming.name(first));
            if caps.has("pdfunite") {
                let mut paths = inputs.clone();
                paths.push(&out);
                plan.steps.push(run_on("pdfunite", &[], &paths));
            } else {
                let mut args: Vec<OsString> = vec!["--empty".into(), "--pages".into()];
                args.extend(inputs.iter().map(|input| input.as_os_str().to_os_string()));
                args.extend(["--".into(), out.into_os_string()]);
                plan.steps.push(run("qpdf", args));
            }
        }
        Recipe::Join => {
            let out = whole(&mut plan, job.naming.name(first));
            let list = scratch.join("clips.txt");
            plan.steps.push(Step::ConcatList { inputs: job.inputs.clone(), into: list.clone() });
            let mut args: Vec<OsString> = FFMPEG_QUIET.iter().map(OsString::from).collect();
            args.extend(["-f", "concat", "-safe", "0", "-i"].map(OsString::from));
            args.push(list.into_os_string());
            args.extend(["-c:v", "libx264", "-crf", "20", "-c:a", "aac", "-b:a", "192k"].map(OsString::from));
            args.push(out.into_os_string());
            plan.steps.push(run("ffmpeg", args));
        }
        Recipe::Trash => plan.steps.push(run_on("gio", &["trash", "--"], &inputs)),
        Recipe::Send(peer, pin) => {
            plan.steps.push(Step::Send { peer: peer.clone(), pin: pin.clone(), inputs: job.inputs.clone() });
        }
        Recipe::MoveTo(folder) => {
            let mut taken = HashSet::new();
            for input in &inputs {
                let name = input.file_name().ok_or("a file without a name cannot be moved")?;
                let into = unique_in(folder, &name.to_string_lossy(), &mut taken);
                plan.steps.push(run_on("mv", &["-n", "--"], &[input, &into]));
            }
        }
        recipe => {
            for (index, input) in inputs.iter().enumerate() {
                let folder = stage.join(index.to_string());
                let scratch = scratch.join(index.to_string());
                plan.steps.extend([Step::Mkdir(folder.clone()), Step::Mkdir(scratch.clone())]);
                let out = folder.join(job.naming.name(input));
                plan.steps.extend(one(recipe, input, &out, &scratch, caps)?);
                plan.outputs.push(Output { staged: out, beside: parent_of(input) });
            }
        }
    }
    Ok(plan)
}

const FFMPEG_QUIET: [&str; 5] = ["-nostdin", "-hide_banner", "-loglevel", "error", "-y"];

fn ffmpeg(input: &Path, args: &[&str], out: &Path) -> Step {
    let mut all: Vec<OsString> = FFMPEG_QUIET.iter().map(OsString::from).collect();
    all.extend(["-i".into(), input.as_os_str().to_os_string()]);
    all.extend(args.iter().map(OsString::from));
    all.push(out.as_os_str().to_os_string());
    run("ffmpeg", all)
}

/// LibreOffice writes `<name>.<extension>` into a folder; that is then
/// given the name wanted. A profile of the job's own keeps it apart from a
/// LibreOffice that is open.
fn office(
    caps: &Caps,
    input: &Path,
    filter: &str,
    infilter: Option<&str>,
    scratch: &Path,
    out: &Path,
) -> Result<Vec<Step>, String> {
    let program = caps.office().ok_or("LibreOffice is not installed")?;
    let mut args: Vec<OsString> = vec![
        format!("-env:UserInstallation=file://{}", scratch.join("office-profile").display()).into(),
        "--headless".into(),
    ];
    if let Some(infilter) = infilter {
        args.push(format!("--infilter={infilter}").into());
    }
    args.extend(["--convert-to".into(), filter.into(), "--outdir".into(), scratch.as_os_str().to_os_string()]);
    args.push(input.as_os_str().to_os_string());
    let extension = filter.split(':').next().unwrap_or(filter);
    let stem = input.file_stem().map(|stem| stem.to_string_lossy().into_owned()).unwrap_or_default();
    let written = scratch.join(format!("{stem}.{extension}"));
    Ok(vec![run(program, args), Step::Rename { from: written, into: out.into() }])
}

fn pandoc(input: &Path, out: &Path, target: &str) -> Step {
    let mut args: Vec<OsString> = vec![input.as_os_str().to_os_string(), "-o".into(), out.as_os_str().to_os_string()];
    if extension(input) == "txt" {
        args.extend(["-f".into(), "markdown".into()]);
    }
    match target {
        "txt" => args.extend(["-t", "plain", "--wrap=none"].map(OsString::from)),
        "md" => args.extend(["-t", "gfm", "--wrap=none"].map(OsString::from)),
        "html" | "epub" => args.push("--standalone".into()),
        _ => {}
    }
    run("pandoc", args)
}

/// The steps that make `out` from one `input`.
fn one(recipe: &Recipe, input: &Path, out: &Path, scratch: &Path, caps: &Caps) -> Result<Vec<Step>, String> {
    let source = extension(input);
    Ok(match recipe {
        Recipe::Magick(args) => {
            let magick = caps.magick().ok_or("ImageMagick is not installed")?;
            let mut all: Vec<OsString> = vec![input.as_os_str().to_os_string()];
            all.extend(args.iter().map(OsString::from));
            all.push(out.as_os_str().to_os_string());
            vec![run(magick, all)]
        }
        Recipe::Ffmpeg { args, .. } => vec![ffmpeg(input, args, out)],
        Recipe::Office { filter, infilter } => office(caps, input, filter, *infilter, scratch, out)?,
        Recipe::Document(target) => {
            let pandoc_reads = PANDOC_READS.contains(&source.as_str());
            match *target {
                "pdf" if OFFICE_TEXT.contains(&source.as_str()) => {
                    office(caps, input, "pdf:writer_pdf_Export", None, scratch, out)?
                }
                "pdf" => {
                    let between = scratch.join("document.odt");
                    let mut steps = vec![pandoc(input, &between, "odt")];
                    steps.extend(office(caps, &between, "pdf:writer_pdf_Export", None, scratch, out)?);
                    steps
                }
                target if pandoc_reads => vec![pandoc(input, out, target)],
                "docx" => office(caps, input, "docx:MS Word 2007 XML", None, scratch, out)?,
                target => {
                    let between = scratch.join("document.docx");
                    let mut steps = office(caps, input, "docx:MS Word 2007 XML", None, scratch, &between)?;
                    steps.push(pandoc(&between, out, target));
                    steps
                }
            }
        }
        Recipe::Pages { format, dpi } => {
            let mut steps = Vec::new();
            let pdf = if source == "pdf" {
                input.to_path_buf()
            } else {
                let pdf = scratch.join("pages.pdf");
                steps.extend(office(caps, input, "pdf", None, scratch, &pdf)?);
                pdf
            };
            steps.push(Step::Mkdir(out.into()));
            let mut args: Vec<OsString> = vec!["-r".into(), dpi.to_string().into(), format!("-{format}").into()];
            args.extend([pdf.into_os_string(), out.join("page").into_os_string()]);
            steps.push(run("pdftoppm", args));
            steps
        }
        Recipe::PdfText("txt") => vec![run_on("pdftotext", &["-layout"], &[input, out])],
        Recipe::PdfText(target) => {
            let text = scratch.join("text.txt");
            vec![run_on("pdftotext", &[], &[input, &text]), pandoc(&text, out, target)]
        }
        Recipe::PdfTables(target) => {
            let words = scratch.join("words.tsv");
            let mut steps = vec![run_on("pdftotext", &["-tsv"], &[input, &words])];
            if *target == "csv" {
                steps.push(Step::PdfTables { from: words, into: out.into() });
            } else {
                let table = scratch.join("tables.csv");
                steps.push(Step::PdfTables { from: words, into: table.clone() });
                // English numbers, whatever the language of the desktop.
                let infilter = "Text - txt - csv (StarCalc):44,34,76,1,,1033,false,true";
                steps.extend(office(caps, &table, "xlsx:Calc MS Excel 2007 XML", Some(infilter), scratch, out)?);
            }
            steps
        }
        Recipe::Sheet(target) => {
            let mut steps = Vec::new();
            // Tab-separated out of LibreOffice, so commas in cells are no trouble.
            let (table, delimiter) = match source.as_str() {
                "csv" => (input.to_path_buf(), b','),
                "tsv" => (input.to_path_buf(), b'\t'),
                _ => {
                    let table = scratch.join("sheet.csv");
                    let filter = "csv:Text - txt - csv (StarCalc):9,34,76,1,,0,false,true";
                    steps.extend(office(caps, input, filter, None, scratch, &table)?);
                    (table, b'\t')
                }
            };
            match *target {
                "tsv" if delimiter == b'\t' && table != input => {
                    steps.push(Step::Rename { from: table, into: out.into() });
                }
                "tsv" => steps.extend(office(
                    caps,
                    input,
                    "csv:Text - txt - csv (StarCalc):9,34,76,1,,0,false,true",
                    None,
                    scratch,
                    out,
                )?),
                target => steps.push(Step::Table { from: table, into: out.into(), delimiter, json: target == "json" }),
            }
            steps
        }
        Recipe::SubtitleText => vec![Step::SubtitleText { from: input.into(), into: out.into() }],
        Recipe::Unpack => {
            let mut steps = vec![Step::Mkdir(out.into())];
            steps.push(unpack(&source, input, out));
            steps
        }
        Recipe::Repack(kind) => {
            let contents = scratch.join("contents");
            vec![Step::Mkdir(contents.clone()), unpack(&source, input, &contents), pack_folder(kind, &contents, out)]
        }
        Recipe::Ocr => vec![run_on("tesseract", &[], &[input, &out.with_extension("")])],
        Recipe::Cutout => vec![run_on("rembg", &["i"], &[input, out])],
        Recipe::PdfSplit => {
            let pages = out.join("page-%d.pdf");
            let split = if caps.has("pdfseparate") {
                run_on("pdfseparate", &[], &[input, &pages])
            } else {
                run_on("qpdf", &["--split-pages"], &[input, &pages])
            };
            vec![Step::Mkdir(out.into()), split]
        }
        Recipe::PdfCompress("lossless") => {
            let fixed = ["--object-streams=generate", "--recompress-flate", "--compression-level=9"];
            vec![run_on("qpdf", &fixed, &[input, out])]
        }
        Recipe::PdfCompress(setting) => {
            let mut args: Vec<OsString> =
                ["-sDEVICE=pdfwrite", "-dNOPAUSE", "-dBATCH", "-dQUIET", "-dSAFER"].map(OsString::from).into();
            args.push(format!("-dPDFSETTINGS={setting}").into());
            let mut target = OsString::from("-sOutputFile=");
            target.push(out);
            args.extend([target, input.as_os_str().to_os_string()]);
            vec![run("gs", args)]
        }
        Recipe::PdfRotate(angle) => {
            let rotate = format!("--rotate={angle}");
            vec![run_on("qpdf", &[&rotate], &[input, out])]
        }
        Recipe::PdfPages(pages) => vec![Step::PdfPages { input: input.into(), out: out.into(), pages: pages.clone() }],
        Recipe::PdfSearchable => vec![run_on("ocrmypdf", &["--skip-text"], &[input, out])],
        Recipe::PdfProtect(password) | Recipe::PdfUnlock(password) => {
            let arguments = scratch.join("qpdf-arguments");
            let mut argument = OsString::from("@");
            argument.push(&arguments);
            vec![
                Step::QpdfArguments {
                    into: arguments,
                    password: password.clone(),
                    protect: matches!(recipe, Recipe::PdfProtect(_)),
                    input: input.into(),
                    out: out.into(),
                },
                run("qpdf", [argument]),
            ]
        }
        Recipe::Strip => match Media::from_path(input) {
            Media::Sound => {
                vec![ffmpeg(input, &["-map", "0", "-map_metadata", "-1", "-map_chapters", "-1", "-c", "copy"], out)]
            }
            Media::Pdf => {
                // ExifTool only hides a PDF's old metadata; rewriting the
                // file with qpdf drops it for good.
                let between = scratch.join("stripped.pdf");
                vec![
                    run_on("exiftool", &["-q", "-all:all=", "-o"], &[&between, input]),
                    run_on("qpdf", &["--linearize"], &[&between, out]),
                ]
            }
            Media::Image if !caps.has("exiftool") => {
                let magick = caps.magick().ok_or("ImageMagick is not installed")?;
                let mut all = vec![input.as_os_str().to_os_string(), "-strip".into()];
                all.push(out.as_os_str().to_os_string());
                vec![run(magick, all)]
            }
            Media::Image | Media::Other => vec![run_on("exiftool", &["-q", "-all=", "-o"], &[out, input])],
        },
        Recipe::Segments(seconds) => {
            let written = extension_as_written(input);
            let parts = out.join(format!("part-%03d.{written}"));
            let seconds = seconds.to_string();
            let args =
                ["-map", "0", "-c", "copy", "-f", "segment", "-segment_time", &seconds, "-reset_timestamps", "1"];
            vec![Step::Mkdir(out.into()), ffmpeg(input, &args, &parts)]
        }
        Recipe::VideoCrop(region) => {
            let args = crate::video_region::crop_args(*region);
            vec![ffmpeg(input, &args.iter().map(String::as_str).collect::<Vec<_>>(), out)]
        }
        Recipe::VideoRedact(regions) if regions.is_empty() => return Err("no area to hide was given".into()),
        Recipe::VideoRedact(regions) => {
            let args = crate::video_region::redact_args(regions);
            vec![ffmpeg(input, &args.iter().map(String::as_str).collect::<Vec<_>>(), out)]
        }
        Recipe::Trim(span) => vec![run("ffmpeg", crate::media::trim_args(input, *span, out))],
        Recipe::Bleep { span, tone } => vec![run("ffmpeg", crate::media::cover_args(input, *span, *tone, out))],
        Recipe::Pack(_)
        | Recipe::ImagesToPdf
        | Recipe::Collage
        | Recipe::PdfMerge
        | Recipe::Join
        | Recipe::Trash
        | Recipe::Send(..)
        | Recipe::MoveTo(_) => return Err("this action works on everything dragged at once".into()),
    })
}

fn tar_flag(kind: &str) -> Option<&'static str> {
    match kind {
        "tar.gz" => Some("-z"),
        "tar.bz2" => Some("-j"),
        "tar.xz" => Some("-J"),
        _ => None,
    }
}

/// Everything dragged into one archive, each item under its own name.
fn pack(kind: &str, inputs: &[&Path], out: &Path) -> Vec<Step> {
    let named = |input: &Path| input.file_name().map(std::ffi::OsStr::to_os_string).unwrap_or_default();
    if kind == "zip" {
        // zip adds to an archive that exists, so items from several folders
        // go in one at a time, each from its own folder.
        return inputs
            .iter()
            .map(|input| {
                let args = [OsString::from("-r"), "-q".into(), out.as_os_str().to_os_string(), named(input)];
                run_in(&parent_of(input), "zip", args)
            })
            .collect();
    }
    let mut args: Vec<OsString> = vec!["-c".into()];
    args.extend(tar_flag(kind).map(OsString::from));
    args.extend(["-f".into(), out.as_os_str().to_os_string()]);
    for input in inputs {
        args.extend(["-C".into(), parent_of(input).into_os_string(), named(input)]);
    }
    vec![run("tar", args)]
}

/// A folder's contents as an archive.
fn pack_folder(kind: &str, folder: &Path, out: &Path) -> Step {
    if kind == "zip" {
        return run_in(folder, "zip", [OsString::from("-r"), "-q".into(), out.as_os_str().to_os_string(), ".".into()]);
    }
    let mut args: Vec<OsString> = vec!["-c".into()];
    args.extend(tar_flag(kind).map(OsString::from));
    args.extend(["-f".into(), out.as_os_str().to_os_string(), "-C".into(), folder.as_os_str().to_os_string()]);
    args.push(".".into());
    run("tar", args)
}

fn unpack(source: &str, input: &Path, into: &Path) -> Step {
    match packed(source, input) {
        Packed::Zip => run_on("unzip", &["-q"], &[input, Path::new("-d"), into]),
        Packed::Tar => run_on("tar", &["-x", "-f"], &[input, Path::new("-C"), into]),
        Packed::Stream(tool) => {
            let name = input.file_stem().map_or_else(|| OsString::from("unpacked"), std::ffi::OsStr::to_os_string);
            Step::Run {
                program: tool.into(),
                args: vec!["-d".into(), "-c".into(), input.as_os_str().to_os_string()],
                dir: None,
                stdout: Some(into.join(name)),
            }
        }
        Packed::SevenZip => {
            let mut target = OsString::from("-o");
            target.push(into);
            run("7z", [OsString::from("x"), "-y".into(), target, input.as_os_str().to_os_string()])
        }
    }
}

/// A name in `folder` that nothing has: `name.ext`, then `name 2.ext`.
/// `taken` holds what this job gave out already.
pub fn unique_in(folder: &Path, name: &str, taken: &mut HashSet<PathBuf>) -> PathBuf {
    let path = Path::new(name);
    let (stem, ending) = match name.to_ascii_lowercase() {
        lower if [".tar.gz", ".tar.bz2", ".tar.xz"].iter().any(|ending| lower.ends_with(ending)) => {
            let cut = lower.rfind(".tar.").unwrap_or(name.len());
            (name[..cut].to_string(), name[cut..].to_string())
        }
        _ => match (path.file_stem(), path.extension()) {
            (Some(stem), Some(extension)) => {
                (stem.to_string_lossy().into_owned(), format!(".{}", extension.to_string_lossy()))
            }
            _ => (name.to_string(), String::new()),
        },
    };
    let mut candidate = folder.join(name);
    let mut number = 2;
    while candidate.symlink_metadata().is_ok() || taken.contains(&candidate) {
        candidate = folder.join(format!("{stem} {number}{ending}"));
        number += 1;
    }
    taken.insert(candidate.clone());
    candidate
}

/// Moves staged results beside their originals, under names nothing has.
/// Returns where each went.
pub fn place(outputs: &[Output]) -> Result<Vec<PathBuf>, String> {
    let mut taken = HashSet::new();
    let mut placed = Vec::new();
    for output in outputs {
        let name = output.staged.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
        let into = unique_in(&output.beside, &name, &mut taken);
        if std::fs::rename(&output.staged, &into).is_err() {
            // Another filesystem: mv copies and removes.
            let moved = Command::new("mv").arg("--").arg(&output.staged).arg(&into).stdin(Stdio::null()).output();
            match moved {
                Ok(done) if done.status.success() => {}
                Ok(done) => return Err(last_line(&String::from_utf8_lossy(&done.stderr))),
                Err(error) => return Err(error.to_string()),
            }
        }
        placed.push(into);
    }
    Ok(placed)
}

/// How a job ended.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// The results, still in the staging folder.
    Done(Vec<Output>),
    Failed(String),
    Cancelled,
}

/// A running job's stop button.
#[derive(Clone, Default)]
pub struct Handle {
    cancelled: Arc<AtomicBool>,
    child: Arc<Mutex<Option<Child>>>,
    /// The programs it runs stay in this program's own process group, for
    /// whoever started this program to end them all with it.
    shared_group: bool,
}

impl Handle {
    /// A handle whose programs stay in this program's process group: for
    /// the `tileception-files` program, which is ended as a group.
    pub fn in_this_group() -> Handle {
        Handle { shared_group: true, ..Handle::default() }
    }

    /// A handle on a program that was started in a group of its own.
    pub(crate) fn holding(child: Child) -> Handle {
        Handle { child: Arc::new(Mutex::new(Some(child))), ..Handle::default() }
    }

    pub fn cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    /// Waits for the program this is a handle on, where `cancel` can still
    /// reach it. Whether it ended well.
    pub(crate) fn wait(&self) -> Result<bool, String> {
        loop {
            {
                let mut slot = self.child.lock().map_err(|_| "the job's state is broken")?;
                let Some(child) = slot.as_mut() else { return Err("the program went missing".into()) };
                match child.try_wait() {
                    Ok(Some(status)) => {
                        *slot = None;
                        return Ok(status.success());
                    }
                    Ok(None) => {}
                    Err(error) => return Err(error.to_string()),
                }
            }
            std::thread::sleep(Duration::from_millis(30));
        }
    }

    /// Stops the job: the program it is running is ended with what that
    /// started, and no further step begins.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        if let Ok(mut child) = self.child.lock()
            && let Some(child) = child.as_mut()
        {
            if self.shared_group {
                let _ = child.kill();
            } else {
                end_group(child);
            }
        }
    }
}

/// Ends a program and what it started (LibreOffice's launcher starts the
/// real one), which run in a process group of their own.
fn end_group(child: &mut Child) {
    #[allow(unsafe_code, reason = "signals a process group, which std cannot")]
    // SAFETY: kill only sends a signal; the group is the child's own, made
    // for it at spawn, and the child has not been waited for, so its id is
    // still its own.
    unsafe {
        libc::kill(-(child.id() as libc::pid_t), libc::SIGTERM);
    }
    let _ = child.kill();
}

/// Leaves in `stage` only what a finished job made: nothing at all of one
/// that made no file or did not finish.
pub fn tidy_stage(stage: &Path, outcome: &Outcome) {
    if matches!(outcome, Outcome::Done(outputs) if !outputs.is_empty()) {
        let _ = std::fs::remove_dir_all(stage.join("tmp"));
    } else {
        let _ = std::fs::remove_dir_all(stage);
    }
}

/// Runs a job on a thread of its own, in `stage`, and calls `done` there
/// with how it ended. A job that did not finish leaves `stage` removed.
pub fn start(job: Job, stage: PathBuf, done: impl FnOnce(Outcome) + Send + 'static) -> Handle {
    let handle = Handle::default();
    let thread_handle = handle.clone();
    let spawned = std::thread::Builder::new().name("tileception-file-action".into()).spawn(move || {
        let outcome = carry_out(&job, &stage, &thread_handle);
        tidy_stage(&stage, &outcome);
        done(outcome);
    });
    if let Err(error) = spawned {
        tracing::error!("file actions: cannot start a job: {error}");
    }
    handle
}

/// Runs a job to its end on this thread, in `stage`.
pub fn carry_out(job: &Job, stage: &Path, handle: &Handle) -> Outcome {
    let caps = Caps::current();
    let plan = match plan(job, stage, &caps) {
        Ok(plan) => plan,
        Err(reason) => return Outcome::Failed(reason),
    };
    if let Err(error) = std::fs::create_dir_all(stage) {
        return Outcome::Failed(format!("cannot make {}: {error}", stage.display()));
    }
    let log = stage.join("errors.log");
    for step in &plan.steps {
        if handle.cancelled.load(Ordering::SeqCst) {
            return Outcome::Cancelled;
        }
        if let Err(reason) = take(step, &log, handle) {
            return if handle.cancelled.load(Ordering::SeqCst) { Outcome::Cancelled } else { Outcome::Failed(reason) };
        }
    }
    let _ = std::fs::remove_file(&log);
    if let Some(lost) = plan.outputs.iter().find(|output| !made(&output.staged)) {
        let name = lost.staged.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
        return Outcome::Failed(format!("{name} was not made"));
    }
    Outcome::Done(plan.outputs)
}

/// Whether a result is there: a file, or a folder with something in it.
fn made(path: &Path) -> bool {
    if path.is_dir() {
        return std::fs::read_dir(path).is_ok_and(|mut entries| entries.next().is_some());
    }
    path.is_file()
}

fn take(step: &Step, log: &Path, handle: &Handle) -> Result<(), String> {
    let failed = |error: std::io::Error| error.to_string();
    match step {
        Step::Mkdir(folder) => std::fs::create_dir_all(folder).map_err(failed),
        Step::Rename { from, into } => {
            std::fs::rename(from, into).map_err(|error| format!("{} was not made ({error})", display_name(from)))
        }
        Step::SubtitleText { from, into } => {
            let text = std::fs::read_to_string(from).map_err(failed)?;
            std::fs::write(into, subtitle_text(&text)).map_err(failed)
        }
        Step::Table { from, into, delimiter, json } => {
            let text = std::fs::read_to_string(from).map_err(failed)?;
            let rows = parse_table(&text, *delimiter);
            std::fs::write(into, if *json { table_json(&rows) } else { table_markdown(&rows) }).map_err(failed)
        }
        Step::PdfPages { input, out, pages } => {
            let name = display_name(input);
            let range = pages.range(page_count(input)?).map_err(|why| format!("{name} {why}"))?;
            run_program("qpdf", &pages_arguments(input, out, &range), None, None, log, handle)?;
            if page_count(out)? == 0 {
                return Err(format!("{range} leaves no pages of {name}"));
            }
            Ok(())
        }
        Step::PdfTables { from, into } => {
            let text = std::fs::read_to_string(from).map_err(failed)?;
            std::fs::write(into, crate::pdf_tables::tables_csv(&text)?).map_err(failed)
        }
        Step::QpdfArguments { into, password, protect, input, out } => {
            use std::os::unix::fs::OpenOptionsExt;
            let (input, out) = (input.to_string_lossy(), out.to_string_lossy());
            let Secret(password) = password;
            // One argument into a line.
            let lines = if *protect {
                format!("--encrypt\n{password}\n{password}\n256\n--\n{input}\n{out}\n")
            } else {
                format!("--password={password}\n--decrypt\n{input}\n{out}\n")
            };
            let mut file =
                std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(into).map_err(failed)?;
            file.write_all(lines.as_bytes()).map_err(failed)
        }
        Step::ConcatList { inputs, into } => {
            let mut list = String::new();
            for input in inputs {
                list.push_str(&format!("file '{}'\n", input.to_string_lossy().replace('\'', "'\\''")));
            }
            std::fs::write(into, list).map_err(failed)
        }
        Step::Send { peer, pin, inputs } => {
            let pin = pin.as_ref().map(|pin| pin.0.as_str());
            // Without openssl there is no certificate to show: devices
            // with an older LocalSend take the files all the same.
            let identity = crate::local_receive::Identity::load_or_make(&crate::local_receive::identity_folder()).ok();
            crate::local_send::send(peer, pin, identity.as_ref(), inputs, &|| handle.cancelled()).map(|_| ())
        }
        Step::Run { program, args, dir, stdout } => {
            run_program(program, args, dir.as_deref(), stdout.as_deref(), log, handle)
        }
    }
}

/// How many pages qpdf finds in a PDF.
fn page_count(pdf: &Path) -> Result<u32, String> {
    let counted = Command::new("qpdf")
        .arg("--show-npages")
        .arg(pdf)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("cannot run qpdf: {error}"))?;
    let said = String::from_utf8_lossy(&counted.stdout);
    match said.trim().parse() {
        Ok(count) if counted.status.success() => Ok(count),
        _ => Err(match last_line(&String::from_utf8_lossy(&counted.stderr)).as_str() {
            "" => format!("qpdf cannot count the pages of {}", display_name(pdf)),
            line => format!("qpdf: {line}"),
        }),
    }
}

/// Runs a program to its end, where a cancelled job can end it. What it
/// says on standard error is the reason when it fails.
fn run_program(
    program: &str,
    args: &[OsString],
    dir: Option<&Path>,
    stdout: Option<&Path>,
    log: &Path,
    handle: &Handle,
) -> Result<(), String> {
    let failed = |error: std::io::Error| error.to_string();
    use std::os::unix::process::CommandExt;
    let errors = std::fs::File::create(log).map_err(failed)?;
    let mut command = Command::new(program);
    command.args(args).stdin(Stdio::null()).stderr(errors);
    if !handle.shared_group {
        command.process_group(0);
    }
    match stdout {
        Some(path) => command.stdout(std::fs::File::create(path).map_err(failed)?),
        None => command.stdout(Stdio::null()),
    };
    if let Some(dir) = dir {
        command.current_dir(dir);
    }
    let child = command.spawn().map_err(|error| format!("cannot run {program}: {error}"))?;
    *handle.child.lock().map_err(|_| "the job's state is broken")? = Some(child);
    let status = loop {
        std::thread::sleep(Duration::from_millis(30));
        let mut slot = handle.child.lock().map_err(|_| "the job's state is broken")?;
        let Some(child) = slot.as_mut() else { return Err("the program went missing".into()) };
        match child.try_wait() {
            Ok(Some(status)) => {
                *slot = None;
                break status;
            }
            Ok(None) => {}
            Err(error) => return Err(error.to_string()),
        }
    };
    if status.success() {
        return Ok(());
    }
    let said = std::fs::read_to_string(log).unwrap_or_default();
    let said = last_line(&said);
    Err(if said.is_empty() { format!("{program} failed") } else { format!("{program}: {said}") })
}

fn display_name(path: &Path) -> String {
    path.file_name().map_or_else(|| path.display().to_string(), |name| name.to_string_lossy().into_owned())
}

/// The last thing a program said, cut to a notification's length.
fn last_line(text: &str) -> String {
    let line = text.lines().map(str::trim).rfind(|line| !line.is_empty()).unwrap_or("");
    let mut short: String = line.chars().take(200).collect();
    if line.chars().count() > 200 {
        short.push('\u{2026}');
    }
    short
}

/// What subtitles say, without cue numbers, timings and markup.
pub fn subtitle_text(subtitles: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    let mut skipping_block = false;
    let source: Vec<&str> = subtitles.lines().map(|line| line.trim_start_matches('\u{feff}').trim()).collect();
    for (index, line) in source.iter().enumerate() {
        if line.is_empty() {
            skipping_block = false;
            if lines.last().is_some_and(|last| !last.is_empty()) {
                lines.push(String::new());
            }
            continue;
        }
        let heading = ["WEBVTT", "NOTE", "STYLE", "REGION"].iter().any(|word| line.starts_with(word));
        if heading && (index == 0 || source[index - 1].is_empty()) {
            skipping_block = true;
        }
        let timing = line.contains("-->");
        // A cue's number or name is the line before its timing.
        let before_timing = source.get(index + 1).is_some_and(|next| next.contains("-->"));
        if skipping_block || timing || before_timing {
            continue;
        }
        let mut plain = String::new();
        let mut in_tag = false;
        for character in line.chars() {
            match character {
                '<' => in_tag = true,
                '>' if in_tag => in_tag = false,
                other if !in_tag => plain.push(other),
                _ => {}
            }
        }
        // Lines that only repeat the one before (rolling captions) say it once.
        if !plain.is_empty() && lines.iter().rfind(|line| !line.is_empty()) != Some(&plain) {
            lines.push(plain);
        }
    }
    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    let mut text = lines.join("\n");
    text.push('\n');
    text
}

/// The rows of a delimited table, with quoted cells as spreadsheets write them.
pub fn parse_table(text: &str, delimiter: u8) -> Vec<Vec<String>> {
    let delimiter = char::from(delimiter);
    let mut rows = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut cell = String::new();
    let mut quoted = false;
    let mut characters = text.trim_start_matches('\u{feff}').chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            '"' if quoted && characters.peek() == Some(&'"') => {
                cell.push('"');
                characters.next();
            }
            '"' if quoted => quoted = false,
            '"' if cell.is_empty() => quoted = true,
            other if other == delimiter && !quoted => row.push(std::mem::take(&mut cell)),
            '\r' if !quoted => {}
            '\n' if !quoted => {
                row.push(std::mem::take(&mut cell));
                rows.push(std::mem::take(&mut row));
            }
            other => cell.push(other),
        }
    }
    if !cell.is_empty() || !row.is_empty() {
        row.push(cell);
        rows.push(row);
    }
    // Blank lines at the end are no rows.
    while rows.last().is_some_and(|row| row.iter().all(String::is_empty)) {
        rows.pop();
    }
    rows
}

/// A table for Markdown, the first row its heading.
pub fn table_markdown(rows: &[Vec<String>]) -> String {
    let width = rows.iter().map(Vec::len).max().unwrap_or(0);
    let line = |row: &[String]| {
        let cells = (0..width).map(|column| {
            row.get(column).map(|cell| cell.replace('|', "\\|").replace('\n', "<br>")).unwrap_or_default()
        });
        format!("| {} |\n", cells.collect::<Vec<_>>().join(" | "))
    };
    let mut table = String::new();
    let Some((heading, body)) = rows.split_first() else { return table };
    table.push_str(&line(heading));
    table.push_str(&format!("|{}\n", " --- |".repeat(width)));
    for row in body {
        table.push_str(&line(row));
    }
    table
}

/// A table as a JSON list, one object per row under the first row's names.
/// Numbers stay numbers and empty cells are null.
pub fn table_json(rows: &[Vec<String>]) -> String {
    let quote = |text: &str| serde_json::Value::String(text.into()).to_string();
    let Some((heading, body)) = rows.split_first() else { return "[]\n".into() };
    let mut seen = HashSet::new();
    let names: Vec<String> = heading
        .iter()
        .enumerate()
        .map(|(column, name)| {
            let name = if name.trim().is_empty() { format!("column{}", column + 1) } else { name.trim().to_string() };
            if seen.insert(name.clone()) { name } else { format!("{name}{}", column + 1) }
        })
        .collect();
    let mut json = String::from("[\n");
    for (index, row) in body.iter().enumerate() {
        let cells = names.iter().enumerate().map(|(column, name)| {
            let cell = row.get(column).map_or("", String::as_str);
            let number = cell.parse::<f64>().ok().filter(|number| number.is_finite());
            // "007" and "+31" are text that happens to be digits.
            let plain = cell.trim_start_matches('-');
            let written_as_number = !plain.starts_with('+')
                && !(plain.len() > 1 && plain.starts_with('0') && !plain.starts_with("0."))
                && plain.chars().all(|character| character.is_ascii_digit() || character == '.');
            let value = match number {
                _ if cell.is_empty() => "null".to_string(),
                Some(_) if written_as_number => cell.to_string(),
                _ => quote(cell),
            };
            format!("{}: {value}", quote(name))
        });
        json.push_str(&format!("  {{{}}}", cells.collect::<Vec<_>>().join(", ")));
        json.push_str(if index + 1 < body.len() { ",\n" } else { "\n" });
    }
    json.push_str("]\n");
    json
}

/// A list of files as the clipboard and drops carry it.
pub fn uri_list(paths: &[PathBuf]) -> String {
    let mut list = String::new();
    for path in paths {
        list.push_str(&crate::file_uri(path));
        list.push_str("\r\n");
    }
    list
}

/// Writes bytes to a program that asked for them, without holding up the
/// event loop on a slow reader.
pub fn serve(pipe: std::os::fd::OwnedFd, bytes: Vec<u8>) {
    let spawned = std::thread::Builder::new().name("tileception-file-serve".into()).spawn(move || {
        let mut pipe = std::fs::File::from(pipe);
        let _ = pipe.write_all(&bytes);
    });
    if let Err(error) = spawned {
        tracing::warn!("file actions: cannot hand over the files: {error}");
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "tests unwrap their setup")]
mod tests {
    use super::*;

    fn job(recipe: Recipe, naming: Naming, inputs: &[&str]) -> Job {
        Job {
            action: "test:test".into(),
            recipe,
            naming,
            inputs: inputs.iter().map(PathBuf::from).collect(),
            label: "Test".into(),
        }
    }

    fn programs(plan: &Plan) -> Vec<&str> {
        plan.steps
            .iter()
            .filter_map(|step| match step {
                Step::Run { program, .. } => Some(program.as_str()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn results_are_named_after_their_originals() {
        let photo = Path::new("/home/robin/Pictures/Holiday.JPG");
        assert_eq!(Naming::Format("webp").name(photo), "Holiday.webp");
        assert_eq!(Naming::Copy("rotated", None).name(photo), "Holiday rotated.JPG");
        assert_eq!(Naming::Copy("text", Some("txt")).name(photo), "Holiday text.txt");
        assert_eq!(Naming::Folder("pages").name(Path::new("/tmp/report.v2.pdf")), "report.v2 pages");
        assert_eq!(Naming::Folder("unpacked").name(Path::new("/tmp/site.tar.gz")), "site unpacked");
    }

    #[test]
    fn each_file_gets_its_own_result_beside_it() {
        let job = job(Recipe::Magick(&["-rotate", "90"]), Naming::Copy("rotated", None), &["/a/one.png", "/b/one.png"]);
        let plan = plan(&job, Path::new("/stage"), &Caps::everything()).unwrap();
        let outputs: Vec<_> =
            plan.outputs.iter().map(|output| (output.staged.as_path(), output.beside.as_path())).collect();
        assert_eq!(
            outputs,
            vec![
                (Path::new("/stage/0/one rotated.png"), Path::new("/a")),
                (Path::new("/stage/1/one rotated.png"), Path::new("/b")),
            ]
        );
        assert_eq!(programs(&plan), vec!["magick", "magick"]);
        let Some(Step::Run { args, .. }) = plan.steps.iter().find(|step| matches!(step, Step::Run { .. })) else {
            panic!("no program is run");
        };
        assert_eq!(args, &["/a/one.png", "-rotate", "90", "/stage/0/one rotated.png"].map(OsString::from));
    }

    #[test]
    fn documents_take_the_route_their_format_needs() {
        let caps = Caps::everything();
        let route = |input: &str, target: &'static str| {
            let job = job(Recipe::Document(target), Naming::Format(target), &[input]);
            programs(&plan(&job, Path::new("/stage"), &caps).unwrap()).join(" ")
        };
        assert_eq!(route("/d/notes.md", "docx"), "pandoc");
        assert_eq!(route("/d/letter.docx", "pdf"), "soffice");
        assert_eq!(route("/d/notes.md", "pdf"), "pandoc soffice");
        assert_eq!(route("/d/old.doc", "docx"), "soffice");
        assert_eq!(route("/d/old.doc", "md"), "soffice pandoc");
    }

    #[test]
    fn missing_helpers_are_named() {
        let nothing = Caps::nothing();
        let inputs = vec![PathBuf::from("/v/clip.mov")];
        let video = Recipe::Ffmpeg { args: &[], encoders: &["libx264"] };
        assert_eq!(video.missing(&inputs, Naming::Format("mp4"), &nothing).as_deref(), Some("Needs FFmpeg"));
        let mut some = Caps::nothing();
        some.tools.insert("ffmpeg".into());
        some.encoders.insert("aac".into());
        assert_eq!(
            video.missing(&inputs, Naming::Format("mp4"), &some).as_deref(),
            Some("This FFmpeg has no libx264 encoder")
        );
        assert_eq!(video.missing(&inputs, Naming::Format("mp4"), &Caps::everything()), None);
        // Tables that are text already need no spreadsheet program.
        let sheet = Recipe::Sheet("json");
        assert_eq!(sheet.missing(&[PathBuf::from("/t/a.csv")], Naming::Format("json"), &nothing), None);
        let needs = sheet.missing(&[PathBuf::from("/t/a.xlsx")], Naming::Format("json"), &nothing);
        assert_eq!(needs.as_deref(), Some("Needs LibreOffice"));
        // PDF tables need poppler, and LibreOffice only for a workbook.
        let tables =
            |target| Recipe::PdfTables(target).missing(&[PathBuf::from("/t/a.pdf")], Naming::Format(target), &some);
        assert_eq!(tables("xlsx").as_deref(), Some("Needs poppler-utils"));
        let mut poppler = Caps::nothing();
        poppler.tools.insert("pdftotext".into());
        let tables =
            |target| Recipe::PdfTables(target).missing(&[PathBuf::from("/t/a.pdf")], Naming::Format(target), &poppler);
        assert_eq!(tables("csv"), None);
        assert_eq!(tables("xlsx").as_deref(), Some("Needs LibreOffice"));
    }

    #[test]
    fn archives_are_read_by_what_they_are() {
        assert_eq!(packed("gz", Path::new("/a/site.tar.gz")), Packed::Tar);
        assert_eq!(packed("gz", Path::new("/a/log.gz")), Packed::Stream("gzip"));
        assert_eq!(packed("tgz", Path::new("/a/site.tgz")), Packed::Tar);
        assert_eq!(packed("rar", Path::new("/a/old.rar")), Packed::SevenZip);
        let several = job(Recipe::Pack("tar.gz"), Naming::Format("tar.gz"), &["/a/one.txt", "/b/two"]);
        let plan = plan(&several, Path::new("/stage"), &Caps::everything()).unwrap();
        assert_eq!(plan.outputs[0].staged, Path::new("/stage/0/Archive.tar.gz"));
        let Some(Step::Run { args, .. }) = plan.steps.last() else { panic!("no program is run") };
        let expected = ["-c", "-z", "-f", "/stage/0/Archive.tar.gz", "-C", "/a", "one.txt", "-C", "/b", "two"];
        assert_eq!(args, &expected.map(OsString::from));
    }

    #[test]
    fn names_that_exist_are_stepped_past() {
        let folder = std::env::temp_dir().join(format!("tileception-unique-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("photo.webp"), b"").unwrap();
        let mut taken = HashSet::new();
        assert_eq!(unique_in(&folder, "photo.webp", &mut taken), folder.join("photo 2.webp"));
        assert_eq!(unique_in(&folder, "photo.webp", &mut taken), folder.join("photo 3.webp"));
        assert_eq!(unique_in(&folder, "site.tar.gz", &mut taken), folder.join("site.tar.gz"));
        assert_eq!(unique_in(&folder, "site.tar.gz", &mut taken), folder.join("site 2.tar.gz"));
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn subtitles_lose_numbers_timings_and_markup() {
        let srt = "1\n00:00:01,000 --> 00:00:02,000\n<i>Hello</i> there\n\n2\n00:00:03,000 --> 00:00:04,000\nSecond line\nand more\n";
        assert_eq!(subtitle_text(srt), "Hello there\n\nSecond line\nand more\n");
        let vtt = "WEBVTT\nKind: captions\n\nNOTE made by hand\n\nintro\n00:01.000 --> 00:02.000 align:start\nHello\n\n00:02.000 --> 00:03.000\nHello\n";
        assert_eq!(subtitle_text(vtt), "Hello\n");
    }

    #[test]
    fn tables_become_markdown_and_json() {
        let rows = parse_table("name,qty,note\r\n\"Pear, ripe\",3,\"said \"\"hi\"\"\"\r\nPlum,007,\r\n\r\n", b',');
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[1], vec!["Pear, ripe", "3", "said \"hi\""]);
        assert_eq!(
            table_markdown(&rows),
            "| name | qty | note |\n| --- | --- | --- |\n| Pear, ripe | 3 | said \"hi\" |\n| Plum | 007 |  |\n"
        );
        let json = table_json(&rows);
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed[0]["qty"], 3);
        assert_eq!(parsed[0]["note"], "said \"hi\"");
        assert_eq!(parsed[1]["qty"], "007");
        assert!(parsed[1]["note"].is_null());
    }

    #[test]
    fn page_presets_pick_ranges_and_refuse_to_leave_nothing() {
        assert_eq!(Pages::DropFirst.range(3), Ok("2-z".into()));
        assert_eq!(Pages::DropLast.range(2), Ok("1-r2".into()));
        assert_eq!(Pages::Reverse.range(2), Ok("z-1".into()));
        assert_eq!(Pages::Odd.range(1), Ok("1-z:odd".into()));
        assert_eq!(Pages::Even.range(2), Ok("1-z:even".into()));
        for pages in [Pages::DropFirst, Pages::DropLast, Pages::Reverse, Pages::Even] {
            assert!(pages.range(1).unwrap_err().contains("only one page"), "{pages:?}");
        }
        let args = pages_arguments(Path::new("/d/a.pdf"), Path::new("/s/out.pdf"), "3,1");
        assert_eq!(args, ["/d/a.pdf", "--pages", ".", "3,1", "--", "/s/out.pdf"].map(OsString::from));
        let planned = plan(
            &job(Recipe::PdfPages(Pages::Odd), Naming::Copy("odd", None), &["/d/a.pdf"]),
            Path::new("/s"),
            &Caps::everything(),
        )
        .unwrap();
        assert!(
            planned.steps.iter().any(|step| matches!(step, Step::PdfPages { pages: Pages::Odd, .. })),
            "{planned:?}"
        );
        let missing = Recipe::PdfPages(Pages::Odd).missing(
            &[PathBuf::from("/d/a.pdf")],
            Naming::Copy("odd", None),
            &Caps::nothing(),
        );
        assert_eq!(missing.as_deref(), Some("Needs qpdf"));
    }

    #[test]
    fn page_orders_hold_only_what_a_range_may() {
        for good in ["3,1,2", "1-z", "z-1", "r2,1", "1-z:odd", "2-5:even,1", "12"] {
            assert_eq!(Pages::order(good), Ok(Pages::Order(good.into())), "{good}");
        }
        for bad in
            ["", ",", "1,,2", "-1", "--pages", "1-2:odds", "1;2", "x3", "1 2", "a", "../x", ":odd", "1:odd:odd", "1\n2"]
        {
            assert!(Pages::order(bad).is_err(), "{bad:?}");
        }
    }

    /// Runs real helpers on small files they make themselves. Each part is
    /// skipped where its helper is not installed.
    #[test]
    fn helpers_make_what_the_plans_say() {
        let caps = Caps::probe();
        let root = std::env::temp_dir().join(format!("tileception-file-jobs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let sources = root.join("sources");
        std::fs::create_dir_all(&sources).unwrap();
        let mut number = 0;
        let mut finish = |recipe: Recipe, naming: Naming, inputs: &[&Path]| -> Vec<PathBuf> {
            number += 1;
            let job = Job {
                action: "test:test".into(),
                recipe,
                naming,
                inputs: inputs.iter().map(|input| input.to_path_buf()).collect(),
                label: "Test".into(),
            };
            match carry_out(&job, &root.join(format!("stage-{number}")), &Handle::default()) {
                Outcome::Done(outputs) => place(&outputs).unwrap(),
                other => panic!("{:?} ended as {other:?}", job.recipe),
            }
        };
        let text = sources.join("notes.md");
        std::fs::write(&text, "# Notes\n\nA *short* note.\n").unwrap();

        if let Some(magick) = caps.magick() {
            let photo = sources.join("photo.png");
            let made = Command::new(magick).args(["-size", "64x48", "xc:teal"]).arg(&photo).status().unwrap();
            assert!(made.success());
            let jpg = finish(Recipe::Magick(&[]), Naming::Format("jpg"), &[&photo]);
            assert_eq!(jpg, vec![sources.join("photo.jpg")]);
            assert_eq!(image::image_dimensions(&jpg[0]).unwrap(), (64, 48));
            let turned = finish(Recipe::Magick(&["-rotate", "90"]), Naming::Copy("rotated", None), &[&photo]);
            assert_eq!(image::image_dimensions(&turned[0]).unwrap(), (48, 64));
            // Again: the first result keeps its name.
            let again = finish(Recipe::Magick(&["-rotate", "90"]), Naming::Copy("rotated", None), &[&photo]);
            assert_eq!(again, vec![sources.join("photo rotated 2.png")]);
            let pdf = finish(Recipe::ImagesToPdf, Naming::Copy("combined", Some("pdf")), &[&photo, &jpg[0]]);
            assert!(std::fs::read(&pdf[0]).unwrap().starts_with(b"%PDF"));
            if caps.has("pdftoppm") {
                let pages = finish(Recipe::Pages { format: "png", dpi: 72 }, Naming::Folder("pages"), &[&pdf[0]]);
                assert_eq!(std::fs::read_dir(&pages[0]).unwrap().count(), 2);
            }
            if caps.has("pdfseparate") || caps.has("qpdf") {
                let split = finish(Recipe::PdfSplit, Naming::Folder("split"), &[&pdf[0]]);
                assert_eq!(std::fs::read_dir(&split[0]).unwrap().count(), 2);
            }
            if caps.has("qpdf") {
                let secret = || Secret("open sesame".into());
                let locked = finish(Recipe::PdfProtect(secret()), Naming::Copy("protected", None), &[&pdf[0]]);
                let asks = Command::new("qpdf").arg("--requires-password").arg(&locked[0]).status().unwrap();
                assert_eq!(asks.code(), Some(0), "the copy opens without a password");
                let open = finish(Recipe::PdfUnlock(secret()), Naming::Copy("unlocked", None), &[&locked[0]]);
                let asks = Command::new("qpdf").arg("--requires-password").arg(&open[0]).status().unwrap();
                assert_eq!(asks.code(), Some(2), "the copy still asks for a password");
                assert_eq!(format!("{:?}", Recipe::PdfProtect(secret())), "PdfProtect(Secret)");
            }
            if caps.has("qpdf") {
                // Pages told apart by their width: 120, 140, 160, 180.
                let tall = |width: u32| {
                    let one = sources.join(format!("page-{width}.pdf"));
                    let mut text = String::from("%PDF-1.4\n");
                    let objects = [
                        "<</Type/Catalog/Pages 2 0 R>>".to_string(),
                        "<</Type/Pages/Kids[3 0 R]/Count 1>>".to_string(),
                        format!("<</Type/Page/Parent 2 0 R/MediaBox[0 0 {width} 200]>>"),
                    ];
                    let mut offsets = Vec::new();
                    for (number, object) in objects.iter().enumerate() {
                        offsets.push(text.len());
                        text.push_str(&format!("{} 0 obj\n{object}\nendobj\n", number + 1));
                    }
                    let table = text.len();
                    text.push_str("xref\n0 4\n0000000000 65535 f \n");
                    for offset in offsets {
                        text.push_str(&format!("{offset:010} 00000 n \n"));
                    }
                    text.push_str(&format!("trailer\n<</Size 4/Root 1 0 R>>\nstartxref\n{table}\n%%EOF\n"));
                    std::fs::write(&one, text).unwrap();
                    one
                };
                let widths = |pdf: &Path| -> Vec<u32> {
                    let shown = Command::new("qpdf").arg("--json=2").arg(pdf).output().unwrap();
                    let shown: serde_json::Value = serde_json::from_slice(&shown.stdout).unwrap();
                    let pages = shown["pages"].as_array().unwrap();
                    let size = |page: &serde_json::Value| {
                        let object = page["object"].as_str().unwrap().to_string();
                        shown["qpdf"][1][&format!("obj:{object}")]["value"]["/MediaBox"][2].as_u64().unwrap() as u32
                    };
                    pages.iter().map(size).collect()
                };
                let single: Vec<_> = [120, 140, 160, 180].map(tall).into();
                let four = sources.join("four.pdf");
                let mut gather = Command::new("qpdf");
                gather.arg("--empty").arg("--pages").args(&single).arg("--").arg(&four);
                assert!(gather.status().unwrap().success());
                assert_eq!(widths(&four), [120, 140, 160, 180]);
                let mut kept = |pages: Pages, word: &'static str, from: &Path| {
                    widths(&finish(Recipe::PdfPages(pages), Naming::Copy(word, None), &[from])[0])
                };
                assert_eq!(kept(Pages::DropFirst, "a", &four), [140, 160, 180]);
                assert_eq!(kept(Pages::DropLast, "b", &four), [120, 140, 160]);
                assert_eq!(kept(Pages::Reverse, "c", &four), [180, 160, 140, 120]);
                assert_eq!(kept(Pages::Odd, "d", &four), [120, 160]);
                assert_eq!(kept(Pages::Even, "e", &four), [140, 180]);
                assert_eq!(kept(Pages::order("3,1,1,z").unwrap(), "f", &four), [160, 120, 120, 180]);
                // Nothing would be left: a clear reason, and no copy.
                let lone = &single[0];
                let mut tries = 0;
                let mut fail = |recipe: Recipe, inputs: &[&Path]| {
                    tries += 1;
                    let inputs = inputs.iter().map(|input| input.to_path_buf()).collect();
                    let job = Job {
                        action: "test:test".into(),
                        recipe,
                        naming: Naming::Copy("g", None),
                        inputs,
                        label: "Test".into(),
                    };
                    match carry_out(&job, &root.join(format!("failed-{tries}")), &Handle::default()) {
                        Outcome::Failed(why) => why,
                        other => panic!("expected a failure, got {other:?}"),
                    }
                };
                for pages in [Pages::DropFirst, Pages::DropLast, Pages::Even] {
                    let ends = fail(Recipe::PdfPages(pages), &[lone]);
                    assert!(ends.contains("page-120.pdf has only one page"), "{ends}");
                }
                assert!(fail(Recipe::PdfPages(Pages::order("9").unwrap()), &[&four]).contains("out of range"));
                assert!(!sources.join("page-120 g.pdf").exists());
            }
            if caps.has("pdfunite") || caps.has("qpdf") {
                let merged = finish(Recipe::PdfMerge, Naming::Copy("merged", None), &[&pdf[0], &pdf[0]]);
                assert!(std::fs::read(&merged[0]).unwrap().starts_with(b"%PDF"));
            }
        }

        if caps.has("ffmpeg") {
            let clip = sources.join("clip.mkv");
            let source = "testsrc=duration=1:size=64x48:rate=10";
            let tone = "sine=frequency=440:duration=1";
            let made = Command::new("ffmpeg")
                .args(["-loglevel", "error", "-f", "lavfi", "-i", source, "-f", "lavfi", "-i", tone])
                .args(["-c:v", "mpeg4", "-c:a", "pcm_s16le"])
                .arg(&clip)
                .status()
                .unwrap();
            assert!(made.success());
            let sound = finish(Recipe::Ffmpeg { args: &["-vn"], encoders: &[] }, Naming::Format("wav"), &[&clip]);
            assert!(std::fs::read(&sound[0]).unwrap().starts_with(b"RIFF"));
            let muted = finish(
                Recipe::Ffmpeg { args: &["-map", "0:v", "-c", "copy", "-an"], encoders: &[] },
                Naming::Copy("muted", None),
                &[&clip],
            );
            assert_eq!(muted, vec![sources.join("clip muted.mkv")]);
            let frame = finish(
                Recipe::Ffmpeg { args: &["-vf", "thumbnail", "-frames:v", "1"], encoders: &[] },
                Naming::Copy("frame", Some("png")),
                &[&clip],
            );
            assert_eq!(image::image_dimensions(&frame[0]).unwrap(), (64, 48));
            let clean = finish(Recipe::Strip, Naming::Copy("clean", None), &[&sound[0]]);
            assert!(clean[0].is_file());
            let parts = finish(Recipe::Segments(1), Naming::Folder("parts"), &[&sound[0]]);
            assert!(std::fs::read_dir(&parts[0]).unwrap().count() >= 1);
            if caps.has("ffprobe") {
                let length = |path: &Path| crate::media::probe(path, None, 0, 0).unwrap().duration;
                let span = |start, end| crate::media::Span::new(start, end).unwrap();
                // From the start the streams are copied; later the picture
                // is encoded again.
                let head = finish(Recipe::Trim(span(0, 500)), Naming::Copy("trimmed", None), &[&clip]);
                assert_eq!(head, vec![sources.join("clip trimmed.mkv")]);
                assert!((400..=650).contains(&length(&head[0])), "{}", length(&head[0]));
                if caps.encodes("libx264") {
                    let middle = finish(Recipe::Trim(span(300, 700)), Naming::Copy("trimmed", None), &[&clip]);
                    assert!((300..=550).contains(&length(&middle[0])), "{}", length(&middle[0]));
                    let strip = root.join("strip.png");
                    let probe = crate::media::probe(&middle[0], Some(&strip), 200, 20).unwrap();
                    assert!(probe.video && probe.audio);
                    assert_eq!(probe.frames, crate::media::FRAMES);
                    assert_eq!(image::image_dimensions(&strip).unwrap(), (200, 20));
                }
                let bleeped = finish(
                    Recipe::Bleep { span: span(200, 600), tone: true },
                    Naming::Copy("bleeped", None),
                    &[&sound[0]],
                );
                assert!((900..=1100).contains(&length(&bleeped[0])));
                let wave = root.join("wave.png");
                let probe = crate::media::probe(&bleeped[0], Some(&wave), 300, 40).unwrap();
                assert!(!probe.video && probe.audio && probe.frames == 0);
                assert_eq!(image::image_dimensions(&wave).unwrap(), (300, 40));
            }
            let subtitles = sources.join("talk.srt");
            std::fs::write(&subtitles, "1\n00:00:01,000 --> 00:00:02,000\nHello\n").unwrap();
            let vtt = finish(Recipe::Ffmpeg { args: &[], encoders: &[] }, Naming::Format("vtt"), &[&subtitles]);
            assert!(std::fs::read_to_string(&vtt[0]).unwrap().starts_with("WEBVTT"));
        }

        if caps.has("pandoc") {
            let html = finish(Recipe::Document("html"), Naming::Format("html"), &[&text]);
            assert!(std::fs::read_to_string(&html[0]).unwrap().contains("<em>short</em>"));
            let docx = finish(Recipe::Document("docx"), Naming::Format("docx"), &[&text]);
            assert!(std::fs::read(&docx[0]).unwrap().starts_with(b"PK"));
            if caps.office().is_some() {
                let pdf = finish(Recipe::Document("pdf"), Naming::Format("pdf"), &[&docx[0]]);
                assert!(std::fs::read(&pdf[0]).unwrap().starts_with(b"%PDF"));
                if caps.has("pdftotext") {
                    let back = finish(Recipe::PdfText("txt"), Naming::Format("txt"), &[&pdf[0]]);
                    assert!(std::fs::read_to_string(&back[0]).unwrap().contains("short"));
                }
            }
        }

        if caps.office().is_some() {
            let table = sources.join("stock.csv");
            std::fs::write(&table, "name,qty\nPear,3\nPlum,5\n").unwrap();
            let workbook = finish(
                Recipe::Office { filter: "xlsx:Calc MS Excel 2007 XML", infilter: None },
                Naming::Format("xlsx"),
                &[&table],
            );
            assert!(std::fs::read(&workbook[0]).unwrap().starts_with(b"PK"));
            let json = finish(Recipe::Sheet("json"), Naming::Format("json"), &[&workbook[0]]);
            let parsed: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&json[0]).unwrap()).unwrap();
            assert_eq!(parsed[1]["qty"], 5);
            let tsv = finish(Recipe::Sheet("tsv"), Naming::Format("tsv"), &[&workbook[0]]);
            assert_eq!(std::fs::read_to_string(&tsv[0]).unwrap().lines().next(), Some("name\tqty"));
        }

        if caps.office().is_some() && caps.has("pdftotext") {
            let page = sources.join("invoice.html");
            std::fs::write(
                &page,
                "<html><body><h2>Invoice 17</h2><table border=\"1\" cellpadding=\"4\" cellspacing=\"0\" width=\"100%\">\
                 <tr><th align=\"left\">Item</th><th>Qty</th><th align=\"right\">Amount</th></tr>\
                 <tr><td>Consulting, March</td><td>12</td><td align=\"right\">15,000.00</td></tr>\
                 <tr><td>Travel</td><td></td><td align=\"right\">320.40</td></tr>\
                 <tr><td>Total</td><td></td><td align=\"right\">15,320.40</td></tr></table>\
                 <p>Payment is due within 30 days.</p></body></html>",
            )
            .unwrap();
            let pdf = finish(
                Recipe::Office { filter: "pdf:writer_web_pdf_Export", infilter: None },
                Naming::Format("pdf"),
                &[&page],
            );
            let sheet = finish(Recipe::PdfTables("xlsx"), Naming::Format("xlsx"), &[&pdf[0]]);
            assert!(std::fs::read(&sheet[0]).unwrap().starts_with(b"PK"));
            let back = finish(Recipe::Sheet("tsv"), Naming::Copy("back", Some("tsv")), &[&sheet[0]]);
            let rows = parse_table(&std::fs::read_to_string(&back[0]).unwrap(), b'\t');
            let start = rows.iter().position(|row| row.first().is_some_and(|cell| cell == "Item")).unwrap();
            // The amounts are numbers now, so their thousands separators are gone.
            let expected = [
                vec!["Item", "Qty", "Amount"],
                vec!["Consulting, March", "12", "15000"],
                vec!["Travel", "", "320.4"],
                vec!["Total", "", "15320.4"],
            ];
            assert_eq!(&rows[start..start + 4], expected);
            assert!(rows.iter().any(|row| row[0].starts_with("Payment is due")));
            let csv = finish(Recipe::PdfTables("csv"), Naming::Format("csv"), &[&pdf[0]]);
            let text = std::fs::read_to_string(&csv[0]).unwrap();
            assert!(text.contains("\"Consulting, March\",12,\"15,000.00\"\n"), "{text}");
        }

        if caps.has("tar") && caps.has("gzip") {
            let packed = finish(Recipe::Pack("tar.gz"), Naming::Format("tar.gz"), &[&text]);
            assert_eq!(packed, vec![sources.join("notes.tar.gz")]);
            let unpacked = finish(Recipe::Unpack, Naming::Folder("unpacked"), &[&packed[0]]);
            assert_eq!(unpacked, vec![sources.join("notes unpacked")]);
            assert!(unpacked[0].join("notes.md").is_file());
            if caps.has("zip") && caps.has("unzip") {
                let zipped = finish(Recipe::Repack("zip"), Naming::Copy("repacked", Some("zip")), &[&packed[0]]);
                let again = finish(Recipe::Unpack, Naming::Folder("unpacked"), &[&zipped[0]]);
                assert!(again[0].join("notes.md").is_file());
            }
        }

        // A job that fails says why and leaves nothing staged.
        if caps.has("ffmpeg") {
            let stage = root.join("stage-failing");
            let broken = Job {
                action: "test:test".into(),
                recipe: Recipe::Ffmpeg { args: &[], encoders: &[] },
                naming: Naming::Format("mp3"),
                inputs: vec![text.clone()],
                label: "Test".into(),
            };
            let (sender, receiver) = std::sync::mpsc::channel();
            start(broken, stage.clone(), move |outcome| sender.send(outcome).unwrap());
            let outcome = receiver.recv_timeout(Duration::from_secs(30)).unwrap();
            assert!(matches!(outcome, Outcome::Failed(ref reason) if reason.starts_with("ffmpeg")), "{outcome:?}");
            assert!(!stage.exists());
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_cancelled_job_stops_its_program() {
        let folder = std::env::temp_dir().join(format!("tileception-file-cancel-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let handle = Handle::default();
        let stopper = handle.clone();
        let started = Instant::now();
        let waiting = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            stopper.cancel();
        });
        let step = run("sleep", ["600"]);
        assert!(take(&step, &folder.join("errors.log"), &handle).is_err());
        waiting.join().unwrap();
        assert!(started.elapsed() < Duration::from_secs(20));
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
