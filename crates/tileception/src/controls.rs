//! Sound, brightness and playback controls at the top of the notification
//! panel, and the level bar they share with the on-screen display.

use std::time::Instant;

use smithay::backend::renderer::element::memory::MemoryRenderBuffer;
use tileception_core::{Point, Rect};
use tileception_media::{Change, Player, PlayerCommand, Request, Status, Target, Toggle};

use crate::{
    Tileception,
    media::{Adjust, Level, SliderId},
    shapes::Shape,
    ui::{Align, Button, IconState, Look, Painter, Style, glyph},
};

/// Height of one slider row.
const ROW: f64 = 32.0;
/// Within this many percent of 100, a dragged volume lands on exactly 100.
const SNAP: f64 = 3.0;
/// Sliders send at most this often while dragged.
const DRAG_INTERVAL: f64 = 1.0 / 30.0;

/// A slider row: a button (mute) on the left, the track, the value.
#[derive(Debug, Clone)]
pub struct Slider {
    pub kind: SliderId,
    pub button: Rect,
    pub track: Rect,
    pub label: Rect,
    pub value: u32,
    pub max: u32,
    pub muted: bool,
    /// For a program's row: its name, drawn between the button and the track.
    pub name: Option<(Rect, String)>,
}

impl Slider {
    /// Where the pointer counts as on the track.
    fn grab_area(&self) -> Rect {
        Rect::new(self.track.x - 8.0, self.button.y, self.track.w + 16.0, self.button.h)
    }

    /// The value under the pointer, snapping to 100 when boosting is possible.
    fn value_at(&self, pointer_x: f64) -> u32 {
        slider_value(self.track, self.max, pointer_x)
    }
}

pub struct MediaCard {
    pub rect: Rect,
    pub art: Rect,
    pub title: Rect,
    pub artist: Rect,
    pub player: Rect,
    pub previous: Rect,
    pub play: Rect,
    pub next: Rect,
    pub progress: Rect,
}

/// A device that can be made the default.
pub struct DeviceRow {
    pub rect: Rect,
    pub output: bool,
    pub name: String,
    pub description: String,
    pub current: bool,
}

/// The block's layout, worked out afresh each frame from the media snapshot.
pub struct Controls {
    pub rect: Rect,
    pub sound: Rect,
    pub device: Option<Rect>,
    /// Whether the device line opens a list to choose from.
    pub choosable: bool,
    /// The opened list: section titles, and a row per device.
    pub headings: Vec<(Rect, &'static str)>,
    pub choices: Vec<DeviceRow>,
    pub sliders: Vec<Slider>,
    pub apps: Option<Rect>,
    pub media: Option<MediaCard>,
}

#[derive(Clone, PartialEq)]
enum PointerControl {
    Devices,
    Apps,
    Mute(SliderId),
    Slide { kind: SliderId, track: Rect, max: u32 },
}

impl crate::ui::PointerAction for Request {
    fn activate(&self, state: &mut Tileception, _rect: Rect, _point: Point) {
        state.media_request(self.clone());
    }
}

impl crate::ui::PointerAction for PointerControl {
    fn activate(&self, state: &mut Tileception, _rect: Rect, point: Point) {
        match self {
            Self::Devices => state.media.devices_open = !state.media.devices_open,
            Self::Apps => state.media.apps_open = !state.media.apps_open,
            Self::Mute(kind) => state.slider_mute(*kind),
            Self::Slide { kind, track, max } => {
                let value = slider_value(*track, *max, point.x);
                state.media.drag = Some((*kind, Instant::now(), value));
                state.slider_set(*kind, value);
            }
        }
    }
}

/// Whether the player takes `command` now, which enables its button.
pub(crate) fn media_can(player: &Player, command: PlayerCommand) -> bool {
    match command {
        PlayerCommand::Previous => player.can_previous,
        PlayerCommand::Next => player.can_next,
        _ => player.can_pause || player.can_play,
    }
}

fn slider_value(track: Rect, max: u32, pointer_x: f64) -> u32 {
    let value = ((pointer_x - track.x) / track.w).clamp(0., 1.) * max as f64;
    if max > 100 && (value - 100.).abs() < SNAP { 100 } else { value.round() as u32 }
}

impl Tileception {
    /// Returns when a visible media card next needs a redraw to update the
    /// seconds played.
    pub(crate) fn media_due(&self, now: Instant) -> crate::redraw::Due {
        // Only tracks with a known length show the time played and a progress
        // bar; a live stream shows just the player's name, which does not
        // change.
        let playing = self
            .media
            .snapshot
            .media
            .active()
            .is_some_and(|player| player.status == Status::Playing && player.length.is_some());
        let card = self.notifications.open || self.launcher.open || self.dashboard_shown();
        if playing && card { crate::redraw::next_second(now) } else { crate::redraw::Due::Never }
    }

