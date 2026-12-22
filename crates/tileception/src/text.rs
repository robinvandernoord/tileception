//! Text for the compositor's own interface (tab titles, menus), rasterised
//! with cosmic-text into images that are cached and drawn as textures.

use std::{ops::Range, sync::Arc};

use cosmic_text::{
    Attrs, Buffer, Color, Family, FontSystem, Metrics, Shaping, SwashCache, UnderlineStyle, Weight, Wrap,
};
use smithay::{
    backend::{allocator::Fourcc, renderer::element::memory::MemoryRenderBuffer},
    utils::Transform,
};

use crate::{generations::TwoGen, markdown::Span, theme::Colour};

/// Maximum cached text images per generation (see [`TwoGen`]); entries unused
/// for two generations are evicted and re-rendered on demand.
const CACHE_LIMIT: usize = 512;
/// Maximum cached text measurements per generation (lightweight, so much larger than `CACHE_LIMIT`).
const SIZES_LIMIT: usize = 8192;
/// Maximum number of shaped lines [`Text::field_hit`] caches per generation.
/// The pointer can be over only one field at a time.
const HITS_LIMIT: usize = 16;
/// Maximum line length in bytes for caching in [`Text::field_hit`].
/// Shaped lines take much more memory than raw text, and config files can contain very long lines.
const HIT_TEXT_LIMIT: usize = 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Field {
    pub cursor: usize,
    pub anchor: Option<usize>,
    pub visible: bool,
    pub accent: [u8; 4],
}

/// Cache key for plain text rendering: stored as `Key<String>` and queried as `Key<&str>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Key<Str> {
    text: Str,
    font: Str,
    size_tenths: u32,
    colour: [u8; 4],
    max_width: i32,
    weight: u16,
    /// 0 for one line shortened with "...", otherwise wrapped to at most this many lines.
    lines: u8,
    field: Option<Field>,
}

impl Key<&str> {
    fn owned(&self) -> Key<String> {
        let Key { text, font, size_tenths, colour, max_width, weight, lines, field } = *self;
        Key { text: text.to_owned(), font: font.to_owned(), size_tenths, colour, max_width, weight, lines, field }
    }
}

impl PartialEq<Key<String>> for Key<&str> {
    fn eq(&self, other: &Key<String>) -> bool {
        let Key { ref text, ref font, size_tenths, colour, max_width, weight, lines, field } = *other;
        *self == Key { text: text.as_str(), font: font.as_str(), size_tenths, colour, max_width, weight, lines, field }
    }
}

/// Optional metadata to compute alongside a rasterized [`TextImage`].
/// Each flag requires an extra pass, so it is only computed when requested.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Detail {
    /// Compute [`TextImage::ink`].
    pub ink: bool,
    /// Populate [`TextImage::text`] and [`TextImage::glyphs`].
    pub glyphs: bool,
}

impl Detail {
    pub const NONE: Detail = Detail { ink: false, glyphs: false };
    pub const INK: Detail = Detail { ink: true, glyphs: false };
    pub const GLYPHS: Detail = Detail { ink: false, glyphs: true };

    /// Returns `true` if `self` includes every flag requested by `need`.
    fn covers(self, need: Detail) -> bool {
        (self.ink || !need.ink) && (self.glyphs || !need.glyphs)
    }

    fn and(self, other: Detail) -> Detail {
        Detail { ink: self.ink || other.ink, glyphs: self.glyphs || other.glyphs }
    }
}

/// Rasterized text image. `buffer` is in physical pixels (see [`Text::set_scale`]);
/// `width` and `height` are in logical pixels.
#[derive(Debug, Clone)]
pub struct TextImage {
    pub buffer: MemoryRenderBuffer,
    pub width: f64,
    pub height: f64,
    /// Rendered text (including any ellipsis); empty unless [`Detail::glyphs`] was requested.
    pub text: Arc<str>,
    /// Per-character hit boxes for text selection; empty unless [`Detail::glyphs`] was requested.
    pub glyphs: Arc<[GlyphBox]>,
    /// Visible ink bounds within the image; `None` unless [`Detail::ink`] was requested.
    pub ink: Option<Ink>,
    /// Which optional metadata fields were computed for this image.
    detail: Detail,
}

/// The part of a [`TextImage`] its glyphs cover, in logical pixels from the
/// image's top left. The line box also holds room for accents and
/// descenders, so a label without them sits off its centre.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ink {
    pub left: f64,
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
}

impl Ink {
    pub fn centre(&self) -> (f64, f64) {
        ((self.left + self.right) / 2.0, (self.top + self.bottom) / 2.0)
    }
}

/// The box around the pixels of `pixels` (`width` wide, premultiplied
/// RGBA) at least half as opaque as the most opaque one, so the faint
/// edges of anti-aliasing don't widen it to whole pixels on either side.
fn ink(pixels: &[u8], width: i32, scale: f32) -> Option<Ink> {
    let peak = pixels.as_chunks::<4>().0.iter().map(|pixel| pixel[3]).max().filter(|&alpha| alpha > 0)?;
    let width = width.max(1) as usize;
    let (mut left, mut top, mut right, mut bottom) = (usize::MAX, usize::MAX, 0, 0);
    for (index, pixel) in pixels.as_chunks::<4>().0.iter().enumerate() {
        if u16::from(pixel[3]) * 2 >= u16::from(peak) {
            let (x_pos, y_pos) = (index % width, index / width);
            left = left.min(x_pos);
            top = top.min(y_pos);
            right = right.max(x_pos + 1);
            bottom = bottom.max(y_pos + 1);
        }
    }
    let scale = f64::from(scale);
    Some(Ink {
        left: left as f64 / scale,
        top: top as f64 / scale,
        right: right as f64 / scale,
        bottom: bottom as f64 / scale,
    })
}

/// A drawn character: its place in the image in logical pixels (the whole
/// line's height), and its bytes in [`TextImage::text`].
#[derive(Debug, Clone, Copy)]
pub struct GlyphBox {
    pub left: f64,
    pub top: f64,
    pub width: f64,
    pub height: f64,
    pub start: usize,
    pub end: usize,
}

/// The text `buffer` holds and where its characters were laid out, scrolled
/// left by `scroll` physical pixels.
fn glyph_boxes(buffer: &Buffer, scale: f32, scroll: f32) -> (Arc<str>, Arc<[GlyphBox]>) {
    let mut text = String::new();
    let mut starts = Vec::with_capacity(buffer.lines.len());
    for line in &buffer.lines {
        starts.push(text.len());
        text.push_str(line.text());
        text.push_str(line.ending().as_str());
    }
    let scale = f64::from(scale);
    let glyphs = buffer
        .layout_runs()
        .flat_map(|run| {
            let base = starts.get(run.line_i).copied().unwrap_or(0);
            run.glyphs.iter().map(move |glyph| GlyphBox {
                left: f64::from(glyph.x - scroll) / scale,
                top: f64::from(run.line_top) / scale,
                width: f64::from(glyph.w) / scale,
                height: f64::from(run.line_height) / scale,
                start: base + glyph.start,
                end: base + glyph.end,
            })
        })
        .collect();
    (text.into(), glyphs)
}

