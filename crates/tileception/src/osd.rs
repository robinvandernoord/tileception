//! Shows a card at the bottom of the screen when you press a volume, brightness or media key, or
//! when a plugin sends a notification. The card shows the new level, current media, a short message
//! or why a shortcut had no effect.
//!
//! Built-in and plugin levels and messages share the on-screen display format ([`block::Osd`]) and
//! drawing function. The media card uses its own drawing function for cover art.

use std::time::{Duration, Instant};

use smithay::backend::renderer::gles::GlesRenderer;
use tileception_core::Rect;
use tileception_media::Status;

use crate::{
    Tileception,
    controls::{level_bar, value_label, volume_icon},
    media::OsdKind,
    panel::block,
    redraw::Due,
    render::OutputElement,
    ui::{Painter, Style, ease_out, glyph},
};

const FADE_IN: f64 = 0.12;
const FADE_OUT: f64 = 0.25;

/// Message to display in place of a level.
fn problem(text: &str) -> block::Osd {
    block::Osd { icon: Some("glyph:alert".into()), text: Some(text.into()), alert: true, ..block::Osd::default() }
}

/// Returns when a card shown from `shown` until `until` next updates on its
/// own: it fades in, stays visible, then fades out.
pub fn fading_due(shown: Instant, until: Instant, now: Instant, fade_in: f64, fade_out: f64) -> Due {
    if now < shown + Duration::from_secs_f64(fade_in) {
        Due::Every
    } else if now < until {
        Due::Then(until)
    } else {
        Due::until(until + Duration::from_secs_f64(fade_out), now)
    }
}

impl Tileception {
    /// Returns when the OSD card next updates on its own.
    pub fn osd_due(&self, now: Instant) -> Due {
        self.media.osd.as_ref().map_or(Due::Never, |osd| fading_due(osd.shown, osd.until, now, FADE_IN, FADE_OUT))
    }

    /// Whether the card is still (fading) on screen.
    pub fn osd_visible(&self) -> bool {
        self.media
            .osd
            .as_ref()
            .is_some_and(|osd| Instant::now() < osd.until + std::time::Duration::from_secs_f64(FADE_OUT))
    }

    /// Returns a built-in on-screen display card, or none for the media card with cover art.
    fn builtin_osd(&self, kind: &OsdKind) -> Option<block::Osd> {
        let snapshot = &self.media.snapshot;
        let theme = &self.theme;
        let level = |icon: &str, title: &str, percent: u32, max: u32, muted: bool, boost: bool| {
            let boosted = boost && percent > 100 && !muted;
            block::Osd {
                title: title.into(),
                icon: Some(icon.into()),
                value: Some(percent),
                label: Some(value_label(percent, muted, boost, theme).0),
                dim: muted,
                alert: boosted,
                max: Some(max),
                ..block::Osd::default()
            }
        };
        Some(match kind {
            OsdKind::Volume if !snapshot.audio.connected => problem("No sound server"),
            OsdKind::Volume => match &snapshot.audio.output {
                Some(out) => {
                    let max = self.config.file.media.max_volume();
                    let name = if out.percent > 100 && !out.muted { "Volume boosted" } else { "Volume" };
                    level(volume_icon(out.percent, out.muted), name, out.percent, max, out.muted, true)
                }
                None => problem("No audio output"),
            },
            OsdKind::Mic => match &snapshot.audio.input {
                Some(mic) => {
                    let icon = if mic.muted { "glyph:mic_off" } else { "glyph:mic" };
                    level(icon, "Microphone", mic.percent, 100, mic.muted, false)
                }
                None => problem("No microphone"),
            },
            OsdKind::Brightness => match &snapshot.backlight {
                Some(backlight) => level("glyph:sun", "Brightness", backlight.percent, 100, false, false),
                None => problem("No adjustable backlight"),
            },
            OsdKind::Media => return None,
            OsdKind::Plugin(_, osd) => (**osd).clone(),
        })
    }

    pub fn osd_elements(&self, renderer: &mut GlesRenderer) -> Vec<OutputElement> {
        let Some(osd) = self.media.osd.as_ref().filter(|_| self.osd_visible()) else { return Vec::new() };
        let now = Instant::now();
        let shown = ease_out(now.duration_since(osd.shown).as_secs_f64() / FADE_IN);
        let leaving = now.saturating_duration_since(osd.until).as_secs_f64() / FADE_OUT;
        let alpha = (shown * (1.0 - leaving).clamp(0.0, 1.0)) as f32;

        let media = osd.kind == OsdKind::Media;
        let screen = self.output_rect();
        let width: f64 = if media { 380.0 } else { 320.0 };
        let width = width.min(screen.w - 24.0);
        let height = if media { 84.0 } else { 68.0 };
        let bottom =
            self.strip_now().map_or(screen.bottom() - 72.0, |strip| (strip.y - 12.0).min(screen.bottom() - 72.0));
        let card = Rect::new(screen.x + (screen.w - width) / 2.0, bottom - height, width, height);
        let mut painter = Painter::new(self, renderer);
        painter.alpha = alpha;
        painter.offset = (0.0, (1.0 - shown) * 12.0);
        painter.popup(card);

        match self.builtin_osd(&osd.kind) {
            Some(described) => draw_osd(&mut painter, card, &described),
            None => self.draw_media_osd(&mut painter, card),
        }
        painter.finish()
    }