    pub(crate) fn media_pointer_target(&self, card: &MediaCard, point: Point) -> Option<crate::ui::PointerTarget> {
        [
            (card.previous, PlayerCommand::Previous),
            (card.play, PlayerCommand::PlayPause),
            (card.next, PlayerCommand::Next),
        ]
        .into_iter()
        .find_map(|(rect, action)| {
            rect.contains(point).then(|| crate::ui::PointerTarget::button(rect, Request::Player(action)))
        })
    }

    pub(crate) fn controls_pointer_target(
        &self,
        controls: &Controls,
        point: Point,
    ) -> Option<crate::ui::PointerTarget> {
        use crate::ui::PointerTarget;
        if controls.choosable
            && let Some(rect) = controls.device
            && rect.contains(point)
        {
            return Some(PointerTarget::button(rect, PointerControl::Devices));
        }
        if let Some(rect) = controls.apps
            && rect.contains(point)
        {
            return Some(PointerTarget::button(rect, PointerControl::Apps));
        }
        for slider in &controls.sliders {
            if slider.button.contains(point) {
                return Some(PointerTarget::button(slider.button, PointerControl::Mute(slider.kind)));
            }
            let rect = slider.grab_area();
            if rect.contains(point) {
                return Some(PointerTarget::new(
                    rect,
                    PointerControl::Slide { kind: slider.kind, track: slider.track, max: slider.max },
                    smithay::input::pointer::CursorIcon::EwResize,
                ));
            }
        }
        for choice in &controls.choices {
            if choice.rect.contains(point) && !choice.current {
                return Some(PointerTarget::button(
                    choice.rect,
                    Request::Default { output: choice.output, name: choice.name.clone() },
                ));
            }
        }
        controls.media.as_ref().and_then(|card| self.media_pointer_target(card, point))
    }