/// How to draw styled spans with [`Text::rich`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RichStyle {
    pub size: f32,
    pub colour: Colour,
    /// For links.
    pub accent: Colour,
    pub weight: u16,
    /// Wrapped to at most this many lines, then ended in "...".
    pub lines: u8,
    /// All in the monospace font, as code.
    pub mono: bool,
}

/// Cache key for rich text rendering; stored owned and queried borrowed, like [`Key`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct RichKey<Spans, Font> {
    spans: Spans,
    font: Font,
    size_tenths: u32,
    colour: [u8; 4],
    accent: [u8; 4],
    max_width: i32,
    weight: u16,
    lines: u8,
    mono: bool,
}

type OwnedRichKey = RichKey<Vec<Span>, String>;

impl RichKey<&[Span], &str> {
    fn owned(&self) -> OwnedRichKey {
        let RichKey { spans, font, size_tenths, colour, accent, max_width, weight, lines, mono } = *self;
        RichKey {
            spans: spans.to_vec(),
            font: font.to_owned(),
            size_tenths,
            colour,
            accent,
            max_width,
            weight,
            lines,
            mono,
        }
    }
}

impl PartialEq<OwnedRichKey> for RichKey<&[Span], &str> {
    fn eq(&self, other: &OwnedRichKey) -> bool {
        let RichKey { ref spans, ref font, size_tenths, colour, accent, max_width, weight, lines, mono } = *other;
        *self
            == RichKey {
                spans: spans.as_slice(),
                font: font.as_str(),
                size_tenths,
                colour,
                accent,
                max_width,
                weight,
                lines,
                mono,
            }
    }
}

/// Styled text as an image, with where its links are in it.
#[derive(Debug, Clone)]
pub struct RichImage {
    pub image: TextImage,
    /// x, y, width and height within the image (logical pixels), and the address.
    pub links: Vec<([f32; 4], String)>,
}

/// What [`Text::rows`] wraps: stored owned, looked up borrowed, as [`Key`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct RowsKey<Str> {
    text: Str,
    font: Str,
    size_tenths: u32,
    width: i32,
}

impl PartialEq<RowsKey<String>> for RowsKey<&str> {
    fn eq(&self, other: &RowsKey<String>) -> bool {
        let RowsKey { ref text, ref font, size_tenths, width } = *other;
        *self == RowsKey { text: text.as_str(), font: font.as_str(), size_tenths, width }
    }
}

/// Cache key for [`Text::field_hit`]. Like [`Key`], it owns the strings in
/// the cache and borrows them for lookups. Field width and caret position
/// affect only scrolling, so the key omits both.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct HitKey<Str> {
    text: Str,
    font: Str,
    /// Bit representation of the exact font size. Rounding as [`Key`] does
    /// would shift glyph midpoints and change caret placement.
    size: u32,
    /// The bits of [`Text::scale`].
    scale: u32,
}

impl HitKey<&str> {
    fn owned(&self) -> HitKey<String> {
        let HitKey { text, font, size, scale } = *self;
        HitKey { text: text.to_owned(), font: font.to_owned(), size, scale }
    }
}

impl PartialEq<HitKey<String>> for HitKey<&str> {
    fn eq(&self, other: &HitKey<String>) -> bool {
        let HitKey { ref text, ref font, size, scale } = *other;
        *self == HitKey { text: text.as_str(), font: font.as_str(), size, scale }
    }
}

/// Line shaped to match [`Text::field`] for finding the character under the pointer.
struct HitLine {
    buffer: Buffer,
    /// Font size in physical pixels.
    size: f32,
    scale: f32,
}

impl HitLine {
    fn shape(fonts: &mut FontSystem, key: &HitKey<&str>) -> HitLine {
        let scale = f32::from_bits(key.scale);
        // In physical pixels, as the field was drawn.
        let size = f32::from_bits(key.size) * scale;
        let mut buffer = Buffer::new(fonts, Metrics::new(size, (size * 1.3).ceil()));
        buffer.set_wrap(Wrap::None);
        let family = if key.font == "monospace" { Family::Monospace } else { Family::Name(key.font) };
        buffer.set_text(key.text, &Attrs::new().family(family), Shaping::Advanced, None);
        buffer.shape_until_scroll(fonts, false);
        HitLine { buffer, size, scale }
    }

    /// Returns the byte offset at `x_pos` within a field of the given `width`.
    /// Accounts for scrolling to show the caret at `cursor`.
    /// Returns `None` where there is no text.
    fn hit(&self, width: f32, cursor: usize, x_pos: f32) -> Option<usize> {
        let (width, x_pos) = (width * self.scale, x_pos * self.scale);
        let cursor_x =
            self.buffer.cursor_position(&cosmic_text::Cursor::new(0, cursor)).map(|position| position.0).unwrap_or(0.0);
        let scroll = (cursor_x - width + 8.0 * self.scale).max(0.0).ceil();
        self.buffer.hit(x_pos + scroll, self.size * 0.6).map(|hit| hit.index)
    }
}

pub struct Text {
    fonts: Option<FontSystem>,
    swash: SwashCache,
    cache: TwoGen<Key<String>, TextImage>,
    rich: TwoGen<OwnedRichKey, RichImage>,
    /// Wrapped rows of multi-line fields, see [`Text::rows`].
    rows: TwoGen<RowsKey<String>, Vec<Range<usize>>>,
    /// Cache of shaped lines for single-line fields. See [`Text::field_hit`].
    hits: TwoGen<HitKey<String>, Arc<HitLine>>,
    /// Sizes measured without drawing, see [`Text::styled_size`].
    sizes: TwoGen<Key<String>, (f64, f64)>,
    rich_sizes: TwoGen<OwnedRichKey, (f64, f64)>,
    /// Physical pixels per logical pixel: text is laid out in logical
    /// pixels and rasterised this much larger, so it stays sharp.
    scale: f32,
}

impl Default for Text {
    fn default() -> Self {
        Text {
            fonts: None,
            swash: SwashCache::new(),
            cache: TwoGen::new(CACHE_LIMIT),
            rich: TwoGen::new(CACHE_LIMIT),
            rows: TwoGen::new(CACHE_LIMIT),
            hits: TwoGen::new(HITS_LIMIT),
            sizes: TwoGen::new(SIZES_LIMIT),
            rich_sizes: TwoGen::new(SIZES_LIMIT),
            scale: 1.0,
        }
    }
}

/// Plain text laid out for drawing, cut short with "..." where it must be.
struct PlainShaped {
    buffer: Buffer,
    metrics: Metrics,
    /// The widest it may be, in physical pixels.
    max_width: i32,
    /// Wrapped to lines rather than kept on one.
    wrapped: bool,
    /// Its widest line, in physical pixels.
    width: f32,
}

