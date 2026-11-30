# Primer feature checklist

[Open the Primer prototype](design-citrus-primer.html). Pick up a file to see examples under Shift (Convert), Ctrl (Tools), and Alt (Actions). Open a group and use the wheel or arrow keys to browse. The photo, PDF, and video examples simulate the provider, the drop destination, and the result.

The boxes below track work for a **real Tileception provider**. An existing Linux tool makes a row feasible; checking it off requires the action to work from an actual drag. **T** means Tangerine for Mac, **C** means Citrus. **Both** in the Citrus column means the Mac and Linux catalogs list the feature. **Unlisted** means the cited catalog makes no claim. Citrus describes its Linux port as built and unit-tested, with source and releases still marked “coming soon” and real-desktop testing outstanding. This inventory records published capabilities, not a hands-on comparison of either product. [Tangerine formats and actions](https://www.tangerineformac.com/) · [Tangerine tool catalog](https://www.tangerineformac.com/tools) · [Citrus for Mac](https://citrusapp.eu/) · [Citrus for Linux](https://citrusapp.eu/linux/)

## Shift · Convert

Each row is a family of routes. Check individual input/output pairs before enabling them. Tangerine advertises 275 conversion paths. An extension appearing in two columns does not establish every possible pairing.

| Implement | T | C | Linux route and limits |
| --- | --- | --- | --- |
| ☐ Images | JPEG, PNG, WebP, HEIC, TIFF, AVIF, BMP, PDF output, SVG input | Both, also GIF image output | ImageMagick or libvips for raster images, librsvg for SVG, libheif for HEIC and AVIF. Probe encoders separately from decoders. |
| ☐ Audio | MP3, M4A, WAV, FLAC, Ogg, Opus, AIFF, WMA | Both | FFmpeg. Advertise only the container and encoder pairs available on the machine. |
| ☐ Video, animated GIF, audio extraction | MP4, MOV, MKV, WebM, AVI, WMV, GIF, MP3 export | Both, also M4A extraction | FFmpeg. Choose the stream explicitly for audio-only output. |
| ☐ PDF pages to images or slides | All pages to JPG/PNG at 300 DPI, PDF to PPTX | Both | Poppler or MuPDF renders pages. Build a presentation with one rendered page per slide. Its text and shapes will be flattened. |
| ☐ PDF to text, editable documents, spreadsheets, e-books | TXT, Markdown, DOCX, Pages, XLSX, EPUB with fixed or reflowable pages | Both: TXT, Markdown, RTF, HTML, DOCX, XLSX, EPUB. Pages output on Mac | Poppler extracts text, Tesseract handles scans, Pandoc writes structured documents. Reconstructing paragraphs, tables, reading order, and EPUB layout needs separate work and representative samples. |
| ☐ Documents and e-books | DOCX, Pages, Markdown, TXT, EPUB, RTF/RTFD and text-clipping input; PDF, HTML and image exports | Both: DOC/DOCX, RTF, TXT, Markdown, HTML, EPUB and ODT. Mac also lists Pages, RTFD and text clippings | LibreOffice for paginated Office output, Pandoc for structured text, Poppler to render the resulting PDF. Apple rich-text bundles and clippings need import handling. |
| ☐ Slides | PPT/PPTX to PDF or per-slide JPG/PNG | Both, also ODP input and PPTX output. Mac adds Keynote | LibreOffice Impress to PDF, then render per slide. Check fonts, slide dimensions, and layout. |
| ☐ Spreadsheets | XLS input; XLSX, ODS, CSV, TSV, PDF | Both list XLS/ODS input and XLSX, CSV, TSV, Markdown, HTML, JSON, PDF output. Mac adds Numbers | LibreOffice Calc. For JSON and Markdown, define sheet selection, headers and value types. Test formulas, multiple sheets and delimiters. |
| ☐ Native Apple document output | Pages | Mac lists Pages, Keynote and Numbers; absent from Linux catalog | Offer DOCX, PPTX, XLSX, ODF or PDF. No verified Linux writer for equivalent native iWork output. Import support varies by format generation. |
| ☐ Subtitles | SRT, WebVTT, plain text | Both | FFmpeg for timed text; use a cue parser for plain text so timestamps and numbering are removed. |
| ☐ Archives and folders | Unpack ZIP, TAR, GZIP or RAR; repack as ZIP, TAR or GZIP | Both, also BZ2, XZ and optional RAR/7z input; package files or folders | libarchive or 7-Zip. Distinguish a compressed stream from a directory archive and preserve the source tree on extraction. |

Linux references: [ImageMagick formats](https://imagemagick.org/formats/) · [FFmpeg formats](https://ffmpeg.org/ffmpeg-formats.html) · [LibreOffice import and export filters](https://help.libreoffice.org/latest/en-US/text/shared/guide/convertfilters.html) · [Pandoc readers and writers](https://pandoc.org/MANUAL.html) · [libarchive](https://www.libarchive.org/)

## Ctrl · Tools

| Implement | T | C | Linux route and limits |
| --- | --- | --- | --- |
| ☐ Compress and resize photos | Target size, percentage, presets and resize during compression | Both: compress and half-size | ImageMagick or libvips. A byte budget needs a measured encoding loop. |
| ☐ Inspect, edit or strip metadata | Edit and remove image, audio, video and PDF tags, including selections | Both: strip metadata in all four families | ExifTool for supported tags, FFmpeg for media metadata, qpdf for PDF metadata removal. Verify the resulting file, including embedded thumbnails and PDF metadata streams. |
| ☐ Adjust or transform a photo | Live tonal, colour, detail and effects controls | Both: rotate, flip, grayscale | ImageMagick for transforms; darktable or GIMP for an interactive editor. Live previews and adjustment controls need UI. |
| ☐ Annotate photos | Drawing, arrows, text and numbered labels | Unlisted | Hand off to a local editor such as Krita, or build an annotation surface. |
| ☐ Crop photos | Aspect ratio, dimensions and batch crop | Mac; Linux editor pending | ImageMagick can apply the crop. A visual rectangle and batch policy are still needed. |
| ☐ Add a photo background | Colour, gradient or image with framing | Mac; Linux editor pending | ImageMagick compositing; add a canvas preview and placement controls. |
| ☐ Remove a photo background | Unlisted as a standalone tool | Both | rembg with a locally available model. Output an image with transparency. |
| ☐ Redact photos | Local face/text detection and adjustable masks | Unlisted | OpenCV and Tesseract can propose regions; an editor must let the user inspect, correct and flatten each mask. |
| ☐ OCR an image to text | Text detection in redaction; standalone image-to-text unlisted | Both | Tesseract plus installed language data. |
| ☐ Images to one PDF | Mixed image selection, one page per image | Both | img2pdf; preserve the selected order and image orientation. |
| ☐ Make a collage | Grid, strip or featured layout | Unlisted | ImageMagick montage/composite; supply ordering and layout controls. |
| ☐ Merge or split PDFs | Merge selected documents or save one PDF per page | Both | qpdf page selection and splitting; collect outputs into one folder. |
| ☐ Organize PDF pages | Reorder, rotate, duplicate and delete | Both list rotation; full visual organizer unlisted | qpdf with a page selector, or PDF Arranger for interactive editing. |
| ☐ Compress PDFs | Yes | Both | qpdf for structural compression. Image-heavy PDFs may need image downsampling and an explicit quality choice. |
| ☐ Extract or recognize PDF text | Selectable text and OCR on scans | Both: extract text and OCR text | Poppler for text PDFs, render plus Tesseract for scans. A searchable PDF is a separate output from a text file. |
| ☐ Set or remove a PDF password | Unlisted | Both | qpdf encryption/decryption with the supplied credentials. |
| ☐ Trim video and audio | Frame/time range for video, waveform and end-silence trimming for audio | Mac; both Linux trim editors pending | FFmpeg trim/atrim and silenceremove. Exact bounds need preview, seeking and a range selector. |
| ☐ Compress video or audio | Both media types | Both: 720p video or AAC audio preset | FFmpeg scale, bitrate and codec profiles. |
| ☐ Crop or change video speed | Crop with original audio; change speed with pitch preserved | Unlisted | FFmpeg crop, setpts and atempo; coordinate audio and video timelines. |
| ☐ Join or split video | Ordered clips, custom cuts or equal segments | Unlisted | FFmpeg concat and segment/multiple outputs. Normalize incompatible inputs and re-encode for frame-accurate cuts. |
| ☐ Mute video or extract its audio | Mute; MP3 conversion | Both | FFmpeg stream selection or audio encoding. |
| ☐ Save frames or rotate video | Export selected full-resolution frames; rotation unlisted | Both: thumbnail and 90° rotation | FFmpeg frame extraction and transpose. Picking exact frames needs a scrubber. |
| ☐ Redact video | Timed blur or solid masks | Unlisted | FFmpeg timeline filters for rendering; user-selected regions, intervals and review need an editor. |
| ☐ Normalize audio | Loudness, range and true peak | Both, with FFmpeg | FFmpeg loudnorm; use measured input levels. |
| ☐ Convert audio channels | Mono/stereo with channel controls | Both list mono | FFmpeg pan or channel mapping. |
| ☐ Make an audio visualizer | Waveform or still image with audio to MP4 | Unlisted | FFmpeg showwaves or looped image plus audio. |
| ☐ Bleep audio | Replace chosen time ranges | Unlisted | FFmpeg tone generation and mixing; supply a waveform range editor. |

Linux references: [FFmpeg filters](https://ffmpeg.org/ffmpeg-filters.html) · [ImageMagick tools](https://imagemagick.org/command-line-tools/) · [ExifTool format support](https://exiftool.org/#supported) · [rembg](https://github.com/danielgatis/rembg) · [Tesseract](https://tesseract-ocr.github.io/tessdoc/) · [qpdf operations](https://qpdf.readthedocs.io/en/stable/cli.html) · [PDF Arranger](https://github.com/pdfarranger/pdfarranger)

## Alt · File actions

| Implement | T | C | Linux route and limits |
| --- | --- | --- | --- |
| ☐ Send to a nearby device | AirDrop recipient picker | AirDrop on Mac; LocalSend sender on both | LocalSend is a LAN alternative requiring a compatible receiver. Citrus advertises discovery, acceptance, progress and cancellation. Its Linux port sends folder contents, has no receiver, and declines PIN-protected recipients. |
| ☐ Float a selection on a shelf for later dragging | Edge-pinned shelf | Mac; Linux shelf pending | A Tileception shelf could keep file references and initiate the next drag. This needs persistent UI and drag ownership. |
| ☐ Copy files to the clipboard | Files, folders and mixed selections | Both | Publish a Wayland file-list offer and file-manager copy metadata. Test paste in Nautilus and Dolphin. |
| ☐ Move the original selection | Destination picker | Both | File-manager handoff or GIO file operations with a destination picker and conflict handling. |
| ☐ Copy full paths | One path per selected item | Both | Publish newline-separated text on the Wayland clipboard. Keep file-copy and text-copy actions distinct. |
| ☐ Open a terminal at the selection | Selected directory or file’s parent | Both | Launch the configured terminal with that working directory. |
| ☐ Reveal selected files | Unlisted | Both | Use the file manager’s ShowItems D-Bus method where available. |
| ☐ Move files to Trash | Unlisted | Both | GIO trash or a freedesktop Trash implementation. |

Linux references: [LocalSend](https://localsend.org/) · [LocalSend protocol](https://github.com/localsend/protocol) · [FileManager1](https://www.freedesktop.org/wiki/Specifications/file-manager-interface/) · [Trash specification](https://specifications.freedesktop.org/trash-spec/latest/)

## Interaction and provider integration

| Implement | Product evidence | Tileception work or gap |
| --- | --- | --- |
| ☐ Invoke during a drag, keep browsing after releasing the key, drop or cancel | Both use contextual action groups. Mac uses Shift/Command/Control. Citrus Linux uses Shift/Ctrl/Alt. Both Mac products describe configurable keys. | Attach Primer to the compositor’s drag card, coordinate normal copy/move modifiers, and keep Super available. Preserve wheel and Up/Down browsing across groups. |
| ☐ Invoke on a selection without dragging | Citrus Mac has a configurable Finder shortcut and keyboard navigation. Citrus Linux lists Nautilus/Dolphin menus and no standalone keyboard mode. | Pass selection URIs from a file manager or launcher. A focused window alone does not identify its selected files. |
| ☐ Initiate on native Wayland and XWayland | External Citrus uses a movable, hideable drop bubble on Wayland and can intercept a drag on X11/XWayland. | Tileception already brokers drags. Validate the native compositor path with both client types; a bubble is an alternative for external providers. |
| ☐ Filter by type, helper availability and selection | Both filter by file type and support multi-file operations. Citrus disables missing helpers. Tangerine file actions accept folders and mixed selections. | Probe capabilities per route and selection, show disabled reasons, preserve ordering, and define partial-batch results. |
| ☐ Run locally, preserve originals and place output | Both create sibling copies for edits/conversions. Citrus also offers a configured output folder and cancellable progress. | Create collision-safe outputs and expose cancellation and cleanup. Primer also simulates delivery to a chosen target, which needs real client negotiation. |
| ☐ Replace the local provider | Citrus documents a shared CLI/catalog, optional helpers, tray, settings and autostart. Its Linux download and source are listed as forthcoming. | Start with local discovery, preview, execution and cancellation. Validate an adapter against a released Citrus interface before promising compatibility. |

The largest parity gaps are native Apple document output, recovering structure from PDFs, interactive media editors, the floating shelf, and nearby sharing with Apple-only receivers. The Linux tools above are implementation candidates. Primer currently exercises the interaction with simulated results.