    /// The controls block with its top left at (x, y).
    pub fn controls_layout(&self, left: f64, top: f64, width: f64) -> Controls {
        if !self.shell().media() {
            let none = Rect::new(left, top, width, 0.0);
            return Controls {
                rect: none,
                sound: none,
                device: None,
                choosable: false,
                headings: Vec::new(),
                choices: Vec::new(),
                sliders: Vec::new(),
                apps: None,
                media: None,
            };
        }
        let snapshot = &self.media.snapshot;
        let max = self.config.file.media.max_volume();
        let inner = Rect::new(left + 12.0, top, width - 24.0, 0.0);
        let mut cursor = top + 10.0;
        let mut sliders = Vec::new();
        let row = |kind, top: f64, value, max, muted, name: Option<String>| {
            let button = Rect::new(inner.x, top, ROW, ROW);
            let label = Rect::new(inner.right() - 46.0, top, 46.0, ROW);
            let (start, name) = match name {
                Some(name) => (inner.x + 40.0 + 118.0, Some((Rect::new(inner.x + 40.0, top, 110.0, ROW), name))),
                None => (inner.x + 44.0, None),
            };
            let track = Rect::new(start, top, label.x - 12.0 - start, ROW);
            Slider { kind, button, track, label, value, max, muted, name }
        };
        // The output's name, or why there is no sound, heads the block.
        let device = Some(Rect::new(inner.x - 4.0, cursor - 3.0, inner.w + 8.0, 24.0));
        cursor += 24.0;
        let mut headings = Vec::new();
        let mut choices = Vec::new();
        let choosable =
            snapshot.audio.connected && (snapshot.audio.outputs.len() > 1 || snapshot.audio.inputs.len() > 1);
        if snapshot.audio.connected {
            if choosable && self.media.devices_open {
                let lists = [
                    ("OUTPUT", true, &snapshot.audio.outputs, snapshot.audio.output.as_ref()),
                    ("MICROPHONE", false, &snapshot.audio.inputs, snapshot.audio.input.as_ref()),
                ];
                for (title, output, list, current) in lists {
                    if list.is_empty() {
                        continue;
                    }
                    headings.push((Rect::new(inner.x, cursor + 2.0, inner.w, 18.0), title));
                    cursor += 22.0;
                    for choice in list.iter() {
                        choices.push(DeviceRow {
                            rect: Rect::new(inner.x - 4.0, cursor, inner.w + 8.0, 28.0),
                            output,
                            name: choice.name.clone(),
                            description: choice.description.clone(),
                            current: current.is_some_and(|selected| selected.name == choice.name),
                        });
                        cursor += 30.0;
                    }
                }
                cursor += 6.0;
            }
            if let Some(output) = &snapshot.audio.output {
                sliders.push(row(SliderId::Volume, cursor, output.percent, max, output.muted, None));
                cursor += ROW + 4.0;
            }
            if let Some(input) = &snapshot.audio.input {
                sliders.push(row(SliderId::Mic, cursor, input.percent, 100, input.muted, None));
                cursor += ROW + 4.0;
            }
        }
        if let Some(backlight) = &snapshot.backlight {
            sliders.push(row(SliderId::Brightness, cursor, backlight.percent, 100, false, None));
            cursor += ROW + 4.0;
        }
        let mut apps = None;
        if !snapshot.audio.apps.is_empty() {
            apps = Some(Rect::new(inner.x, cursor, inner.w, 28.0));
            cursor += 30.0;
            if self.media.apps_open {
                for app in &snapshot.audio.apps {
                    sliders.push(row(
                        SliderId::App(app.index),
                        cursor,
                        app.percent,
                        max,
                        app.muted,
                        Some(app.app.clone()),
                    ));
                    cursor += ROW + 2.0;
                }
            }
        }
        // Slider values follow the pointer while dragged, ahead of the sound server.
        if let Some((kind, _, value)) = self.media.drag
            && let Some(slider) = sliders.iter_mut().find(|candidate| candidate.kind == kind)
        {
            slider.value = value;
        }
        let sound = Rect::new(left, top, width, cursor + 6.0 - top);
        cursor = sound.bottom();

        let media = snapshot.media.active().map(|_| media_card_layout(left, cursor + 8.0, width));
        let bottom = media.as_ref().map_or(sound.bottom(), |card| card.rect.bottom());
        Controls {
            rect: Rect::new(left, top, width, bottom - top),
            sound,
            device,
            choosable,
            headings,
            choices,
            sliders,
            apps,
            media,
        }
    }

    /// The pointer moved while a slider is held.
    pub fn controls_drag(&mut self, pointer_x: f64) {
        let Some((kind, sent, _)) = self.media.drag else { return };
        let Some(controls) = self.panel_media_controls() else { return };
        let Some(slider) = controls.sliders.iter().find(|candidate| candidate.kind == kind) else { return };
        let value = slider.value_at(pointer_x);
        let now = Instant::now();
        if now.duration_since(sent).as_secs_f64() >= DRAG_INTERVAL {
            self.slider_set(kind, value);
            self.media.drag = Some((kind, now, value));
        } else {
            self.media.drag = Some((kind, sent, value));
        }
    }

    /// Lets go of a slider, sending where it ended.
    pub fn controls_release(&mut self) -> bool {
        let Some((kind, _, value)) = self.media.drag.take() else { return false };
        self.slider_set(kind, value);
        true
    }