/// Lays out plain text as [`Text::styled`] draws it, without drawing it.
fn shape_plain(fonts: &mut FontSystem, key: &Key<&str>, scale: f32) -> PlainShaped {
    let size = key.size_tenths as f32 / 10.0 * scale;
    let max_width = (key.max_width as f32 * scale).floor() as i32;
    let metrics = Metrics::new(size, (size * 1.3).ceil());
    let attrs = Attrs::new()
        .family(if key.font == "monospace" { Family::Monospace } else { Family::Name(key.font) })
        .weight(Weight(key.weight));

    // Measure; if too wide (or too many lines), drop characters until it fits with "...".
    let mut buffer = Buffer::new(fonts, metrics);
    let wrapped = key.lines > 0 && key.field.is_none();
    if wrapped {
        buffer.set_wrap(Wrap::WordOrGlyph);
        buffer.set_size(Some(max_width as f32), None);
    } else {
        buffer.set_wrap(Wrap::None);
    }
    let max_lines = key.lines as usize;
    let width_of = |buffer: &mut Buffer, fonts: &mut FontSystem, sample: &str| {
        buffer.set_text(sample, &attrs, Shaping::Advanced, None);
        buffer.shape_until_scroll(fonts, false);
        buffer.layout_runs().map(|run| run.line_w).fold(0.0f32, f32::max)
    };
    // Too long: wider than allowed on one line, or more lines than allowed when wrapping.
    let exceeds = |buffer: &Buffer, width: f32| {
        if wrapped { buffer.layout_runs().count() > max_lines } else { width > max_width as f32 }
    };
    let mut width = width_of(&mut buffer, fonts, key.text);
    if key.field.is_none() && exceeds(&buffer, width) {
        let chars: Vec<char> = key.text.chars().collect();
        let (mut low, mut high) = (0usize, chars.len());
        while low < high {
            let mid = (low + high).div_ceil(2);
            let candidate: String = chars[..mid].iter().collect::<String>().trim_end().to_string() + "...";
            let candidate_width = width_of(&mut buffer, fonts, &candidate);
            if !exceeds(&buffer, candidate_width) {
                low = mid;
            } else {
                high = mid - 1;
            }
        }
        let shown = chars[..low].iter().collect::<String>().trim_end().to_string() + "...";
        width = width_of(&mut buffer, fonts, &shown);
    }
    PlainShaped { buffer, metrics, max_width, wrapped, width }
}

/// The size of plain text in physical pixels, as [`Text::styled`] draws it.
fn plain_pixels(shaped: &PlainShaped, field: bool) -> (i32, i32) {
    let pixel_width = if field { shaped.max_width.max(1) } else { shaped.width.ceil().max(1.0) as i32 };
    let rows = if shaped.wrapped { shaped.buffer.layout_runs().count().max(1) } else { 1 };
    (pixel_width, (shaped.metrics.line_height * rows as f32).ceil() as i32)
}

/// Rich text laid out for drawing: the buffer at its final size, the spans
/// shown (cut short with "..." past its lines) and its size in pixels.
struct RichShaped {
    buffer: Buffer,
    spans: Vec<Span>,
    pixel_width: i32,
    pixel_height: i32,
}

/// The cache key for rich text, or `None` for nothing to show.
fn rich_key<'key>(
    spans: &'key [Span],
    font: &'key str,
    style: RichStyle,
    max_width: f32,
) -> Option<RichKey<&'key [Span], &'key str>> {
    if spans.iter().all(|span| span.text.is_empty()) || max_width < 4.0 {
        return None;
    }
    Some(RichKey {
        spans,
        font,
        size_tenths: (style.size * 10.0).round() as u32,
        colour: style.colour.straight_rgba8(),
        accent: style.accent.straight_rgba8(),
        max_width: max_width.floor() as i32,
        weight: style.weight,
        lines: style.lines.max(1),
        mono: style.mono,
    })
}

/// Lays out rich text as [`Text::rich`] draws it, without drawing it.
fn shape_rich(fonts: &mut FontSystem, key: &RichKey<&[Span], &str>, scale: f32) -> RichShaped {
    let size = key.size_tenths as f32 / 10.0 * scale;
    let max_width = key.max_width as f32 * scale;
    let metrics = Metrics::new(size, (size * 1.4).ceil());
    let family = if key.mono || key.font == "monospace" { Family::Monospace } else { Family::Name(key.font) };
    let base = Attrs::new().family(family).weight(Weight(key.weight));
    let [accent_red, accent_green, accent_blue, accent_alpha] = key.accent;
    let accent = Color::rgba(accent_red, accent_green, accent_blue, accent_alpha);
    let [red, green, blue, alpha] = key.colour;
    // Links and code by their place in the spans, counted from 1 (0 is
    // neither), to find them in the layout.
    let attrs = |span: &Span, index: usize| {
        let mut attrs = base.clone();
        if span.marks.bold {
            attrs = attrs.weight(Weight(key.weight.max(Weight::SEMIBOLD.0) + 100));
        }
        if span.marks.italic {
            attrs = attrs.style(cosmic_text::Style::Italic);
        }
        if span.marks.code {
            attrs =
                attrs.family(Family::Monospace).color(Color::rgba(red, green, blue, (alpha as u32 * 85 / 100) as u8));
        }
        if span.marks.strike {
            attrs = attrs.strikethrough();
        }
        if span.link.is_some() {
            attrs = attrs.color(accent).underline(UnderlineStyle::Single);
        }
        if span.link.is_some() || span.marks.code {
            attrs = attrs.metadata(index + 1);
        }
        attrs
    };
    let mut buffer = Buffer::new(fonts, metrics);
    buffer.set_wrap(Wrap::WordOrGlyph);
    buffer.set_size(Some(max_width), None);
    let layout = |buffer: &mut Buffer, fonts: &mut FontSystem, spans: &[Span]| {
        let list: Vec<(&str, Attrs)> =
            spans.iter().enumerate().map(|(index, span)| (span.text.as_str(), attrs(span, index))).collect();
        buffer.set_rich_text(list, &base, Shaping::Advanced, None);
        buffer.shape_until_scroll(fonts, false);
        buffer.layout_runs().count()
    };
    let mut spans = key.spans.to_vec();
    if layout(&mut buffer, fonts, &spans) > key.lines as usize {
        let total: usize = key.spans.iter().map(|span| span.text.chars().count()).sum();
        let (mut low, mut high) = (0usize, total);
        while low < high {
            let mid = (low + high).div_ceil(2);
            if layout(&mut buffer, fonts, &cut_spans(key.spans, mid)) <= key.lines as usize {
                low = mid;
            } else {
                high = mid - 1;
            }
        }
        spans = cut_spans(key.spans, low);
        layout(&mut buffer, fonts, &spans);
    }
    let width = buffer.layout_runs().map(|run| run.line_w).fold(0.0f32, f32::max);
    let rows = buffer.layout_runs().count().max(1);
    // Room for the shading behind code at the end of a line.
    let pixel_width = width.ceil().max(1.0) as i32 + (3.0 * scale).ceil() as i32;
    let pixel_height = (metrics.line_height * rows as f32).ceil() as i32;
    buffer.set_size(Some(max_width), Some(pixel_height as f32));
    RichShaped { buffer, spans, pixel_width, pixel_height }
}

