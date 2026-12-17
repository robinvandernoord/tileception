//! The range selector: a small dialog over a dimmed screen that asks which
//! part of a video or a recording a file action works on, for Trim, Bleep
//! a part and Silence a part in the drag reel.
//!
//! The files program first says how long the file plays and makes a strip
//! of frames, or a picture of the sound (`tileception-files probe`). The
//! dialog shows that strip with a handle at each end of the part, which
//! can be dragged, moved with the arrow keys, or set by typing a time in
//! the fields below it. The chosen part is then a job like any other, whose
//! result goes onto the window the file was let go of over, or beside it.

use std::path::PathBuf;

use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{element::memory::MemoryRenderBuffer, gles::GlesRenderer},
    },
    input::keyboard::keysyms,
    utils::Transform,
};
use tileception_core::{Point, Rect};
use tileception_files::media::{self, Cut, Probe, Span};
use tileception_notify::Urgency;

use crate::{
    Tileception,
    config::Mods,
    file_delivery::{Said, Target},
    file_jobs::Job,
    launcher::Paste,
    render::OutputElement,
    shapes::Shape,
    text_input::TextInput,
    theme::Colour,
    ui::{Button, Painter, PointerAction, PointerTarget, Style},
};

/// The shortest part that can be chosen, in milliseconds.
const SHORTEST: u64 = 100;
/// What the arrow keys move a handle by; with Shift, and with Page Up and
/// Page Down.
const STEP: u64 = 1000;
const FINE_STEP: u64 = 100;
const PAGE_STEP: u64 = 10_000;
/// The size of the preview the files program is asked for.
const PREVIEW: (u32, u32) = (960, 80);
const WIDTH: f64 = 760.0;
const HEIGHT: f64 = 290.0;
/// How near the pointer has to be to a handle to take it rather than move
/// the nearest one to where it pressed.
const GRAB: f64 = 12.0;

/// One end of the part.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Side {
    Start,
    End,
}

impl Side {
    fn index(self) -> usize {
        match self {
            Side::Start => 0,
            Side::End => 1,
        }
    }
}

/// The part chosen, always within the file and never shorter than
/// `SHORTEST` (or the file, if that is shorter).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Choice {
    duration: u64,
    start: u64,
    end: u64,
}

impl Choice {
    /// All of a file that plays this long.
    pub(crate) fn new(duration: u64) -> Choice {
        let duration = duration.max(1);
        Choice { duration, start: 0, end: duration }
    }

    fn gap(&self) -> u64 {
        SHORTEST.min(self.duration)
    }

    pub(crate) fn time(&self, side: Side) -> u64 {
        match side {
            Side::Start => self.start,
            Side::End => self.end,
        }
    }

    /// Puts one end at `time`, as near as it can go.
    pub(crate) fn set(&mut self, side: Side, time: u64) {
        match side {
            Side::Start => self.start = time.min(self.end.saturating_sub(self.gap())),
            Side::End => self.end = time.clamp(self.start + self.gap(), self.duration),
        }
    }

    /// Moves one end by `delta` milliseconds.
    pub(crate) fn nudge(&mut self, side: Side, delta: i64) {
        let time = self.time(side).saturating_add_signed(delta);
        self.set(side, time);
    }

    pub(crate) fn span(&self) -> Span {
        Span { start: self.start, end: self.end }
    }

    /// Whether it is the whole file.
    pub(crate) fn whole(&self) -> bool {
        self.start == 0 && self.end == self.duration
    }

    /// The time at `x` along a strip from `left`, `width` wide.
    pub(crate) fn time_at(&self, x_pos: f64, left: f64, width: f64) -> u64 {
        let fraction = if width > 0.0 { ((x_pos - left) / width).clamp(0.0, 1.0) } else { 0.0 };
        (fraction * self.duration as f64).round() as u64
    }

    /// Where `time` is along a strip from `left`, `width` wide.
    pub(crate) fn x_of(&self, time: u64, left: f64, width: f64) -> f64 {
        left + width * time.min(self.duration) as f64 / self.duration as f64
    }