    /// Scrolling over a slider steps it. Returns whether it was over one.
    pub fn controls_scroll(&mut self, point: Point, amount: f64, discrete: bool) -> bool {
        let Some(controls) = self.panel_media_controls() else { return false };
        let Some(slider) = controls.sliders.iter().find(|candidate| {
            Rect::new(candidate.button.x, candidate.button.y, candidate.label.right() - candidate.button.x, ROW)
                .contains(point)
        }) else {
            return controls.rect.contains(point);
        };
        let steps = f64::from(wheel_steps(&mut self.media.scrolled, amount, discrete));
        if steps == 0.0 {
            return true;
        }
        let count = steps.abs() as u32;
        let adjust = if steps < 0.0 { Adjust::Up(None) } else { Adjust::Down(None) };
        for _ in 0..count {
            match slider.kind {
                SliderId::Volume => self.adjust(Level::Volume, adjust),
                SliderId::Mic => self.adjust(Level::Mic, adjust),
                SliderId::Brightness => self.adjust(Level::Brightness, adjust),
                SliderId::App(index) => {
                    let step = self.config.file.media.volume_step.max(1) as i32;
                    let change = Change::Step(if steps < 0.0 { step } else { -step });
                    let max = self.config.file.media.max_volume();
                    self.media_request(Request::Volume { target: Target::App(index), change, max });
                }
            }
        }
        true
    }

    fn slider_set(&mut self, kind: SliderId, value: u32) {
        let max = self.config.file.media.max_volume();
        let request = match kind {
            SliderId::Volume => Request::Volume { target: Target::Output, change: Change::Set(value), max },
            SliderId::Mic => Request::Volume { target: Target::Input, change: Change::Set(value), max: 100 },
            SliderId::Brightness => Request::Brightness(Change::Set(value)),
            SliderId::App(index) => Request::Volume { target: Target::App(index), change: Change::Set(value), max },
        };
        self.media_request(request);
    }

    fn slider_mute(&mut self, kind: SliderId) {
        let target = match kind {
            SliderId::Volume => Target::Output,
            SliderId::Mic => Target::Input,
            SliderId::Brightness => return,
            SliderId::App(index) => Target::App(index),
        };
        let max = self.config.file.media.max_volume();
        self.media_request(Request::Volume { target, change: Change::Mute(Toggle::Flip), max });
    }