/// Paints a glyph's coverage at (`x_pos`, `y_pos`), premultiplied "over" what
/// is already in the `width` x `height` pixels.
fn blend(pixels: &mut [u8], width: i32, height: i32, (x_pos, y_pos): (i32, i32), colour: Color) {
    let src_alpha = colour.a();
    if src_alpha == 0 || x_pos < 0 || y_pos < 0 || x_pos >= width || y_pos >= height {
        return;
    }
    let offset = ((y_pos * width + x_pos) * 4) as usize;
    let alpha_u32 = u32::from(src_alpha);
    if src_alpha == 255 || pixels[offset + 3] == 0 {
        pixels[offset] = ((u32::from(colour.r()) * alpha_u32 + 127) / 255) as u8;
        pixels[offset + 1] = ((u32::from(colour.g()) * alpha_u32 + 127) / 255) as u8;
        pixels[offset + 2] = ((u32::from(colour.b()) * alpha_u32 + 127) / 255) as u8;
        pixels[offset + 3] = src_alpha;
        return;
    }
    let inv_alpha = 255 - alpha_u32;
    let src_rgb = [u32::from(colour.r()), u32::from(colour.g()), u32::from(colour.b())];
    for channel in 0..3 {
        let blended = (src_rgb[channel] * alpha_u32 + u32::from(pixels[offset + channel]) * inv_alpha + 127) / 255;
        pixels[offset + channel] = blended.min(255) as u8;
    }
    let blended_alpha = alpha_u32 + (u32::from(pixels[offset + 3]) * inv_alpha + 127) / 255;
    pixels[offset + 3] = blended_alpha.min(255) as u8;
}

/// The first `chars` characters of `spans`, ended in "...".
fn cut_spans(spans: &[Span], mut chars: usize) -> Vec<Span> {
    let mut out = Vec::new();
    for span in spans {
        let count = span.text.chars().count();
        if count < chars {
            out.push(span.clone());
            chars -= count;
            continue;
        }
        let text: String = span.text.chars().take(chars).collect();
        out.push(Span { text: text.trim_end().to_string() + "...", ..span.clone() });
        return out;
    }
    out
}

impl Text {
    /// Entries and texture bytes of the plain and rich text caches, for
    /// `tileception msg caches`.
    pub fn stats(&self) -> ((usize, usize), (usize, usize)) {
        let pixels = f64::from(self.scale) * f64::from(self.scale);
        let bytes = |image: &TextImage| (image.width * image.height * pixels * 4.0) as usize;
        let sum = |images: &mut dyn Iterator<Item = &TextImage>| {
            images.fold((0, 0), |(count, total), image| (count + 1, total + bytes(image)))
        };
        (sum(&mut self.cache.values()), sum(&mut self.rich.values().map(|rich| &rich.image)))
    }

    /// Drops cached images, for example after the theme changed.
    pub fn clear(&mut self) {
        self.cache.clear();
        self.rich.clear();
        self.rows.clear();
        self.hits.clear();
        self.sizes.clear();
        self.rich_sizes.clear();
    }

    /// Rasterises at a new output scale from now on.
    pub fn set_scale(&mut self, scale: f32) {
        if self.scale != scale {
            self.scale = scale;
            self.clear();
        }
    }

    /// Spans of bold, italic, code and links, wrapped at word boundaries
    /// to `max_width`.
    /// The size [`Text::rich`] gives these spans, in logical pixels, laid out
    /// but not drawn: for measuring many texts of which few are shown.
    pub fn rich_size(&mut self, spans: &[Span], font: &str, style: RichStyle, max_width: f32) -> Option<(f64, f64)> {
        let key = rich_key(spans, font, style, max_width)?;
        if let Some(hit) = self.rich.get(&key) {
            return Some((hit.image.width, hit.image.height));
        }
        if let Some(size) = self.rich_sizes.get(&key) {
            return Some(*size);
        }
        let scale = self.scale;
        let fonts = self.fonts.get_or_insert_with(FontSystem::new);
        let shaped = shape_rich(fonts, &key, scale);
        let size =
            (f64::from(shaped.pixel_width) / f64::from(scale), f64::from(shaped.pixel_height) / f64::from(scale));
        self.rich_sizes.insert(key.owned(), size);
        Some(size)
    }

    /// Styled spans as an image, with its text and glyphs for selecting
    /// them ([`Detail::GLYPHS`]).
    pub fn rich(&mut self, spans: &[Span], font: &str, style: RichStyle, max_width: f32) -> Option<RichImage> {
        let key = rich_key(spans, font, style, max_width)?;
        if let Some(hit) = self.rich.get(&key) {
            return Some(hit.clone());
        }
        let image = self.render_rich(&key)?;
        self.rich.insert(key.owned(), image.clone());
        Some(image)
    }