    /// Draws the current media and its cover art.
    fn draw_media_osd(&self, painter: &mut Painter, card: Rect) {
        let theme = &self.theme;
        let snapshot = &self.media.snapshot;
        let heading = Style::new(theme.font_size, theme.text).bold();
        match snapshot.media.active() {
            Some(player) => {
                let art = Rect::new(card.x + 12.0, card.y + 12.0, 60.0, 60.0);
                self.draw_art(painter, art, player);
                let info_x = art.right() + 14.0;
                let info_width = card.right() - 16.0 - 36.0 - info_x;
                let title = if player.title.is_empty() { player.identity.as_str() } else { player.title.as_str() };
                painter.text(title, Rect::new(info_x, card.y + 12.0, info_width, 22.0), heading);
                if !player.artist.is_empty() {
                    painter.text(
                        &player.artist,
                        Rect::new(info_x, card.y + 34.0, info_width, 20.0),
                        Style::new(theme.font_size * 0.92, theme.muted),
                    );
                }
                painter.text(
                    &player.identity,
                    Rect::new(info_x, card.y + 54.0, info_width, 18.0),
                    Style::new(theme.font_size * 0.85, theme.muted),
                );
                let status = Rect::new(card.right() - 16.0 - 32.0, card.y + (card.h - 32.0) / 2.0, 32.0, 32.0);
                let symbol = match player.status {
                    Status::Playing => glyph::PLAY,
                    Status::Paused => glyph::PAUSE,
                    Status::Stopped => glyph::STOP,
                };
                painter.fill(status, theme.surface_raised, 16.0);
                painter.glyph(
                    symbol,
                    status,
                    14,
                    if player.status == Status::Playing { theme.accent } else { theme.muted },
                );
            }
            None if !snapshot.media.connected => draw_osd(painter, card, &problem("Media players unavailable")),
            None => draw_osd(painter, card, &problem("No media player is running")),
        }
    }
}

/// Draws an on-screen display card with an icon and a title above a labelled level bar or short
/// message. Also supports a message on its own.
fn draw_osd(painter: &mut Painter, card: Rect, osd: &block::Osd) {
    let theme = painter.theme();
    let icon = Rect::new(card.x + 14.0, card.y + (card.h - 40.0) / 2.0, 40.0, 40.0);
    let text_x = icon.right() + 14.0;
    let text_w = card.right() - 16.0 - text_x;
    let label_w = 60.0;
    let title = Rect::new(text_x, card.y + 12.0, text_w - label_w, 22.0);
    let label = Rect::new(card.right() - 16.0 - label_w, card.y + 12.0, label_w, 22.0);
    let below = Rect::new(text_x, card.y + 38.0, text_w, 16.0);
    let heading = Style::new(theme.font_size, theme.text).bold();

    let symbol = osd.icon.as_deref().and_then(glyph::named).unwrap_or(glyph::PLUG);
    let colour = if osd.alert {
        theme.warning
    } else if osd.dim {
        theme.muted
    } else {
        theme.accent
    };
    painter.fill(icon, if osd.alert { theme.warning.alpha(0.18) } else { theme.surface_raised }, 20.0);
    painter.glyph(symbol, icon, 18, colour);

    let text = osd.text.as_deref().filter(|text| !text.trim().is_empty());
    if osd.title.trim().is_empty() {
        // Show a standalone message, such as why a shortcut had no effect.
        let alone = Style::new(theme.font_size, theme.text);
        painter.text(text.unwrap_or_default(), Rect::new(text_x, card.y, text_w, card.h), alone);
        return;
    }
    if osd.value.is_none() && text.is_none() {
        painter.text(&osd.title, Rect::new(text_x, card.y, text_w, card.h), heading);
        return;
    }
    painter.text(&osd.title, if osd.value_label().is_some() { title } else { Rect { w: text_w, ..title } }, heading);
    if let Some(words) = osd.value_label() {
        let colour = if osd.alert {
            theme.warning
        } else if osd.dim {
            theme.muted
        } else {
            theme.text
        };
        let style = Style::new(theme.font_size, colour).bold();
        let (width, _) = painter.measure(&words, label.w, style);
        painter.text(&words, Rect::new(label.right() - width, label.y, width, label.h), style);
    }
    match osd.value {
        Some(value) => level_bar(painter, below, value, osd.max.unwrap_or(100), osd.dim, None),
        None => {
            let style = Style::new(theme.font_size * 0.92, theme.muted);
            painter.text(text.unwrap_or_default(), Rect::new(text_x, below.y - 2.0, text_w, 20.0), style);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_card_fades_in_stays_and_fades_out() {
        let shown = Instant::now();
        let until = shown + Duration::from_secs(2);
        let after = |millis: u64| shown + Duration::from_millis(millis);
        assert_eq!(fading_due(shown, until, after(50), FADE_IN, FADE_OUT), Due::Every);
        assert_eq!(fading_due(shown, until, after(500), FADE_IN, FADE_OUT), Due::Then(until));
        assert_eq!(fading_due(shown, until, after(2100), FADE_IN, FADE_OUT), Due::Every);
        assert_eq!(fading_due(shown, until, after(2300), FADE_IN, FADE_OUT), Due::Never);
    }
}