    pub fn draw_controls(&self, painter: &mut Painter, controls: &Controls, pointer: Point) {
        if controls.rect.h <= 0.0 {
            return;
        }
        let theme = &self.theme;
        let snapshot = &self.media.snapshot;
        painter.shape(
            controls.sound,
            Shape { border_width: 1.0, border: theme.border, ..Shape::filled(theme.surface, theme.radius) },
        );
        if let Some(device) = controls.device {
            let label = match &snapshot.audio.output {
                _ if !snapshot.audio.connected => "Sound unavailable: no sound server".to_string(),
                Some(output) => output.description.clone(),
                None => "No audio output".to_string(),
            };
            let hover = controls.choosable && device.contains(pointer);
            if hover {
                painter.fill(device, theme.surface_raised, theme.radius);
            }
            let text = Rect::new(device.x + 4.0, device.y, device.w - 30.0, device.h);
            painter.text(
                &label,
                text,
                Style::new(theme.font_size * 0.92, if hover { theme.text } else { theme.muted }),
            );
            if controls.choosable {
                let chevron = if self.media.devices_open { glyph::CHEVRON_DOWN } else { glyph::CHEVRON_RIGHT };
                painter.glyph(chevron, Rect::new(device.right() - 26.0, device.y, 24.0, device.h), 13, theme.muted);
            }
        }
        for (rect, title) in &controls.headings {
            painter.text(title, *rect, Style::new(theme.font_size * 0.85, theme.muted).bold());
        }
        for choice in &controls.choices {
            if choice.rect.contains(pointer) && !choice.current {
                painter.fill(choice.rect, theme.surface_raised, theme.radius);
            }
            if choice.current {
                painter.glyph(
                    glyph::CHECK,
                    Rect::new(choice.rect.x + 4.0, choice.rect.y, 24.0, choice.rect.h),
                    14,
                    theme.accent,
                );
            }
            let colour = if choice.current { theme.text } else { theme.text.alpha(0.8) };
            let text = Rect::new(choice.rect.x + 32.0, choice.rect.y, choice.rect.w - 36.0, choice.rect.h);
            painter.text(&choice.description, text, Style::new(theme.font_size * 0.92, colour));
        }
        for slider in &controls.sliders {
            let hover = slider.button.contains(pointer);
            let (icon, label) = match slider.kind {
                SliderId::Volume => (volume_glyph(slider.value, slider.muted), None),
                SliderId::Mic => (if slider.muted { glyph::MIC_OFF } else { glyph::MIC }, None),
                SliderId::Brightness => (glyph::SUN, None),
                SliderId::App(_) => {
                    (if slider.muted { glyph::VOLUME_OFF } else { glyph::VOLUME_LOW }, slider.name.as_ref())
                }
            };
            if hover && slider.kind != SliderId::Brightness {
                painter.fill(slider.button, theme.surface_raised, theme.radius);
            }
            let app_icon = match slider.kind {
                SliderId::App(index) => snapshot
                    .audio
                    .apps
                    .iter()
                    .find(|stream| stream.index == index)
                    .map_or(IconState::Missing, |stream| self.stream_icon(stream, 20)),
                _ => IconState::Missing,
            };
            match app_icon {
                IconState::Ready(image) if !hover => {
                    painter.image(&image, (slider.button.x + 6.0, slider.button.y + 6.0));
                }
                IconState::Loading if !hover => {}
                _ => painter.glyph(icon, slider.button, 16, if slider.muted { theme.muted } else { theme.text }),
            }
            if let Some((rect, name)) = label {
                painter.text(
                    name,
                    *rect,
                    Style::new(theme.font_size * 0.92, if slider.muted { theme.muted } else { theme.text }),
                );
            }
            let held = self.media.drag.is_some_and(|(dragged, ..)| dragged == slider.kind);
            let active = held || slider.grab_area().contains(pointer);
            level_bar(painter, slider.track, slider.value, slider.max, slider.muted, Some(active));
            let (text, colour) = value_label(slider.value, slider.muted, slider.max > 100, theme);
            painter.text(&text, slider.label, Style::new(theme.font_size * 0.9, colour).bold().align(Align::Centre));
        }
        if let Some(row) = controls.apps {
            let hover = row.contains(pointer);
            if hover {
                painter.fill(row, theme.surface_raised, theme.radius);
            }
            let chevron = if self.media.apps_open { glyph::CHEVRON_DOWN } else { glyph::CHEVRON_RIGHT };
            painter.glyph(chevron, Rect::new(row.x, row.y, ROW, row.h), 14, theme.muted);
            let count = snapshot.audio.apps.len();
            let label = if count == 1 { "1 program playing".to_string() } else { format!("{count} programs playing") };
            painter.text(
                &label,
                Rect::new(row.x + 36.0, row.y, row.w - 40.0, row.h),
                Style::new(theme.font_size * 0.9, theme.muted),
            );
        }
        if let (Some(card), Some(player)) = (&controls.media, snapshot.media.active()) {
            let focused = match self.chosen_panel_button() {
                Some(crate::panel::PanelButton::Media(command)) => Some(*command),
                _ => None,
            };
            self.draw_media_card_focused(painter, card, player, pointer, focused);
        }
    }

    pub fn draw_media_card(&self, painter: &mut Painter, card: &MediaCard, player: &Player, pointer: Point) {
        self.draw_media_card_focused(painter, card, player, pointer, None);
    }