    fn render_rich(&mut self, key: &RichKey<&[Span], &str>) -> Option<RichImage> {
        let scale = self.scale;
        let fonts = self.fonts.get_or_insert_with(FontSystem::new);
        let RichShaped { buffer, spans, pixel_width, pixel_height } = shape_rich(fonts, key, scale);
        let [red, green, blue, alpha] = key.colour;
        let mut buffer = buffer;

        // Where the links and code are: their glyphs, a rectangle per line.
        let mut marked: Vec<([f32; 4], &Span)> = Vec::new();
        for run in buffer.layout_runs() {
            let mut current: Option<(usize, f32, f32)> = None;
            let mut close = |current: &mut Option<(usize, f32, f32)>| {
                if let Some((index, start_x, end_x)) = current.take()
                    && let Some(span) = spans.get(index - 1)
                {
                    marked.push(([start_x, run.line_top, end_x - start_x, run.line_height], span));
                }
            };
            for glyph in run.glyphs {
                match current {
                    Some((index, _, ref mut end_x)) if index == glyph.metadata => *end_x = glyph.x + glyph.w,
                    _ => {
                        close(&mut current);
                        if glyph.metadata > 0 {
                            current = Some((glyph.metadata, glyph.x, glyph.x + glyph.w));
                        }
                    }
                }
            }
            close(&mut current);
        }

        let mut pixels = vec![0u8; (pixel_width * pixel_height * 4) as usize];
        // Code is shaded, faintly in the text's own colour.
        let shade = [red, green, blue].map(|channel| (channel as u32 * 28 / 255) as u8);
        for ([span_x, span_y, span_width, span_height], _) in
            marked.iter().filter(|(_, span)| span.marks.code && span.link.is_none())
        {
            let pad = 2.0 * scale;
            let (left, right) =
                (((span_x - pad).floor() as i32).max(0), ((span_x + span_width + pad).ceil() as i32).min(pixel_width));
            let (top, bottom) = (
                ((span_y + span_height * 0.12).floor() as i32).max(0),
                ((span_y + span_height * 0.92).ceil() as i32).min(pixel_height),
            );
            for pixel_y in top..bottom {
                for pixel_x in left..right {
                    let offset = ((pixel_y * pixel_width + pixel_x) * 4) as usize;
                    pixels[offset..offset + 4].copy_from_slice(&[shade[0], shade[1], shade[2], 28]);
                }
            }
        }
        buffer.draw(
            fonts,
            &mut self.swash,
            Color::rgba(red, green, blue, alpha),
            |glyph_x, glyph_y, glyph_width, glyph_height, colour| {
                for delta_y in 0..glyph_height as i32 {
                    for delta_x in 0..glyph_width as i32 {
                        blend(&mut pixels, pixel_width, pixel_height, (glyph_x + delta_x, glyph_y + delta_y), colour);
                    }
                }
            },
        );
        let links = marked
            .into_iter()
            .filter_map(|(rect, span)| Some((rect.map(|coord| coord / scale), span.link.clone()?)))
            .collect();
        let (text, glyphs) = glyph_boxes(&buffer, scale, 0.0);
        let buffer = MemoryRenderBuffer::from_slice(
            &pixels,
            Fourcc::Abgr8888,
            (pixel_width, pixel_height),
            1,
            Transform::Normal,
            None,
        );
        let (width, height) = (f64::from(pixel_width) / f64::from(scale), f64::from(pixel_height) / f64::from(scale));
        let image = TextImage { buffer, width, height, text, glyphs, ink: None, detail: Detail::GLYPHS };
        Some(RichImage { image, links })
    }

    /// One line of text, shortened with "..." to fit `max_width` pixels.
    pub fn line(
        &mut self,
        text: &str,
        font: &str,
        size: f32,
        colour: Colour,
        max_width: f32,
        bold: bool,
    ) -> Option<TextImage> {
        let weight = if bold { Weight::SEMIBOLD.0 } else { Weight::NORMAL.0 };
        self.styled(text, font, size, colour, max_width, weight, 0)
    }

    /// Text at a given weight (100 to 900). With `lines` above 0 it wraps
    /// at word boundaries to `max_width` and ends in "..." after that many lines.
    #[allow(clippy::too_many_arguments, reason = "plain drawing parameters, all needed for the cache key")]
    pub fn styled(
        &mut self,
        text: &str,
        font: &str,
        size: f32,
        colour: Colour,
        max_width: f32,
        weight: u16,
        lines: u8,
    ) -> Option<TextImage> {
        self.styled_with(text, font, size, colour, max_width, weight, lines, Detail::NONE)
    }

    /// Like [`Text::styled`], but also computes the extra metadata requested in `detail`.
    #[allow(clippy::too_many_arguments, reason = "mirrors `styled` plus requested metadata flags")]
    pub fn styled_with(
        &mut self,
        text: &str,
        font: &str,
        size: f32,
        colour: Colour,
        max_width: f32,
        weight: u16,
        lines: u8,
        detail: Detail,
    ) -> Option<TextImage> {
        if text.is_empty() || max_width < 4.0 {
            return None;
        }
        let key = Key {
            text,
            font,
            size_tenths: (size * 10.0).round() as u32,
            colour: colour.straight_rgba8(),
            // Up, not down: a width measured from this text must fit it again,
            // also once multiplied by a fractional scale.
            max_width: max_width.ceil() as i32,
            weight,
            lines,
            field: None,
        };
        self.plain(&key, detail)
    }

    /// Returns a cached image for `key` covering at least `detail`, re-rendering
    /// with the union of old and requested flags if the cached entry lacks them.
    fn plain(&mut self, key: &Key<&str>, detail: Detail) -> Option<TextImage> {
        let had = match self.cache.get(key) {
            Some(hit) if hit.detail.covers(detail) => return Some(hit.clone()),
            Some(hit) => hit.detail,
            None => Detail::NONE,
        };
        let image = self.render(key, detail.and(had))?;
        self.cache.insert(key.owned(), image.clone());
        Some(image)
    }

    /// The size [`Text::styled`] gives this text, in logical pixels, laid
    /// out but not drawn: for measuring many texts of which few are shown.
    #[allow(clippy::too_many_arguments, reason = "the same parameters as `styled`, all in the cache key")]
    pub fn styled_size(
        &mut self,
        text: &str,
        font: &str,
        size: f32,
        colour: Colour,
        max_width: f32,
        weight: u16,
        lines: u8,
    ) -> Option<(f64, f64)> {
        if text.is_empty() || max_width < 4.0 {
            return None;
        }
        let key = Key {
            text,
            font,
            size_tenths: (size * 10.0).round() as u32,
            colour: colour.straight_rgba8(),
            max_width: max_width.ceil() as i32,
            weight,
            lines,
            field: None,
        };
        if let Some(hit) = self.cache.get(&key) {
            return Some((hit.width, hit.height));
        }
        if let Some(size) = self.sizes.get(&key) {
            return Some(*size);
        }
        let scale = self.scale;
        let fonts = self.fonts.get_or_insert_with(FontSystem::new);
        let (pixel_width, pixel_height) = plain_pixels(&shape_plain(fonts, &key, scale), false);
        let size = (f64::from(pixel_width) / f64::from(scale), f64::from(pixel_height) / f64::from(scale));
        self.sizes.insert(key.owned(), size);
        Some(size)
    }

    pub fn field(
        &mut self,
        text: &str,
        font: &str,
        size: f32,
        colour: Colour,
        width: f32,
        field: Field,
    ) -> Option<TextImage> {
        self.field_with(text, font, size, colour, width, field, Detail::NONE)
    }

    /// Like [`Text::field`], but also computes the extra metadata requested in `detail`.
    #[allow(clippy::too_many_arguments, reason = "mirrors `field` plus requested metadata flags")]
    pub fn field_with(
        &mut self,
        text: &str,
        font: &str,
        size: f32,
        colour: Colour,
        width: f32,
        field: Field,
        detail: Detail,
    ) -> Option<TextImage> {
        let key = Key {
            text,
            font,
            size_tenths: (size * 10.0).round() as u32,
            colour: colour.straight_rgba8(),
            max_width: width.floor().max(1.0) as i32,
            weight: Weight::NORMAL.0,
            lines: 0,
            field: Some(field),
        };
        self.plain(&key, detail)
    }