    /// The end a press at `x` takes: one whose handle is within `GRAB`,
    /// else the nearer one.
    pub(crate) fn nearest(&self, x_pos: f64, left: f64, width: f64) -> Side {
        let start = self.x_of(self.start, left, width);
        let end = self.x_of(self.end, left, width);
        let (to_start, to_end) = ((x_pos - start).abs(), (x_pos - end).abs());
        // Handles that touch: the one on the side the pointer is on.
        if to_start <= GRAB && to_end <= GRAB {
            return if x_pos < (start + end) / 2.0 || (start == end && x_pos < start) {
                Side::Start
            } else {
                Side::End
            };
        }
        if to_start <= to_end { Side::Start } else { Side::End }
    }
}

/// What has the keyboard in the dialog, in the order Tab goes through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Focus {
    Handle(Side),
    Field(Side),
    Confirm,
    Cancel,
}

const ORDER: [Focus; 6] = [
    Focus::Handle(Side::Start),
    Focus::Handle(Side::End),
    Focus::Field(Side::Start),
    Focus::Field(Side::End),
    Focus::Confirm,
    Focus::Cancel,
];

/// What the pointer holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Drag {
    Handle(Side),
    /// Selecting in a field.
    Field(Side),
}

pub(crate) struct RangePick {
    file: PathBuf,
    cut: Cut,
    label: String,
    /// Where the file was let go of, for the result.
    target: Option<Target>,
    choice: Choice,
    video: bool,
    /// The strip of frames or the waveform, and its size in pixels.
    preview: Option<(MemoryRenderBuffer, (f64, f64))>,
    focus: Focus,
    fields: [TextInput; 2],
    compose: Option<smithay::input::keyboard::xkb::compose::State>,
    drag: Option<Drag>,
    error: Option<String>,
}

impl RangePick {
    fn new(file: PathBuf, cut: Cut, label: String, target: Option<Target>, probe: &Probe) -> RangePick {
        let choice = Choice::new(probe.duration);
        let preview = probe.preview.as_deref().and_then(load_preview);
        RangePick {
            file,
            cut,
            label,
            target,
            choice,
            video: probe.video,
            preview,
            focus: Focus::Handle(Side::Start),
            fields: [Side::Start, Side::End].map(|side| TextInput::new(media::format_time(choice.time(side)))),
            compose: crate::ui::compose_state(),
            drag: None,
            error: None,
        }
    }

    /// Shows an end's time in its field, after it moved by other means.
    fn show(&mut self, side: Side) {
        let time = media::format_time(self.choice.time(side));
        let field = &mut self.fields[side.index()];
        if field.text != time {
            field.set(&time);
        }
    }

    /// Gives the keyboard to `focus`. A field it leaves shows its end's
    /// time again, whatever was typed.
    fn focus(&mut self, focus: Focus) {
        if let Focus::Field(side) = self.focus
            && focus != self.focus
        {
            self.show(side);
        }
        self.focus = focus;
        self.error = None;
    }

    /// A field's text changed: its end follows when it is a time.
    fn typed(&mut self, side: Side) {
        if let Some(time) = media::parse_time(&self.fields[side.index()].text) {
            self.choice.set(side, time);
            self.error = None;
        }
    }

    /// The part to work on, or why there is none yet.
    fn part(&self) -> Result<Span, String> {
        for side in [Side::Start, Side::End] {
            if media::parse_time(&self.fields[side.index()].text).is_none() {
                let name = if side == Side::Start { "start" } else { "end" };
                return Err(format!("The {name} is not a time. Try 1:30, 90 or 1:02:03.5."));
            }
        }
        if self.cut == Cut::Trim && self.choice.whole() {
            return Err("That is the whole file: move a handle to choose the part to keep.".into());
        }
        Ok(self.choice.span())
    }
}