    /// The media card, with a focus ring on the button for `focused`.
    fn draw_media_card_focused(
        &self,
        painter: &mut Painter,
        card: &MediaCard,
        player: &Player,
        pointer: Point,
        focused: Option<PlayerCommand>,
    ) {
        let theme = &self.theme;
        painter.shape(
            card.rect,
            Shape { border_width: 1.0, border: theme.border, ..Shape::filled(theme.surface, theme.radius) },
        );
        self.draw_art(painter, card.art, player);
        let title = if player.title.is_empty() { player.identity.as_str() } else { player.title.as_str() };
        painter.text(title, card.title, Style::new(theme.font_size, theme.text).bold());
        if !player.artist.is_empty() {
            painter.text(&player.artist, card.artist, Style::new(theme.font_size * 0.9, theme.muted));
        }
        for (command, rect) in [
            (PlayerCommand::Previous, card.previous),
            (PlayerCommand::PlayPause, card.play),
            (PlayerCommand::Next, card.next),
        ] {
            let look = if command == PlayerCommand::PlayPause { Look::Primary } else { Look::Quiet };
            let icon = match command {
                PlayerCommand::Previous => glyph::PREVIOUS,
                PlayerCommand::Next => glyph::NEXT,
                _ if player.status == Status::Playing => glyph::PAUSE,
                _ => glyph::PLAY,
            };
            let drawn =
                Button::glyph(icon, look).round().enabled(media_can(player, command)).focused(focused == Some(command));
            painter.button(rect, drawn, rect.contains(pointer));
        }

        let now = Instant::now();
        let position = player.position(now);
        let detail = match player.length {
            Some(length) => format!("{} / {}  ·  {}", clock(position), clock(length), player.identity),
            None => player.identity.clone(),
        };
        painter.text(&detail, card.player, Style::new(theme.font_size * 0.85, theme.muted));
        if let Some(length) = player.length {
            let share = (position.as_secs_f64() / length.as_secs_f64().max(1.0)).clamp(0.0, 1.0);
            painter.fill(card.progress, theme.border, 1.5);
            let done = Rect::new(card.progress.x, card.progress.y, (card.progress.w * share).max(3.0), card.progress.h);
            painter.shape(done, Shape { radius: 1.5, fill: theme.accent_line(), ..Default::default() });
        }
    }

    /// Cover art, or the player's icon, or a note.
    pub fn draw_art(&self, painter: &mut Painter, rect: Rect, player: &Player) {
        let theme = &self.theme;
        let size = rect.w as u32;
        if let Some(art) = player.art.as_deref().and_then(|path| self.cover_art(path, size)) {
            painter.image(&art, (rect.x, rect.y));
            return;
        }
        painter.fill(rect, theme.surface_raised, theme.radius);
        let icon_size = size / 2;
        let icon = player
            .desktop_entry
            .as_deref()
            .map_or(IconState::Missing, |entry| self.launcher.app_icon(entry, icon_size))
            .or_else(|| self.launcher.app_icon(&player.identity.to_lowercase(), icon_size));
        match icon {
            IconState::Ready(icon) => {
                let icon_x = rect.x + (rect.w - icon_size as f64) / 2.0;
                painter.image(&icon, (icon_x, rect.y + (rect.h - icon_size as f64) / 2.0));
            }
            IconState::Loading => {}
            IconState::Missing => painter.glyph(glyph::MUSIC, rect, icon_size.min(28), theme.muted),
        }
    }

    /// Cover art filling a square with rounded corners, cached.
    fn cover_art(&self, path: &std::path::Path, size: u32) -> Option<MemoryRenderBuffer> {
        // Drawn at the output's scale.
        let size = (f64::from(size) * self.scale).round() as u32;
        let key = (path.to_path_buf(), size);
        if let Some(art) = self.media.art.borrow().get(&key) {
            return art.clone();
        }
        let art = load_cover(path, size, self.theme.radius * self.scale as f32);
        let mut cache = self.media.art.borrow_mut();
        if cache.len() >= 32 {
            cache.clear();
        }
        cache.insert(key, art.clone());
        art
    }

    fn stream_icon(&self, stream: &tileception_media::Stream, size: u32) -> IconState {
        [stream.icon.as_deref(), stream.binary.as_deref(), Some(stream.app.to_lowercase().as_str())]
            .into_iter()
            .flatten()
            .fold(IconState::Missing, |icon, name| icon.or_else(|| self.launcher.app_icon(name, size)))
    }