    /// Splits text into rows that fit `width`, wrapping between words, or
    /// inside a word too long for a row, as wrapped labels do. Each newline
    /// starts a row. Rows are byte ranges that together cover the text apart
    /// from its newlines, so every caret position falls in a row.
    pub fn rows(&mut self, text: &str, font: &str, size: f32, width: f32) -> Vec<Range<usize>> {
        let key =
            RowsKey { text, font, size_tenths: (size * 10.0).round() as u32, width: width.floor().max(1.0) as i32 };
        if let Some(rows) = self.rows.get(&key) {
            return rows.clone();
        }
        let fonts = self.fonts.get_or_insert_with(FontSystem::new);
        // In physical pixels, as the rows are drawn.
        let size = size * self.scale;
        let mut buffer = Buffer::new(fonts, Metrics::new(size, (size * 1.3).ceil()));
        buffer.set_wrap(Wrap::WordOrGlyph);
        buffer.set_size(Some(key.width as f32 * self.scale), None);
        let family = if font == "monospace" { Family::Monospace } else { Family::Name(font) };
        let mut rows = Vec::new();
        let mut start = 0;
        for line in text.split('\n') {
            buffer.set_text(line, &Attrs::new().family(family), Shaping::Advanced, None);
            buffer.shape_until_scroll(fonts, false);
            // Where each visual row begins within the line; the first row
            // always begins at the line's start.
            let mut breaks: Vec<usize> = buffer
                .layout_runs()
                .skip(1)
                .filter_map(|run| run.glyphs.iter().map(|glyph| glyph.start).min())
                .filter(|&offset| offset > 0 && offset < line.len())
                .collect();
            breaks.sort_unstable();
            breaks.dedup();
            let mut row_start = 0;
            for offset in breaks.into_iter().chain([line.len()]) {
                rows.push(start + row_start..start + offset);
                row_start = offset;
            }
            start += line.len() + 1;
        }
        let owned =
            RowsKey { text: text.to_owned(), font: font.to_owned(), size_tenths: key.size_tenths, width: key.width };
        self.rows.insert(owned, rows.clone());
        rows
    }

    /// Returns the byte offset in `text` at `x_pos` from the left edge of a
    /// field drawn by [`Text::field`]. Caches shaped lines up to [`HIT_TEXT_LIMIT`]
    /// for reuse on each pointer move during a drag.
    /// Use [`Text::field_hit_once`] for secrets shown in plain text.
    pub fn field_hit(&mut self, text: &str, font: &str, size: f32, width: f32, cursor: usize, x_pos: f32) -> usize {
        if text.len() > HIT_TEXT_LIMIT {
            return self.field_hit_once(text, font, size, width, cursor, x_pos);
        }
        let key = HitKey { text, font, size: size.to_bits(), scale: self.scale.to_bits() };
        let line = match self.hits.get(&key) {
            Some(line) => Arc::clone(line),
            None => {
                let line = Arc::new(HitLine::shape(self.fonts.get_or_insert_with(FontSystem::new), &key));
                self.hits.insert(key.owned(), Arc::clone(&line));
                line
            }
        };
        line.hit(width, cursor, x_pos).unwrap_or(text.len())
    }

    /// Returns the same offset as [`Text::field_hit`] without caching the text
    /// or its shaped line. Use this for visible secrets such as revealed passwords.
    pub fn field_hit_once(
        &mut self,
        text: &str,
        font: &str,
        size: f32,
        width: f32,
        cursor: usize,
        x_pos: f32,
    ) -> usize {
        let key = HitKey { text, font, size: size.to_bits(), scale: self.scale.to_bits() };
        let line = HitLine::shape(self.fonts.get_or_insert_with(FontSystem::new), &key);
        line.hit(width, cursor, x_pos).unwrap_or(text.len())
    }

    fn render(&mut self, key: &Key<&str>, detail: Detail) -> Option<TextImage> {
        let scale = self.scale;
        // Loading the system fonts takes a moment, so it waits for the first text.
        let fonts = self.fonts.get_or_insert_with(FontSystem::new);
        let shaped = shape_plain(fonts, key, scale);
        let (pixel_width, pixel_height) = plain_pixels(&shaped, key.field.is_some());
        let PlainShaped { mut buffer, max_width, wrapped, .. } = shaped;
        let cursor_x = |index| {
            buffer.cursor_position(&cosmic_text::Cursor::new(0, index)).map(|position| position.0).unwrap_or(0.0)
        };
        let caret = key.field.map(|field| cursor_x(field.cursor)).unwrap_or(0.0);
        let selection = key
            .field
            .and_then(|field| field.anchor.map(|anchor| (cursor_x(anchor).min(caret), cursor_x(anchor).max(caret))));
        let scroll = if key.field.is_some() { (caret - max_width as f32 + 8.0 * scale).max(0.0).ceil() } else { 0.0 };
        if wrapped {
            buffer.set_size(Some(max_width as f32), Some(pixel_height as f32));
        } else {
            buffer.set_size(Some(pixel_width as f32 + 1.0), Some(pixel_height as f32));
        }

        let [red, green, blue, alpha] = key.colour;
        let mut pixels = vec![0u8; (pixel_width * pixel_height * 4) as usize];
        if let (Some(field), Some((start, end))) = (key.field, selection) {
            let alpha = field.accent[3] / 4;
            let colour = [
                field.accent[0] as u32 * alpha as u32 / 255,
                field.accent[1] as u32 * alpha as u32 / 255,
                field.accent[2] as u32 * alpha as u32 / 255,
                alpha as u32,
            ]
            .map(|channel| channel as u8);
            for pixel_y in 0..pixel_height {
                for pixel_x in ((start - scroll).floor() as i32).max(0)..((end - scroll).ceil() as i32).min(pixel_width)
                {
                    let offset = ((pixel_y * pixel_width + pixel_x) * 4) as usize;
                    pixels[offset..offset + 4].copy_from_slice(&colour);
                }
            }
        }
        buffer.draw(
            fonts,
            &mut self.swash,
            Color::rgba(red, green, blue, alpha),
            |glyph_x, glyph_y, glyph_width, glyph_height, colour| {
                for delta_y in 0..glyph_height as i32 {
                    for delta_x in 0..glyph_width as i32 {
                        blend(
                            &mut pixels,
                            pixel_width,
                            pixel_height,
                            (glyph_x + delta_x - scroll as i32, glyph_y + delta_y),
                            colour,
                        );
                    }
                }
            },
        );
        if let Some(field) = key.field.filter(|field| field.visible) {
            let caret_x = ((caret - scroll).round() as i32).clamp(0, pixel_width - 1);
            let [accent_red, accent_green, accent_blue, accent_alpha] = field.accent;
            let colour = [
                accent_red as u32 * accent_alpha as u32 / 255,
                accent_green as u32 * accent_alpha as u32 / 255,
                accent_blue as u32 * accent_alpha as u32 / 255,
                accent_alpha as u32,
            ]
            .map(|channel| channel as u8);
            // One logical pixel wide.
            let caret_w = scale.round().max(1.0) as i32;
            for pixel_y in 1..pixel_height - 1 {
                for pixel_x in caret_x..(caret_x + caret_w).min(pixel_width) {
                    let offset = ((pixel_y * pixel_width + pixel_x) * 4) as usize;
                    pixels[offset..offset + 4].copy_from_slice(&colour);
                }
            }
        }
        let (text, glyphs) =
            if detail.glyphs { glyph_boxes(&buffer, scale, scroll) } else { (Arc::default(), Arc::default()) };
        let ink = if detail.ink { ink(&pixels, pixel_width, scale) } else { None };
        let buffer = MemoryRenderBuffer::from_slice(
            &pixels,
            Fourcc::Abgr8888,
            (pixel_width, pixel_height),
            1,
            Transform::Normal,
            None,
        );
        let (width, height) = (f64::from(pixel_width) / f64::from(scale), f64::from(pixel_height) / f64::from(scale));
        Some(TextImage { buffer, width, height, text, glyphs, ink, detail })
    }