/// The preview as a buffer to draw, with its colour premultiplied.
fn load_preview(path: &std::path::Path) -> Option<(MemoryRenderBuffer, (f64, f64))> {
    let mut image = image::open(path).ok()?.to_rgba8();
    let _ = std::fs::remove_file(path);
    for pixel in image.pixels_mut() {
        let alpha = u16::from(pixel.0[3]);
        for channel in &mut pixel.0[..3] {
            *channel = (u16::from(*channel) * alpha / 255) as u8;
        }
    }
    let (width, height) = image.dimensions();
    let size = (i32::try_from(width).ok()?, i32::try_from(height).ok()?);
    let buffer = MemoryRenderBuffer::from_slice(&image.into_raw(), Fourcc::Abgr8888, size, 1, Transform::Normal, None);
    Some((buffer, (f64::from(width), f64::from(height))))
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Hit {
    Strip,
    Field(Side),
    Confirm,
    Cancel,
}

impl PointerAction for Hit {
    fn activate(&self, state: &mut Tileception, rect: Rect, point: Point) {
        match self {
            Hit::Strip => state.range_pick_strip_press(point),
            Hit::Field(side) => state.range_pick_field_press(*side, rect, point, false),
            Hit::Confirm => state.confirm_range_pick(),
            Hit::Cancel => state.close_range_pick(),
        }
        state.schedule_render();
    }

    fn middle_click(&self, state: &mut Tileception, rect: Rect, point: Point) -> bool {
        let Hit::Field(side) = *self else { return false };
        state.range_pick_field_press(side, rect, point, false);
        // A middle button lets go unseen: nothing is selecting.
        if let Some(pick) = &mut state.range_pick {
            pick.drag = None;
        }
        state.paste_primary(Paste::RangePick(side.index()));
        true
    }
}

/// Where everything in the dialog is.
struct Layout {
    card: Rect,
    strip: Rect,
    fields: [Rect; 2],
    note: Rect,
    confirm: Rect,
    cancel: Rect,
}

/// The text inside a field, as it is drawn.
fn field_text(field: Rect) -> Rect {
    Rect::new(field.x + 10.0, field.y, (field.w - 20.0).max(1.0), field.h)
}

impl Tileception {
    /// Asks the files program about `file`, then opens the selector for it.
    pub(crate) fn open_range_pick(&mut self, file: PathBuf, cut: Cut, label: String, target: Option<Target>) {
        let preview = crate::shot::cache_dir().join(format!("range-preview-{}.png", std::process::id()));
        let (preview_text, file_text) = (preview.to_string_lossy().into_owned(), file.to_string_lossy().into_owned());
        let size = format!("{}x{}", PREVIEW.0, PREVIEW.1);
        if let Some(folder) = preview.parent() {
            let _ = std::fs::create_dir_all(folder);
        }
        let arguments = ["probe", "--preview", &preview_text, "--size", &size, &file_text];
        let mut printed = None;
        let failed = format!("{label}: could not start");
        let mut asked = Some((file, cut, label, target));
        let started = self.files_program(&arguments, b"", false, move |state, said| match said {
            Said::Line(line) => printed = Some(line),
            Said::Ended => {
                let Some((file, cut, label, target)) = asked.take() else { return };
                match printed.take().and_then(|line| serde_json::from_str::<Probe>(&line).ok()) {
                    Some(probe) => state.range_pick_probed(file, cut, label, target, &probe),
                    None => {
                        let title = format!("{label}: could not read {}", display_name(&file));
                        state.notify_locally(&title, "It may not be a video or a sound file.", Urgency::Normal);
                    }
                }
            }
        });
        if let Err(error) = started {
            self.notify_locally(&failed, &error, Urgency::Normal);
        }
    }

    fn range_pick_probed(&mut self, file: PathBuf, cut: Cut, label: String, target: Option<Target>, probe: &Probe) {
        let busy = self.is_locked()
            || self.range_pick.is_some()
            || self.password_prompt.is_some()
            || self.feedback.is_some()
            || self.shot.is_some();
        if let Some(preview) = &probe.preview
            && busy
        {
            let _ = std::fs::remove_file(preview);
        }
        if busy {
            return tracing::info!("range selector: something else is open; {label} was not asked");
        }
        if cut != Cut::Trim && !probe.audio {
            let title = format!("{label}: {} has no sound", display_name(&file));
            return self.notify_locally(&title, "", Urgency::Normal);
        }
        self.close_launcher();
        self.power_menu = None;
        self.range_pick = Some(RangePick::new(file, cut, label, target, probe));
        self.force_keyboard_focus_sync();
        self.schedule_render();
    }

    pub(crate) fn close_range_pick(&mut self) {
        if self.range_pick.take().is_some() {
            self.force_keyboard_focus_sync();
            self.schedule_render();
        }
    }

    /// Starts the job for the chosen part.
    fn confirm_range_pick(&mut self) {
        let Some(pick) = &mut self.range_pick else { return };
        let span = match pick.part() {
            Ok(span) => span,
            Err(error) => {
                pick.error = Some(error);
                return self.schedule_render();
            }
        };
        let Some(pick) = self.range_pick.take() else { return };
        self.force_keyboard_focus_sync();
        self.schedule_render();
        self.start_file_job(Job::cut(pick.file, pick.cut, span, pick.label), pick.target);
    }

    pub(crate) fn range_pick_key(&mut self, sym: u32, mods: Mods) {
        let sym = crate::text_input::plain(sym);
        let Some(pick) = &mut self.range_pick else { return };
        match sym {
            keysyms::KEY_Escape => return self.close_range_pick(),
            keysyms::KEY_Tab | keysyms::KEY_ISO_Left_Tab => {
                let back = mods.shift || sym == keysyms::KEY_ISO_Left_Tab;
                let place = ORDER.iter().position(|focus| *focus == pick.focus).unwrap_or(0);
                let next = (place + if back { ORDER.len() - 1 } else { 1 }) % ORDER.len();
                pick.focus(ORDER[next]);
            }
            keysyms::KEY_Return | keysyms::KEY_KP_Enter if pick.focus == Focus::Cancel => {
                return self.close_range_pick();
            }
            keysyms::KEY_Return | keysyms::KEY_KP_Enter => return self.confirm_range_pick(),
            _ => match pick.focus {
                Focus::Field(side) => {
                    let RangePick { fields, compose, .. } = pick;
                    let key = fields[side.index()].key(compose, sym, mods);
                    if key.changed {
                        pick.typed(side);
                    }
                    self.field_clipboard(key.clipboard, Paste::RangePick(side.index()));
                }
                Focus::Handle(side) => {
                    let step = if mods.shift { FINE_STEP } else { STEP } as i64;
                    match sym {
                        keysyms::KEY_Left | keysyms::KEY_Down => pick.choice.nudge(side, -step),
                        keysyms::KEY_Right | keysyms::KEY_Up => pick.choice.nudge(side, step),
                        keysyms::KEY_Page_Down => pick.choice.nudge(side, -(PAGE_STEP as i64)),
                        keysyms::KEY_Page_Up => pick.choice.nudge(side, PAGE_STEP as i64),
                        keysyms::KEY_Home => pick.choice.set(side, 0),
                        keysyms::KEY_End => pick.choice.set(side, u64::MAX),
                        _ => return,
                    }
                    pick.show(side);
                    pick.error = None;
                }
                Focus::Confirm if sym == keysyms::KEY_space => return self.confirm_range_pick(),
                Focus::Cancel if sym == keysyms::KEY_space => return self.close_range_pick(),
                Focus::Confirm | Focus::Cancel => return,
            },
        }
        self.schedule_render();
    }

    /// Whether a held key repeats: editing keys in a field, and the keys
    /// that move a handle.
    pub(crate) fn range_pick_key_repeats(&self, sym: u32, mods: Mods) -> bool {
        self.range_pick.as_ref().is_some_and(|pick| match pick.focus {
            Focus::Field(_) => crate::key_repeat::edits(sym, mods),
            Focus::Handle(_) => matches!(
                crate::text_input::plain(sym),
                keysyms::KEY_Left
                    | keysyms::KEY_Right
                    | keysyms::KEY_Up
                    | keysyms::KEY_Down
                    | keysyms::KEY_Page_Up
                    | keysyms::KEY_Page_Down
            ),
            Focus::Confirm | Focus::Cancel => false,
        })
    }

    pub(crate) fn range_pick_paste(&mut self, side: usize, text: &str) {
        let Some(pick) = &mut self.range_pick else { return };
        let side = if side == 0 { Side::Start } else { Side::End };
        if pick.focus != Focus::Field(side) {
            return;
        }
        if pick.fields[side.index()].paste(text) {
            pick.typed(side);
        }
    }

    fn range_pick_layout(&self) -> Layout {
        let out = self.output_rect();
        let width = WIDTH.min(out.w - 32.0).max(1.0);
        let card = Rect::new(out.x + (out.w - width) / 2.0, out.y + (out.h - HEIGHT) / 2.0, width, HEIGHT);
        let inner = Rect::new(card.x + 20.0, card.y, card.w - 40.0, card.h);
        let strip = Rect::new(inner.x, card.y + 56.0, inner.w, 80.0);
        let field_width = 150.0_f64.min(inner.w / 3.0);
        let field_top = strip.bottom() + 34.0;
        let fields = [
            Rect::new(inner.x, field_top, field_width, 32.0),
            Rect::new(inner.right() - field_width, field_top, field_width, 32.0),
        ];
        let top = card.bottom() - 48.0;
        Layout {
            card,
            strip,
            fields,
            note: Rect::new(inner.x, field_top + 40.0, inner.w, 20.0),
            confirm: Rect::new(card.right() - 124.0, top, 104.0, 32.0),
            cancel: Rect::new(card.right() - 232.0, top, 100.0, 32.0),
        }
    }

    pub(crate) fn range_pick_pointer_target(&self, point: Point) -> Option<PointerTarget> {
        self.range_pick.as_ref()?;
        let layout = self.range_pick_layout();
        // The handles stick out above and below the strip.
        let strip =
            Rect::new(layout.strip.x - GRAB, layout.strip.y - 8.0, layout.strip.w + 2.0 * GRAB, layout.strip.h + 16.0);
        if strip.contains(point) {
            return Some(PointerTarget::new(strip, Hit::Strip, smithay::input::pointer::CursorIcon::EwResize));
        }
        for side in [Side::Start, Side::End] {
            let field = layout.fields[side.index()];
            if field.contains(point) {
                return Some(PointerTarget::new(field, Hit::Field(side), smithay::input::pointer::CursorIcon::Text));
            }
        }
        [(layout.confirm, Hit::Confirm), (layout.cancel, Hit::Cancel)]
            .into_iter()
            .find(|(rect, _)| rect.contains(point))
            .map(|(rect, hit)| PointerTarget::button(rect, hit))
    }

    /// A press on the strip takes the handle there, or brings the nearer
    /// one to it, and drags it.
    fn range_pick_strip_press(&mut self, point: Point) {
        let strip = self.range_pick_layout().strip;
        let Some(pick) = &mut self.range_pick else { return };
        let side = pick.choice.nearest(point.x, strip.x, strip.w);
        pick.focus(Focus::Handle(side));
        pick.choice.set(side, pick.choice.time_at(point.x, strip.x, strip.w));
        pick.show(side);
        pick.drag = Some(Drag::Handle(side));
    }

    /// A press in a field places the caret; a drag on selects.
    fn range_pick_field_press(&mut self, side: Side, field: Rect, point: Point, extend: bool) {
        let shift = self.seat.get_keyboard().is_some_and(|keyboard| keyboard.modifier_state().shift);
        let text = field_text(field);
        let (font, size) = (self.theme.font.clone(), self.theme.font_size);
        let Some(pick) = &mut self.range_pick else { return };
        if !extend {
            pick.focus(Focus::Field(side));
            pick.drag = Some(Drag::Field(side));
        }
        pick.fields[side.index()].click(
            &mut self.text.borrow_mut(),
            &font,
            size,
            text.w as f32,
            (point.x - text.x).max(0.0) as f32,
            extend || shift,
        );
    }

    /// The pointer moved while the dialog is open.
    pub(crate) fn range_pick_motion(&mut self, point: Point) {
        let Some(drag) = self.range_pick.as_ref().and_then(|pick| pick.drag) else { return };
        let layout = self.range_pick_layout();
        match drag {
            Drag::Handle(side) => {
                let Some(pick) = &mut self.range_pick else { return };
                pick.choice.set(side, pick.choice.time_at(point.x, layout.strip.x, layout.strip.w));
                pick.show(side);
            }
            Drag::Field(side) => self.range_pick_field_press(side, layout.fields[side.index()], point, true),
        }
        self.schedule_render();
    }

    /// The left button came up: what was selected in a field is offered
    /// for a middle click elsewhere.
    pub(crate) fn range_pick_release(&mut self) {
        let Some(pick) = &mut self.range_pick else { return };
        if let Some(Drag::Field(side)) = pick.drag.take() {
            let selected = pick.fields[side.index()].selected_text();
            self.offer_primary(selected);
        }
    }

    pub(crate) fn range_pick_elements(&self, renderer: &mut GlesRenderer) -> Vec<OutputElement> {
        let Some(pick) = &self.range_pick else { return Vec::new() };
        if self.is_locked() {
            return Vec::new();
        }
        let theme = &self.theme;
        let layout = self.range_pick_layout();
        let card = layout.card;
        let pointer = Point::new(self.pointer.x, self.pointer.y);
        let mut painter = Painter::new(self, renderer);
        painter.fill(self.output_rect(), Colour([0.0, 0.0, 0.0, 0.5]), 0.0);
        painter.popup(card);
        let title = format!("{}: {}", pick.label, display_name(&pick.file));
        painter.text(
            &title,
            Rect::new(card.x + 20.0, card.y + 18.0, card.w - 40.0, 24.0),
            Style::new(theme.font_size * 1.1, theme.text).bold(),
        );

        // The strip, with what is left out dimmed or what is covered tinted.
        let strip = layout.strip;
        painter.fill(strip, theme.background, 6.0);
        if let Some((buffer, pixels)) = &pick.preview {
            painter.clipped(strip, |painter| painter.image_scaled(buffer, *pixels, strip));
        } else {
            let what = if pick.video { "No preview of the frames" } else { "No picture of the sound" };
            painter.text(what, strip, Style::new(theme.font_size * 0.9, theme.muted).align(crate::ui::Align::Centre));
        }
        let start = pick.choice.x_of(pick.choice.start, strip.x, strip.w);
        let end = pick.choice.x_of(pick.choice.end, strip.x, strip.w);
        if pick.cut == Cut::Trim {
            let dim = Colour([0.0, 0.0, 0.0, 0.62]);
            painter.fill(Rect::new(strip.x, strip.y, (start - strip.x).max(0.0), strip.h), dim, 0.0);
            painter.fill(Rect::new(end, strip.y, (strip.right() - end).max(0.0), strip.h), dim, 0.0);
        } else {
            painter.fill(Rect::new(start, strip.y, (end - start).max(1.0), strip.h), theme.danger.alpha(0.35), 0.0);
        }
        painter.shape(
            Rect::new(start, strip.y, (end - start).max(1.0), strip.h),
            Shape { border_width: 2.0, border: theme.accent, ..Shape::filled(Colour::TRANSPARENT, 2.0) },
        );
        for (side, x_pos) in [(Side::Start, start), (Side::End, end)] {
            let handle = Rect::new(x_pos - 4.0, strip.y - 8.0, 8.0, strip.h + 16.0);
            let focused = pick.focus == Focus::Handle(side);
            let held = pick.drag == Some(Drag::Handle(side));
            let border = if focused || held { theme.text } else { theme.accent };
            painter.shape(handle, Shape { border_width: 2.0, border, ..Shape::filled(theme.accent, 4.0) });
        }

        // The times, and how long the part is.
        let label_style = Style::new(theme.font_size * 0.85, theme.muted);
        for (side, name) in [(Side::Start, "Start"), (Side::End, "End")] {
            let field = layout.fields[side.index()];
            painter.text(name, Rect::new(field.x, field.y - 20.0, field.w, 18.0), label_style);
            let focused = pick.focus == Focus::Field(side);
            let input = &pick.fields[side.index()];
            let readable = media::parse_time(&input.text).is_some();
            let border = match (readable, focused) {
                (false, _) => theme.danger,
                (true, true) => theme.accent,
                (true, false) => theme.border,
            };
            painter.shape(field, Shape { border_width: 1.0, border, ..Shape::filled(theme.surface, theme.radius) });
            let text = field_text(field);
            if focused {
                painter.field(text, input, Style::new(theme.font_size, theme.text));
            } else {
                painter.text(&input.text, text, Style::new(theme.font_size, theme.text));
            }
        }
        let length = media::format_time(pick.choice.span().length());
        let says = match pick.cut {
            Cut::Trim => format!("Keeps {length} of {}", media::format_time(pick.choice.duration)),
            Cut::Bleep => format!("Bleeps {length}"),
            Cut::Silence => format!("Silences {length}"),
        };
        let middle = Rect::new(
            layout.fields[0].right(),
            layout.fields[0].y,
            layout.fields[1].x - layout.fields[0].right(),
            32.0,
        );
        painter.text(&says, middle, Style::new(theme.font_size, theme.text).align(crate::ui::Align::Centre));
        let (note, colour) = match &pick.error {
            Some(error) => (error.as_str(), theme.danger),
            None => (
                "Drag the handles or type the times. Arrows move the chosen handle, Shift in small steps.",
                theme.muted,
            ),
        };
        painter.text(note, layout.note, Style::new(theme.font_size * 0.82, colour));

        for (rect, focus) in [(layout.cancel, Focus::Cancel), (layout.confirm, Focus::Confirm)] {
            let button =
                if focus == Focus::Confirm { Button::primary(pick.cut.verb()) } else { Button::plain("Cancel") };
            painter.button(rect, button.focused(pick.focus == focus), rect.contains(pointer));
        }
        painter.finish()
    }
}

fn display_name(path: &std::path::Path) -> String {
    path.file_name().map_or_else(|| path.display().to_string(), |name| name.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ends_stay_in_the_file_and_apart() {
        let mut choice = Choice::new(10_000);
        assert_eq!(choice.span(), Span { start: 0, end: 10_000 });
        assert!(choice.whole());
        choice.set(Side::Start, 4000);
        choice.set(Side::End, 2000);
        assert_eq!(choice.span(), Span { start: 4000, end: 4100 });
        choice.set(Side::Start, 9000);
        assert_eq!(choice.time(Side::Start), 4000);
        choice.set(Side::End, 99_000);
        assert_eq!(choice.time(Side::End), 10_000);
        choice.nudge(Side::Start, -5000);
        assert_eq!(choice.time(Side::Start), 0);
        choice.nudge(Side::End, -1000);
        assert_eq!(choice.span(), Span { start: 0, end: 9000 });
        assert!(!choice.whole());
        // A file shorter than the shortest part can only be chosen whole.
        let mut tiny = Choice::new(40);
        tiny.set(Side::Start, 20);
        assert_eq!(tiny.span(), Span { start: 0, end: 40 });
    }

    #[test]
    fn positions_and_times_match_along_the_strip() {
        let choice = Choice::new(60_000);
        assert_eq!(choice.time_at(100.0, 100.0, 600.0), 0);
        assert_eq!(choice.time_at(400.0, 100.0, 600.0), 30_000);
        assert_eq!(choice.time_at(900.0, 100.0, 600.0), 60_000);
        assert_eq!(choice.time_at(20.0, 100.0, 600.0), 0);
        assert!((choice.x_of(15_000, 100.0, 600.0) - 250.0).abs() < 1e-9);
        for time in [0, 1000, 33_333, 60_000] {
            let x_pos = choice.x_of(time, 100.0, 600.0);
            assert!(choice.time_at(x_pos, 100.0, 600.0).abs_diff(time) <= 100);
        }
    }

    #[test]
    fn a_press_takes_the_handle_near_it() {
        let mut choice = Choice::new(60_000);
        choice.set(Side::Start, 10_000);
        choice.set(Side::End, 50_000);
        // Start is at x 200, end at x 600 on a strip from 100, 600 wide.
        assert_eq!(choice.nearest(205.0, 100.0, 600.0), Side::Start);
        assert_eq!(choice.nearest(390.0, 100.0, 600.0), Side::Start);
        assert_eq!(choice.nearest(410.0, 100.0, 600.0), Side::End);
        assert_eq!(choice.nearest(900.0, 100.0, 600.0), Side::End);
        // Handles side by side: the one on the pointer's side.
        choice.set(Side::End, 10_100);
        assert_eq!(choice.nearest(199.0, 100.0, 600.0), Side::Start);
        assert_eq!(choice.nearest(202.0, 100.0, 600.0), Side::End);
    }
}