    /// The controls as laid out in the open panel.
    pub fn panel_media_controls(&self) -> Option<Controls> {
        (self.notifications.open && self.notifications_here()).then(|| self.panel_controls().controls)
    }
}

fn load_cover(path: &std::path::Path, size: u32, radius: f32) -> Option<MemoryRenderBuffer> {
    use smithay::{backend::allocator::Fourcc, utils::Transform};
    // Players name the file, so it may be anything: only a regular file of a
    // sensible size is opened (a pipe would block drawing).
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > 16 * 1024 * 1024 {
        return None;
    }
    let image = image::ImageReader::open(path).ok()?.with_guessed_format().ok()?.decode().ok()?;
    let mut image = image.resize_to_fill(size, size, image::imageops::FilterType::Triangle).to_rgba8();
    let corner = f64::from(radius);
    let edge = f64::from(size);
    for (column, row, pixel) in image.enumerate_pixels_mut() {
        // Distance outside the rounded corner, softened over one pixel.
        let (pixel_x, pixel_y) = (f64::from(column) + 0.5, f64::from(row) + 0.5);
        let nearest_x = pixel_x.clamp(corner, edge - corner);
        let nearest_y = pixel_y.clamp(corner, edge - corner);
        let outside = ((pixel_x - nearest_x).hypot(pixel_y - nearest_y) - corner + 0.5).clamp(0.0, 1.0);
        let alpha = f64::from(pixel.0[3]) / 255.0 * (1.0 - outside);
        for channel in &mut pixel.0[..3] {
            *channel = (f64::from(*channel) * alpha).round() as u8;
        }
        pixel.0[3] = (alpha * 255.0).round() as u8;
    }
    Some(MemoryRenderBuffer::from_slice(
        &image.into_raw(),
        Fourcc::Abgr8888,
        (size as i32, size as i32),
        1,
        Transform::Normal,
        None,
    ))
}

/// A playback card with its top left at (x, y).
pub fn media_card_layout(left: f64, top: f64, width: f64) -> MediaCard {
    let rect = Rect::new(left, top, width, 100.0);
    let art = Rect::new(rect.x + 12.0, rect.y + 12.0, 64.0, 64.0);
    let text_x = art.right() + 12.0;
    let text_w = rect.right() - 12.0 - text_x;
    let buttons_y = rect.y + 50.0;
    MediaCard {
        rect,
        art,
        title: Rect::new(text_x, rect.y + 10.0, text_w, 20.0),
        artist: Rect::new(text_x, rect.y + 30.0, text_w, 18.0),
        player: Rect::new(text_x + 3.0 * 36.0 + 8.0, buttons_y, text_w - 3.0 * 36.0 - 8.0, 30.0),
        previous: Rect::new(text_x - 4.0, buttons_y, 30.0, 30.0),
        play: Rect::new(text_x + 32.0, buttons_y, 30.0, 30.0),
        next: Rect::new(text_x + 68.0, buttons_y, 30.0, 30.0),
        progress: Rect::new(rect.x + 12.0, rect.bottom() - 12.0, rect.w - 24.0, 3.0),
    }
}

/// Returns whole scroll steps for panel sliders and plugin level bars. Each wheel notch or 24
/// touchpad pixels counts as one step. Down is positive. Stores the remainder in `scrolled`.
pub fn wheel_steps(scrolled: &mut f64, amount: f64, discrete: bool) -> i32 {
    *scrolled += if discrete { amount.signum() * 24.0 } else { amount };
    let steps = (*scrolled / 24.0).trunc();
    *scrolled -= steps * 24.0;
    steps as i32
}

/// The speaker icon for a level.
pub fn volume_glyph(value: u32, muted: bool) -> &'static str {
    glyph::named(volume_icon(value, muted)).unwrap_or(glyph::VOLUME_HIGH)
}

/// Returns the `glyph:` name for [`volume_glyph`] in the on-screen display format.
pub fn volume_icon(value: u32, muted: bool) -> &'static str {
    match value {
        _ if muted => "glyph:volume_off",
        0 => "glyph:volume_none",
        1..=50 => "glyph:volume_low",
        _ => "glyph:volume_high",
    }
}

/// "90%", "Muted", or a boosted level in the warning colour.
pub fn value_label(
    value: u32,
    muted: bool,
    boostable: bool,
    theme: &crate::theme::Theme,
) -> (String, crate::theme::Colour) {
    if muted {
        ("Muted".into(), theme.muted)
    } else if boostable && value > 100 {
        (format!("{value}%"), theme.warning)
    } else {
        (format!("{value}%"), theme.text)
    }
}