    /// One line of text as premultiplied RGBA pixels, `size` pixels high
    /// whatever the output's scale, for drawing into a picture (the marks
    /// on an area screenshot). Returns the pixels, their width and height.
    pub fn pixels(
        &mut self,
        text: &str,
        font: &str,
        size: f32,
        colour: [u8; 4],
        bold: bool,
    ) -> Option<(Vec<u8>, u32, u32)> {
        if text.is_empty() || size < 1.0 {
            return None;
        }
        let fonts = self.fonts.get_or_insert_with(FontSystem::new);
        let metrics = Metrics::new(size, (size * 1.3).ceil());
        let weight = if bold { Weight::BOLD } else { Weight::NORMAL };
        let attrs = Attrs::new()
            .family(if font == "monospace" { Family::Monospace } else { Family::Name(font) })
            .weight(weight);
        let mut buffer = Buffer::new(fonts, metrics);
        buffer.set_wrap(Wrap::None);
        buffer.set_text(text, &attrs, Shaping::Advanced, None);
        buffer.shape_until_scroll(fonts, false);
        let width = buffer.layout_runs().map(|run| run.line_w).fold(0.0f32, f32::max).ceil().max(1.0) as i32;
        let height = metrics.line_height.ceil() as i32;
        buffer.set_size(Some(width as f32 + 1.0), Some(height as f32));
        let mut pixels = vec![0u8; (width * height * 4) as usize];
        let [red, green, blue, alpha] = colour;
        buffer.draw(
            fonts,
            &mut self.swash,
            Color::rgba(red, green, blue, alpha),
            |left, top, glyph_w, glyph_h, colour| {
                for delta_y in 0..glyph_h as i32 {
                    for delta_x in 0..glyph_w as i32 {
                        blend(&mut pixels, width, height, (left + delta_x, top + delta_y), colour);
                    }
                }
            },
        );
        Some((pixels, width as u32, height as u32))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 4×3 image with `opaque` pixels fully covered and `faint` ones at a
    /// quarter.
    fn pixels(opaque: &[(usize, usize)], faint: &[(usize, usize)]) -> Vec<u8> {
        let mut pixels = vec![0; 4 * 3 * 4];
        for (&(x_pos, y_pos), alpha) in
            opaque.iter().map(|place| (place, 255)).chain(faint.iter().map(|place| (place, 64)))
        {
            pixels[(y_pos * 4 + x_pos) * 4 + 3] = alpha;
        }
        pixels
    }

    #[test]
    fn ink_covers_the_drawn_pixels_without_their_faint_edges() {
        let ink = ink(&pixels(&[(1, 1), (2, 1)], &[(0, 0), (3, 2)]), 4, 1.0).expect("pixels were drawn");
        assert_eq!(ink, Ink { left: 1.0, top: 1.0, right: 3.0, bottom: 2.0 });
        assert_eq!(ink.centre(), (2.0, 1.5));
    }

    #[test]
    fn ink_is_in_logical_pixels() {
        let ink = ink(&pixels(&[(1, 1), (2, 2)], &[]), 4, 2.0).expect("pixels were drawn");
        assert_eq!(ink, Ink { left: 0.5, top: 0.5, right: 1.5, bottom: 1.5 });
    }

    #[test]
    fn nothing_drawn_has_no_ink() {
        assert_eq!(ink(&pixels(&[], &[]), 4, 1.0), None);
    }

    fn label(text: &str) -> Key<&str> {
        Key {
            text,
            font: "sans-serif",
            size_tenths: 110,
            colour: [255; 4],
            max_width: 200,
            weight: 400,
            lines: 0,
            field: None,
        }
    }

    #[test]
    fn borrowed_keys_find_owned_ones() {
        let mut cache = TwoGen::new(4);
        cache.insert(label("Files").owned(), 1);
        assert_eq!(cache.get(&label("Files")), Some(&1));
        assert_eq!(cache.get(&Key { weight: 600, ..label("Files") }), None);
        assert_eq!(cache.get(&label("File")), None);

        let spans = [Span::plain("Some "), Span { link: Some("https://example.org".into()), ..Span::plain("link") }];
        let style = RichStyle {
            size: 11.0,
            colour: Colour::TRANSPARENT,
            accent: Colour::TRANSPARENT,
            weight: 400,
            lines: 3,
            mono: false,
        };
        let rich = rich_key(&spans, "sans-serif", style, 300.0).expect("there is text");
        let mut rich_cache = TwoGen::new(4);
        rich_cache.insert(rich.owned(), 2);
        assert_eq!(rich_cache.get(&rich), Some(&2));
        assert_eq!(rich_cache.get(&RichKey { spans: &spans[..1], ..rich }), None);

        let rows = RowsKey { text: "one\ntwo", font: "monospace", size_tenths: 110, width: 80 };
        let mut rows_cache = TwoGen::new(4);
        rows_cache
            .insert(RowsKey { text: rows.text.to_owned(), font: rows.font.to_owned(), size_tenths: 110, width: 80 }, 3);
        assert_eq!(rows_cache.get(&rows), Some(&3));
        assert_eq!(rows_cache.get(&RowsKey { width: 81, ..rows }), None);

        let hit = HitKey { text: "Files", font: "monospace", size: 11.0f32.to_bits(), scale: 1.0f32.to_bits() };
        let mut hits_cache = TwoGen::new(4);
        hits_cache.insert(hit.owned(), 4);
        assert_eq!(hits_cache.get(&hit), Some(&4));
        assert_eq!(hits_cache.get(&HitKey { text: "File", ..hit }), None);
        assert_eq!(hits_cache.get(&HitKey { size: 11.04f32.to_bits(), ..hit }), None);
        assert_eq!(hits_cache.get(&HitKey { scale: 2.0f32.to_bits(), ..hit }), None);
    }

    /// Shapes the line for one lookup and returns the offset as [`Text::field_hit`] would.
    fn uncached_hit(
        fonts: &mut FontSystem,
        scale: f32,
        text: &str,
        size: f32,
        width: f32,
        cursor: usize,
        x_pos: f32,
    ) -> usize {
        let (size, width, x_pos) = (size * scale, width * scale, x_pos * scale);
        let mut buffer = Buffer::new(fonts, Metrics::new(size, (size * 1.3).ceil()));
        buffer.set_wrap(Wrap::None);
        buffer.set_text(text, &Attrs::new().family(Family::Name("sans-serif")), Shaping::Advanced, None);
        buffer.shape_until_scroll(fonts, false);
        let cursor_x = buffer.cursor_position(&cosmic_text::Cursor::new(0, cursor)).map_or(0.0, |position| position.0);
        let scroll = (cursor_x - width + 8.0 * scale).max(0.0).ceil();
        buffer.hit(x_pos + scroll, size * 0.6).map_or(text.len(), |hit| hit.index)
    }

    #[test]
    fn cached_field_hits_equal_uncached_ones() {
        const WIDTH: f32 = 120.0;
        let long = "A line much longer than its field, with accents: één café, and then some more";
        let mut fonts = FontSystem::new();
        let mut text = Text::default();
        for scale in [1.0, 1.5, 2.0] {
            text.set_scale(scale);
            assert_eq!(text.hits.iter().count(), 0, "a new scale drops the shaped lines");
            // The last two sizes fall between tenths, as in themes and the Wizard's scaling.
            for size in [12.5, 13.04, 13.0 * 1.08] {
                for sample in ["", "Files", long] {
                    // Test the caret at both ends. At the end, a long line scrolls.
                    for cursor in [0, sample.len()] {
                        // Sweep the whole line in small steps to catch slight shifts. Include points past both ends.
                        for x_pos in (-10..700).map(|step| step as f32).chain([17.5, 5000.0]) {
                            let expected = uncached_hit(&mut fonts, scale, sample, size, WIDTH, cursor, x_pos);
                            // The first lookup for a line shapes it. Later lookups use the cache.
                            for _ in 0..2 {
                                let found = text.field_hit(sample, "sans-serif", size, WIDTH, cursor, x_pos);
                                assert_eq!(
                                    found, expected,
                                    "{sample:?} at {x_pos}, caret {cursor}, size {size}, scale {scale}"
                                );
                            }
                        }
                    }
                }
            }
            assert_eq!(text.hits.iter().count(), 9, "one shaped line for each text and size");
        }
        // After scrolling to the end, the same pointer position hits a later character.
        let start = text.field_hit(long, "sans-serif", 12.5, WIDTH, 0, 60.0);
        assert!(text.field_hit(long, "sans-serif", 12.5, WIDTH, long.len(), 60.0) > start);
        assert_eq!(text.field_hit(long, "sans-serif", 12.5, WIDTH, long.len(), 5000.0), long.len());
        text.clear();
        assert_eq!(text.hits.iter().count(), 0);
    }

    #[test]
    fn long_lines_are_not_kept() {
        let mut text = Text::default();
        let kept = "a".repeat(HIT_TEXT_LIMIT);
        assert_eq!(text.field_hit(&kept, "monospace", 12.0, 120.0, 0, f32::MAX), kept.len());
        assert_eq!(text.hits.iter().count(), 1);
        let long = "a".repeat(HIT_TEXT_LIMIT + 1);
        assert_eq!(text.field_hit(&long, "monospace", 12.0, 120.0, 0, f32::MAX), long.len());
        assert_eq!(text.hits.iter().count(), 1);
    }

    #[test]
    fn revealed_secrets_are_not_kept() {
        let mut text = Text::default();
        let mut input = crate::text_input::TextInput::new("hunter2");
        input.secret = true;
        input.click_masked(&mut text, "*", "monospace", 12.0, 120.0, 0.0, false);
        assert_eq!(input.cursor, 0);
        input.click_masked(&mut text, "*", "monospace", 12.0, 120.0, 100.0, true);
        assert_eq!(input.selection(), 0..7);
        assert_eq!(text.hits.iter().count(), 0);
        // With the password hidden, the cache stores only the mask.
        input.hidden = true;
        input.click_masked(&mut text, "*", "monospace", 12.0, 120.0, 100.0, false);
        assert_eq!(input.cursor, 7);
        assert!(text.hits.iter().map(|(key, _)| key.text.as_str()).eq(["*******"]));
    }

    #[test]
    fn detail_covers_what_it_has() {
        assert!(Detail::NONE.covers(Detail::NONE));
        assert!(Detail::INK.covers(Detail::NONE));
        assert!(!Detail::INK.covers(Detail::GLYPHS));
        assert!(!Detail::NONE.covers(Detail::INK));
        let both = Detail::INK.and(Detail::GLYPHS);
        assert!(both.covers(Detail::INK) && both.covers(Detail::GLYPHS));
    }

    #[test]
    fn detail_is_found_only_when_asked_for_and_kept_once_found() {
        let mut text = Text::default();
        let white = Colour::TRANSPARENT;
        let plain = text.styled("Files", "sans-serif", 11.0, white, 200.0, 400, 0).expect("there is text");
        assert_eq!(plain.detail, Detail::NONE);
        assert!(plain.ink.is_none() && plain.glyphs.is_empty() && plain.text.is_empty());
        // Asked for more, it is drawn again with both.
        let glyphs =
            text.styled_with("Files", "sans-serif", 11.0, white, 200.0, 400, 0, Detail::GLYPHS).expect("there is text");
        assert_eq!(&*glyphs.text, "Files");
        let inked =
            text.styled_with("Files", "sans-serif", 11.0, white, 200.0, 400, 0, Detail::INK).expect("there is text");
        assert_eq!(inked.detail, Detail::INK.and(Detail::GLYPHS));
        // And a plain caller is served the fuller image from the cache.
        let again = text.styled("Files", "sans-serif", 11.0, white, 200.0, 400, 0).expect("there is text");
        assert_eq!(again.detail, inked.detail);
    }

    #[test]
    fn blend_premultiplies_and_composites_over() {
        let mut buf = vec![0u8; 4];
        // Transparent source leaves destination untouched.
        blend(&mut buf, 1, 1, (0, 0), Color::rgba(200, 100, 50, 0));
        assert_eq!(buf, [0, 0, 0, 0]);
        // Onto empty destination: premultiplied straight write.
        blend(&mut buf, 1, 1, (0, 0), Color::rgba(200, 100, 50, 128));
        assert_eq!(buf, [100, 50, 25, 128]);
        // Translucent over existing pixel.
        blend(&mut buf, 1, 1, (0, 0), Color::rgba(0, 200, 100, 128));
        assert_eq!(buf, [50, 125, 63, 192]);
        // Opaque source replaces destination.
        blend(&mut buf, 1, 1, (0, 0), Color::rgba(10, 20, 30, 255));
        assert_eq!(buf, [10, 20, 30, 255]);
    }
}