/// A level as a bar: the accent up to 100%, the warning colour past it with a
/// mark at 100%, and a knob when `knob` is given (larger while held).
pub fn level_bar(painter: &mut Painter, area: Rect, value: u32, max: u32, muted: bool, knob: Option<bool>) {
    let theme = painter.theme();
    let max = max.max(1) as f64;
    let bar = Rect::new(area.x, area.y + area.h / 2.0 - 2.0, area.w, 4.0);
    painter.fill(bar, theme.border, 2.0);
    let x_of = |level: f64| bar.x + bar.w * (level / max).clamp(0.0, 1.0);
    if max > 100.0 {
        // The unused boost range stays visible before volume reaches it.
        let colour = if muted { theme.muted.alpha(0.2) } else { theme.warning.alpha(0.3) };
        painter.fill(Rect::new(x_of(100.0), bar.y, bar.right() - x_of(100.0), bar.h), colour, 2.0);
    }
    let value = value as f64;
    let normal = value.min(100.0);
    let (start, end) = if muted { (theme.muted.alpha(0.6), theme.muted.alpha(0.6)) } else { theme.accent_fill() };
    if normal > 0.0 {
        painter.shape(
            Rect::new(bar.x, bar.y, (x_of(normal) - bar.x).max(4.0), bar.h),
            Shape { radius: 2.0, fill: (start, end), ..Default::default() },
        );
    }
    if value > 100.0 {
        let colour = if muted { theme.muted.alpha(0.6) } else { theme.warning };
        painter.fill(Rect::new(x_of(100.0) - 2.0, bar.y, x_of(value) - x_of(100.0) + 2.0, bar.h), colour, 2.0);
    }
    if max > 100.0 {
        // Where boosting starts.
        painter.fill(Rect::new(x_of(100.0) - 1.0, bar.y - 5.0, 2.0, bar.h + 10.0), theme.text.alpha(0.8), 1.0);
    }
    if let Some(held) = knob {
        let radius = if held { 8.0 } else { 6.0 };
        let centre = (x_of(value), bar.y + bar.h / 2.0);
        let colour = if muted {
            theme.muted
        } else if value > 100.0 {
            theme.warning
        } else {
            theme.text
        };
        painter.shape(
            Rect::new(centre.0 - radius, centre.1 - radius, radius * 2.0, radius * 2.0),
            Shape {
                glow_radius: if held { 8.0 } else { 0.0 },
                glow: theme.accent.alpha(0.35),
                ..Shape::filled(colour, radius as f32)
            },
        );
    }
}

/// 3:07, or 1:02:03 for long tracks.
fn clock(duration: std::time::Duration) -> String {
    let seconds = duration.as_secs();
    if seconds >= 3600 {
        format!("{}:{:02}:{:02}", seconds / 3600, seconds / 60 % 60, seconds % 60)
    } else {
        format!("{}:{:02}", seconds / 60, seconds % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slider(max: u32) -> Slider {
        Slider {
            kind: SliderId::Volume,
            button: Rect::new(0.0, 0.0, 32.0, 32.0),
            track: Rect::new(100.0, 0.0, 150.0, 32.0),
            label: Rect::new(260.0, 0.0, 46.0, 32.0),
            value: 0,
            max,
            muted: false,
            name: None,
        }
    }

    #[test]
    fn slider_values_follow_the_pointer() {
        let volume = slider(150);
        assert_eq!(volume.value_at(90.0), 0);
        assert_eq!(volume.value_at(175.0), 75);
        assert_eq!(volume.value_at(300.0), 150);
        // Close to 100% lands on it.
        assert_eq!(volume.value_at(100.0 + 102.0), 100);
        assert_eq!(volume.value_at(100.0 + 98.0), 100);
        assert_eq!(volume.value_at(100.0 + 105.0), 105);
        // Without boosting there is nothing to snap to.
        assert_eq!(slider(100).value_at(100.0 + 148.5), 99);
    }

    #[test]
    fn clock_formats_durations() {
        assert_eq!(clock(std::time::Duration::from_secs(187)), "3:07");
        assert_eq!(clock(std::time::Duration::from_secs(3723)), "1:02:03");
    }
}
