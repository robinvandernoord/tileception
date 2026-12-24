//! How the greeter looks, in the desktop's Tide style. One [`Scene`] says
//! where everything goes, for drawing and for clicks alike.

use smithay::backend::renderer::{element::memory::MemoryRenderBuffer, gles::GlesRenderer};
use tileception_core::{Point, Rect};

use super::{Action, Auth, Greeter, access::Aid, rain, rain_gl, settings::Panel, settings::WallpaperFallback};
use crate::{
    Tileception,
    redraw::Due,
    render::OutputElement,
    shapes::Shape,
    theme::Colour,
    ui::{Align, Button, IconState, Look, Painter, Style, ago, ease_out, glyph},
};

/// The bar along the top.
pub const BAR_H: f64 = 34.0;
const TAB_H: f64 = 30.0;
/// The narrowest a person's tab gets before the strip scrolls.
const TAB_MIN: f64 = 120.0;
const TAB_ARROW: f64 = 24.0;
const ROW_H: f64 = 38.0;
/// A notification on the lock screen: two lines.
const AWAY_ROW_H: f64 = 52.0;
const PILL_H: f64 = 26.0;
const AVATAR: f64 = 92.0;
const FIELD_H: f64 = 48.0;
const PALETTE_ROWS: usize = 8;
/// Locked with rain: the login card's margins and its smaller avatar, which
/// sits beside the name.
const CARD_PAD: f64 = 32.0;
const CARD_AVATAR: f64 = 64.0;
/// Locked with rain: the away strip's margin, and how many notifications it
/// lists at most under their count.
const STRIP_PAD: f64 = 8.0;
const STRIP_ROWS: usize = 3;
/// The play or pause button in the away strip.
const PLAYER_W: f64 = 116.0;
/// With people as tiles: the selected person's share of the login panel,
/// and how short the others' tiles in the stack beside it may get before
/// fewer of them are shown.
const CARD_MAIN: f64 = 0.62;
const CARD_MIN: f64 = 110.0;
/// How long the field shakes after a wrong password, in seconds.
const SHAKE: f64 = 0.45;
/// How long a change of person takes to crossfade, in seconds.
const CROSSFADE: f64 = 0.3;
/// How long the rain stays the danger colour after a wrong password, in seconds.
const RAIN_ALARM: f64 = 0.9;
/// Seconds the field stays marked after a wrong answer.
const FAILED_FOR: f64 = 3.0;
/// Tileception's logo, the website's favicon at twice the size with rounded
/// corners; shown for its sessions when no other login screen's badge is
/// installed.
const TILECEPTION_BADGE: &[u8] = include_bytes!("../../../../resources/session-badge.svg");

/// What a click on a rectangle does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Person(usize),
    Session(usize),
    Run(Action),
    /// A switch of the accessibility panel, by its row.
    Aid(usize),
    Launcher,
    /// The keyboard layout in the bar, when there are several.
    Layout,
    Panel(Panel),
    /// A launcher row, by position.
    Action(usize),
    /// The launcher itself, around its rows.
    Palette,
}

struct LoginLayout {
    avatar: Rect,
    name: Rect,
    sub: Rect,
    field: Rect,
    submit: Rect,
    hint: Rect,
    /// Locked with rain: the card's avatar beside the name, which reads from
    /// the left, and a lock in the corner where the locked tab would be.
    compact: Option<Rect>,
}

struct PaletteLayout {
    panel: Rect,
    field: Rect,
    rows: Vec<Rect>,
}

struct Scene {
    screen: Rect,
    bar: Rect,
    launcher_button: Rect,
    /// The bar's battery and keyboard layout, each with its label.
    battery: Option<(Rect, String)>,
    keyboard: Option<(Rect, String)>,
    panels: Vec<(Panel, Rect)>,
    tabs: Vec<(usize, Rect)>,
    /// Arrows at the ends of a tab strip too long to show at once, each
    /// with the person it moves to (none at the end) and whether it points left.
    tab_arrows: Vec<(Rect, Option<usize>, bool)>,
    /// With people as tiles: each shown person's tile, by person.
    cards: Vec<(usize, Rect)>,
    login: Option<LoginLayout>,
    /// Session rows, by session.
    rows: Vec<(usize, Rect)>,
    power: Vec<(Action, Rect)>,
    /// The accessibility panel's switches, by row.
    aids: Vec<(usize, Rect)>,
    /// Locked: the one tab, saying whose session it is.
    locked_tab: Option<Rect>,
    /// Locked: what happened while away, the notifications it may show
    /// (newest first), and play or pause.
    away: Option<Rect>,
    away_rows: Vec<Rect>,
    media: Option<Rect>,
    palette: Option<PaletteLayout>,
}

/// Text rect inside the login field, to the left of the submit button.
pub(super) fn field_text(field: Rect, submit: Rect) -> Rect {
    Rect::new(field.x + 16.0, field.y, submit.x - field.x - 24.0, field.h)
}

fn panel_rect(panels: &[(Panel, Rect)], panel: Panel) -> Option<Rect> {
    panels.iter().find(|(candidate, _)| *candidate == panel).map(|(_, rect)| *rect)
}

/// Where a panel's content goes, under its title.
fn body(rect: Rect) -> Rect {
    Rect::new(rect.x + 14.0, rect.y + 40.0, (rect.w - 28.0).max(0.0), (rect.h - 54.0).max(0.0))
}

impl Tileception {
    /// When the login or lock screen next changes by itself: its rain,
    /// fades, the shake after a wrong password, the waiting dots, its
    /// carets, its clock and the machine's uptime.
    pub(crate) fn greeter_due(&self, greeter: &Greeter, now: std::time::Instant) -> Due {
        let within =
            |since: std::time::Instant, seconds: f64| now.saturating_duration_since(since).as_secs_f64() < seconds;
        let still = greeter.file.reduce_motion;
        let rain_drawn = wallpaper_fallback(greeter) == WallpaperFallback::Rain && !greeter.aid_on(Aid::HighContrast);
        // After a wrong answer the field shakes (not with reduced motion)
        // and the rain turns to the danger colour and back; the field's
        // highlight then stays, still, until it goes.
        let (failed_moving, failed_ends) = greeter.failed_at.map_or((false, Due::Never), |failed_at| {
            let moves_for = if still { 0.0 } else { SHAKE }.max(if rain_drawn { RAIN_ALARM } else { 0.0 });
            let ends = failed_at + std::time::Duration::from_secs_f64(FAILED_FOR);
            (within(failed_at, moves_for), Due::ahead(ends, now))
        });
        let moving = (rain_drawn && !still)
            || greeter.leaving.is_some()
            // The waiting dots pulse, unless motion is reduced.
            || (greeter.busy() && !still)
            || within(greeter.switched_at, CROSSFADE)
            || failed_moving
            || greeter.palette.as_ref().and_then(|palette| palette.opened).is_some_and(|opened| within(opened, 0.16));
        let clock = if shows_seconds(&greeter.file.clock_format) {
            crate::redraw::next_second(now)
        } else {
            crate::redraw::next_minute(now)
        };
        let caret = if greeter.palette.is_some() {
            crate::redraw::caret(self.start, now)
        } else if greeter.focus == Panel::Login && !greeter.busy() {
            // The login field hides its caret while a password is checked.
            crate::redraw::caret(greeter.typed_at, now)
        } else {
            Due::Never
        };
        // The ages of what came in while away ("now", "1 min").
        let away = self
            .lock_screen_notifications()
            .1
            .iter()
            .fold(Due::Never, |due, (notification, _)| due.min(crate::ui::ago_due(notification.created, now)));
        Due::every(moving).min(failed_ends).min(clock).min(caret).min(uptime_due(now)).min(away)
    }

    fn greeter_scene(&self) -> Scene {
        let screen = self.output_rect();
        let bar = Rect::new(screen.x, screen.y, screen.w, BAR_H);
        let launcher_button = Rect::new(bar.right() - 40.0, bar.y + 3.0, 32.0, BAR_H - 6.0);
        let panels = self.greeter_panels();
        // Right to left from the launcher: battery, then keyboard layout.
        let style = Style::new(self.theme.font_size * 0.9, self.theme.muted);
        let mut right = launcher_button.x - 8.0;
        let battery = self.battery.reading.as_ref().map(|reading| {
            let label = format!("{}%", reading.percent);
            let width = self.measure_text(&label, style, 300.0).0 + 8.0;
            right -= width + 4.0;
            (Rect::new(right, bar.y + 3.0, width, BAR_H - 6.0), label)
        });
        let keyboard = self.greeter.as_deref().and_then(|greeter| greeter.active_layout()).map(|(layout, variant)| {
            let label = super::keymap::short(layout, variant);
            let width = 22.0 + self.measure_text(&label, style, 300.0).0 + 10.0;
            right -= width + 4.0;
            (Rect::new(right, bar.y + 3.0, width, BAR_H - 6.0), label)
        });
        let mut scene = Scene {
            screen,
            bar,
            launcher_button,
            battery,
            keyboard,
            panels: panels.clone(),
            tabs: Vec::new(),
            tab_arrows: Vec::new(),
            cards: Vec::new(),
            login: None,
            rows: Vec::new(),
            power: Vec::new(),
            aids: Vec::new(),
            locked_tab: None,
            away: None,
            away_rows: Vec::new(),
            media: None,
            palette: None,
        };
        let Some(greeter) = self.greeter.as_deref() else { return scene };

        if let Some(login) = panel_rect(&panels, Panel::Login)
            && greeter.rain_clock()
        {
            scene.login = Some(self.card_login(login));
        } else if let Some(login) = panel_rect(&panels, Panel::Login) {
            // One person needs no tabs; someone not listed is in the launcher then.
            let mut top = login.y + 14.0;
            // Where the name and field go: the panel, or the selected person's tile.
            let mut area = login;
            if greeter.locked() {
                scene.locked_tab = Some(Rect::new(login.x + 6.0, login.y + 6.0, (login.w - 12.0).min(260.0), TAB_H));
                top = login.y + 6.0 + TAB_H + 10.0;
            } else if greeter.cards() {
                let gap = self.config.file.general.gap.clamp(4.0, 32.0);
                for (person, card) in card_tiles(login, gap, greeter.people(), greeter.user) {
                    if person == greeter.user {
                        area = card;
                    }
                    scene.cards.push((person, card));
                }
            } else if greeter.accounts.len() > 1 {
                let strip = Rect::new(login.x + 6.0, login.y + 6.0, login.w - 12.0, TAB_H);
                let plus = 34.0;
                let account_count = greeter.accounts.len();
                let gap = 3.0;
                let room = strip.w - plus - gap;
                let fits = ((room + gap) / (TAB_MIN + gap)).floor().max(1.0) as usize;
                let (mut tab_left, mut room) = (strip.x, room);
                let shown = if account_count > fits {
                    // Arrows at both ends, and as many tabs as fit between them.
                    room -= 2.0 * (TAB_ARROW + gap);
                    let fits = ((room + gap) / (TAB_MIN + gap)).floor().max(1.0) as usize;
                    let shown = tab_window(account_count, greeter.user, fits);
                    let left = Rect::new(tab_left, strip.y, TAB_ARROW, strip.h);
                    let right = Rect::new(strip.right() - plus - gap - TAB_ARROW, strip.y, TAB_ARROW, strip.h);
                    scene.tab_arrows.push((left, shown.start.checked_sub(1), true));
                    scene.tab_arrows.push((right, Some(shown.end).filter(|&index| index < account_count), false));
                    tab_left += TAB_ARROW + gap;
                    shown
                } else {
                    0..account_count
                };
                let count = shown.len() as f64;
                let tab_width = ((room - gap * (count - 1.0)) / count).clamp(1.0, 240.0);
                for (column, index) in shown.enumerate() {
                    scene.tabs.push((
                        index,
                        Rect::new(tab_left + column as f64 * (tab_width + gap), strip.y, tab_width, strip.h),
                    ));
                }
                scene.tabs.push((account_count, Rect::new(strip.right() - plus, strip.y, plus, strip.h)));
                top = strip.bottom() + 10.0;
            }
            // Larger text needs taller lines.
            let font_size = f64::from(self.theme.font_size);
            let (name_h, sub_h) = ((font_size * 1.7 * 1.35).max(30.0), (font_size * 1.7).max(22.0));
            let column_h = AVATAR + 14.0 + name_h + sub_h + 22.0 + FIELD_H + 12.0 + 24.0;
            let room = area.bottom() - top;
            let avatar_top = top + ((room - column_h) / 2.0).max(0.0);
            let center_x = area.x + area.w / 2.0;
            let avatar = Rect::new(center_x - AVATAR / 2.0, avatar_top, AVATAR, AVATAR);
            let name = Rect::new(area.x + 16.0, avatar.bottom() + 14.0, area.w - 32.0, name_h);
            let sub = Rect::new(name.x, name.bottom(), name.w, sub_h);
            let field_width = (area.w - 48.0).clamp(1.0, 360.0);
            let field = Rect::new(center_x - field_width / 2.0, sub.bottom() + 22.0, field_width, FIELD_H);
            let submit = Rect::new(field.right() - 40.0, field.y + 8.0, 32.0, 32.0);
            let hint = Rect::new(area.x + 16.0, field.bottom() + 12.0, area.w - 32.0, 24.0);
            scene.login = Some(LoginLayout { avatar, name, sub, field, submit, hint, compact: None });
        }

        if let Some(session) = panel_rect(&panels, Panel::Session)
            && greeter.rain_clock()
        {
            let (count, rows, media) = self.away_strip(greeter);
            let summary = strip_summary(session, rows);
            if count > 0 {
                scene.away = Some(summary);
            }
            for row in 0..rows {
                let top = summary.bottom() + 6.0 + row as f64 * (AWAY_ROW_H + 6.0);
                scene.away_rows.push(Rect::new(summary.x, top, summary.w, AWAY_ROW_H));
            }
            if media {
                let width = PLAYER_W.min(summary.w);
                scene.media = Some(Rect::new(summary.right() - width, summary.y + 4.0, width, ROW_H - 8.0));
            }
        } else if let Some(session) = panel_rect(&panels, Panel::Session)
            && greeter.locked()
        {
            let inner = body(session);
            let mut top = inner.y;
            let media = greeter.file.lock.show_media && self.media.snapshot.media.active().is_some();
            if greeter.file.lock.show_notification_count {
                scene.away = Some(Rect::new(inner.x, inner.y, inner.w, ROW_H + 8.0));
                top += ROW_H + 20.0;
                // As many as fit above the player.
                let bottom = inner.bottom() - if media { 64.0 + 12.0 } else { 0.0 };
                for _ in self.lock_screen_notifications().1 {
                    if top + AWAY_ROW_H > bottom {
                        break;
                    }
                    scene.away_rows.push(Rect::new(inner.x, top, inner.w, AWAY_ROW_H));
                    top += AWAY_ROW_H + 6.0;
                }
                if !scene.away_rows.is_empty() {
                    top += 6.0;
                }
            }
            if media {
                let player = Rect::new(inner.x, top, inner.w, 64.0);
                scene.media = Some(Rect::new(player.right() - 48.0, player.y + 14.0, 36.0, 36.0));
            }
        } else if let Some(session) = panel_rect(&panels, Panel::Session) {
            let inner = body(session);
            let power_y = inner.bottom() - 36.0;
            for (index, action) in [Action::Suspend, Action::Restart, Action::PowerOff].into_iter().enumerate() {
                scene.power.push((action, Rect::new(inner.x + index as f64 * 44.0, power_y, 36.0, 36.0)));
            }
            let fits = ((power_y - 14.0 - inner.y) / (ROW_H + 4.0)).floor().max(0.0) as usize;
            // Keep keyboard focus visible while browsing, otherwise the chosen session.
            let chosen =
                if greeter.focus == Panel::Session { greeter.session_cursor } else { greeter.session_of_selected() };
            let first = (chosen + 1).saturating_sub(fits);
            for (row, index) in (first..greeter.sessions.len()).take(fits).enumerate() {
                scene.rows.push((index, Rect::new(inner.x, inner.y + row as f64 * (ROW_H + 4.0), inner.w, ROW_H)));
            }
        }

        if let Some(panel) = panel_rect(&panels, Panel::Accessibility) {
            let inner = body(panel);
            let fits = ((inner.h + 4.0) / (ROW_H + 4.0)).floor().max(0.0) as usize;
            for row in 0..Aid::ALL.len().min(fits) {
                scene.aids.push((row, Rect::new(inner.x, inner.y + row as f64 * (ROW_H + 4.0), inner.w, ROW_H)));
            }
        }

        if greeter.palette.is_some() {
            let actions = self.greeter_actions().len();
            let width = (screen.w - 48.0).clamp(1.0, 560.0);
            let shown = actions.clamp(1, PALETTE_ROWS);
            let height = 12.0 + 44.0 + 10.0 + shown as f64 * (ROW_H + 2.0) + 10.0;
            let panel = Rect::new(
                screen.x + (screen.w - width) / 2.0,
                screen.y + (screen.h * 0.2).max(BAR_H + 16.0),
                width,
                height,
            );
            let field = Rect::new(panel.x + 12.0, panel.y + 12.0, panel.w - 24.0, 44.0);
            let rows = (0..actions.min(PALETTE_ROWS))
                .map(|index| Rect::new(field.x, field.bottom() + 10.0 + index as f64 * (ROW_H + 2.0), field.w, ROW_H))
                .collect();
            scene.palette = Some(PaletteLayout { panel, field, rows });
        }
        scene
    }

    /// Bounds of the login field and its submit button, unless covered by the launcher.
    pub(super) fn greeter_field_place(&self) -> Option<(Rect, Rect)> {
        let scene = self.greeter_scene();
        let login = scene.login.filter(|_| scene.palette.is_none())?;
        Some((login.field, login.submit))
    }

    /// Clickable hit targets in priority order (the login field and submit button are handled
    /// separately by [`Self::greeter_pointer_target`]).
    pub(super) fn greeter_targets(&self) -> Vec<(Rect, Target)> {
        let scene = self.greeter_scene();
        let mut out = Vec::new();
        if let Some(palette) = &scene.palette {
            let first = self.greeter.as_deref().map_or(0, palette_first);
            out.extend(palette.rows.iter().enumerate().map(|(index, rect)| (*rect, Target::Action(first + index))));
            out.push((palette.panel, Target::Palette));
            return out;
        }
        out.push((scene.launcher_button, Target::Launcher));
        if let Some((rect, _)) = &scene.keyboard {
            out.push((*rect, Target::Layout));
        }
        out.extend(scene.tabs.iter().map(|(person, rect)| (*rect, Target::Person(*person))));
        out.extend(
            scene.tab_arrows.iter().filter_map(|(rect, next, _)| next.map(|person| (*rect, Target::Person(person)))),
        );
        out.extend(scene.cards.iter().map(|(person, rect)| (*rect, Target::Person(*person))));
        out.extend(scene.aids.iter().map(|(row, rect)| (*rect, Target::Aid(*row))));
        out.extend(scene.rows.iter().map(|(session, rect)| (*rect, Target::Session(*session))));
        out.extend(scene.power.iter().map(|(action, rect)| (*rect, Target::Run(*action))));
        out.extend(scene.media.map(|rect| (rect, Target::Run(Action::Media))));
        out.extend(scene.panels.iter().map(|(panel, rect)| (*rect, Target::Panel(*panel))));
        out
    }

    /// The greeter, topmost first: the bar, tiles and palette, then the
    /// backdrop between them, kept apart so frost can blur it.
    pub fn greeter_elements(&self, renderer: &mut GlesRenderer) -> (Vec<OutputElement>, Vec<OutputElement>) {
        let Some(greeter) = self.greeter.as_deref() else { return Default::default() };
        let mut out = Vec::new();
        // Leaving for the session: everything fades to black, which the
        // session's first frames fade in from.
        if let Some(leaving_since) = greeter.leaving {
            let gone = ease_out(leaving_since.elapsed().as_secs_f64() / super::FADE_OUT.as_secs_f64());
            out.push(crate::render::solid(&self.output_rect(), [0.0, 0.0, 0.0, gone as f32], self.scale));
        }
        // Notifications above everything (locked, only Tileception's own).
        out.extend(self.notification_elements(renderer));
        let scene = self.greeter_scene();
        let theme = &self.theme;
        let fade = ease_out(greeter.switched_at.elapsed().as_secs_f64() / CROSSFADE) as f32;
        let accent =
            (greeter.previous_accent.0.mix(theme.accent, fade), greeter.previous_accent.1.mix(theme.accent_end, fade));
        let mut painter = Painter::new(self, renderer);
        self.greeter_draw_backdrop(&mut painter, greeter, scene.screen, accent);
        let backdrop = painter.finish();

        let mut painter = Painter::new(self, renderer);
        self.greeter_draw_bar(&mut painter, greeter, &scene);
        for (panel, rect) in &scene.panels {
            let focused = greeter.focus == *panel && greeter.palette.is_none();
            // People as tiles stand on their own, without the panel around them.
            if *panel != Panel::Login || scene.cards.is_empty() {
                // Over rain, a little of it shows through.
                let fill = if greeter.rain_clock() { 0.9 } else { 0.985 };
                frame(&mut painter, *rect, focused, accent, fill);
            }
            match panel {
                Panel::Login => self.greeter_draw_login(&mut painter, greeter, &scene, accent),
                Panel::Clock => self.greeter_draw_clock(&mut painter, greeter, *rect, focused, accent),
                Panel::Motd => {
                    greeter_draw_motd(&mut painter, &self.theme, greeter, *rect, focused.then_some(accent.0))
                }
                Panel::Session if greeter.rain_clock() => {
                    self.greeter_draw_away_strip(&mut painter, &scene, *rect, accent)
                }
                Panel::Session if greeter.locked() => {
                    self.greeter_draw_away(&mut painter, greeter, &scene, *rect, focused, accent)
                }
                Panel::Session => self.greeter_draw_sessions(&mut painter, greeter, &scene, *rect, focused, accent),
                Panel::Accessibility => {
                    self.greeter_draw_accessibility(&mut painter, greeter, &scene, *rect, focused, accent)
                }
            }
        }
        if let Some(palette) = &scene.palette {
            self.greeter_draw_palette(&mut painter, greeter, palette, accent);
        }
        out.extend(painter.finish());
        (out, backdrop)
    }

    /// Between the tiles: a backdrop from the person's accent, or with
    /// per-user looks off, the `[theme]` wallpaper.
    fn greeter_draw_backdrop(&self, painter: &mut Painter, greeter: &Greeter, screen: Rect, accent: (Colour, Colour)) {
        let theme = &self.theme;
        let fallback = wallpaper_fallback(greeter);
        painter.fill(screen, theme.background, 0.0);
        if greeter.aid_on(Aid::HighContrast) {
            return;
        }
        match fallback {
            WallpaperFallback::Generated => {
                // A soft wash of the person's accent, brightest in two corners.
                painter
                    .shape(screen, Shape { fill: (accent.0.alpha(0.10), accent.1.alpha(0.07)), ..Default::default() });
                let spot = (screen.w.min(screen.h) * 0.35).max(1.0);
                let corner =
                    |centre_x: f64, centre_y: f64| Rect::new(centre_x - spot / 2.0, centre_y - spot / 2.0, spot, spot);
                let glow = |colour: Colour| Shape {
                    radius: (spot / 2.0) as f32,
                    fill: (colour.alpha(0.10), colour.alpha(0.10)),
                    glow_radius: (spot * 0.8) as f32,
                    glow: colour.alpha(0.16),
                    ..Default::default()
                };
                painter.shape(corner(screen.x + screen.w * 0.12, screen.bottom() - screen.h * 0.1), glow(accent.0));
                painter.shape(corner(screen.right() - screen.w * 0.1, screen.y + screen.h * 0.18), glow(accent.1));
            }
            WallpaperFallback::System => {
                if let Some(wallpaper) = &self.wallpaper.picture {
                    painter.image(&wallpaper.buffer, (screen.x, screen.y));
                    painter.fill(screen, Colour([0.0, 0.0, 0.0, 0.35]), 0.0);
                }
            }
            WallpaperFallback::Flat => {}
            WallpaperFallback::Rain => self.greeter_draw_rain(painter, greeter, screen, accent),
        }
        // Shared wallpapers over that: the newly selected person's fades in,
        // over the one before when the person changed. People shown as
        // tiles carry their own.
        if greeter.file.per_user.wallpaper && !greeter.cards() {
            let fade = ease_out(greeter.switched_at.elapsed().as_secs_f64() / CROSSFADE) as f32;
            let mut layer = |person: usize, alpha: f32| {
                if let Some((wallpaper, size)) = greeter.wallpapers.get(&person).filter(|_| alpha > 0.0) {
                    painter.alpha = alpha;
                    painter.image(wallpaper, centred(screen, self.scale, *size));
                    painter.fill(screen, Colour([0.0, 0.0, 0.0, 0.3]), 0.0);
                }
            };
            if greeter.previous_user != greeter.user {
                layer(greeter.previous_user, 1.0 - fade);
            }
            layer(greeter.user, fade);
            painter.alpha = 1.0;
        }
    }

    /// Streams of tile glyphs, from the accent at the head to its end colour
    /// in the tail, briefly the danger colour after a wrong password. Locked,
    /// the clock is drawn in it above the tiles, as tiles of its own.
    fn greeter_draw_rain(&self, painter: &mut Painter, greeter: &Greeter, screen: Rect, accent: (Colour, Colour)) {
        let theme = &self.theme;
        let grid = rain::Grid::new(screen);
        let moment = rain::moment(self.start.elapsed().as_secs_f64(), greeter.file.reduce_motion);
        let alarm = greeter
            .failed_at
            .map_or(0.0, |failed_at| 1.0 - failed_at.elapsed().as_secs_f64() / RAIN_ALARM)
            .clamp(0.0, 1.0) as f32;
        let (head, tail) = (accent.0.mix(theme.danger, alarm), accent.1.mix(theme.danger, alarm));
        let white = Colour([1.0; 4]);
        let clock = if greeter.rain_clock() {
            let area = self.greeter_rain_lock(greeter).clock;
            rain::carve(&local_time(&greeter.file.clock_format), &grid, area)
                .or_else(|| rain::carve(&local_time("%H:%M"), &grid, area))
        } else {
            None
        };
        // Quieter behind the clock, so it stands out.
        let strength: f32 = if clock.is_some() { 0.55 } else { 1.0 };
        let mut quarters = rain_gl::Quarters::new(grid.cols, grid.rows);
        let mut lit_cells = Vec::new();
        let mut clock_cells = Vec::new();
        for col in 0..grid.cols {
            let cells = rain::column(col, grid.rows, moment);
            for (row, lit) in cells.into_iter().enumerate() {
                let cell = grid.rect(col, row);
                if clock.as_ref().is_some_and(|carved| carved[row * grid.cols + col]) {
                    clock_cells.push((cell, lit));
                    continue;
                }
                let Some(lit) = lit else { continue };
                let colour = if lit.head {
                    head.mix(white, 0.7).alpha(strength.max(0.8))
                } else {
                    tail.mix(head, lit.bright).alpha((0.12 + 0.8 * lit.bright) * strength)
                };
                quarters.light(col, row, lit.glyph, colour.0);
                lit_cells.push((lit.glyph, cell, colour));
            }
        }
        // One element drawn by a shader; a rectangle per quarter when the
        // shader is not available.
        let area = Rect::new(
            grid.left + painter.offset.0,
            grid.top + painter.offset.1,
            grid.cols as f64 * grid.cell,
            grid.rows as f64 * grid.cell,
        );
        let output = self.output.as_ref().map(|output| output.name()).unwrap_or_default();
        let gap = ((grid.cell * 0.1).max(1.0) * self.scale) as f32;
        let alpha = painter.alpha;
        let geometry = crate::render::physical(&area, self.scale);
        let element = (alpha > 0.0)
            .then(|| self.rain.borrow_mut().element(painter.renderer(), &output, quarters, geometry, gap, alpha))
            .flatten();
        if let Some(element) = element {
            painter.element(OutputElement::Rain(element));
        } else {
            for (glyph, cell, colour) in lit_cells {
                for part in rain::quadrants(glyph, cell) {
                    painter.solid(part, colour);
                }
            }
        }
        // The clock's tiles, with the rain passing over them.
        for (cell, lit) in clock_cells {
            let inset = (grid.cell * 0.05).max(1.0);
            let tile = Rect::new(cell.x + inset, cell.y + inset, cell.w - 2.0 * inset, cell.h - 2.0 * inset);
            painter.solid(tile, head.mix(white, 0.1).alpha(0.82));
            if let Some(lit) = lit.filter(|lit| lit.bright > 0.4) {
                for part in rain::quadrants(lit.glyph, cell) {
                    painter.solid(part, head.mix(white, 0.75).alpha(lit.bright));
                }
            }
        }
    }

    fn greeter_draw_bar(&self, painter: &mut Painter, greeter: &Greeter, scene: &Scene) {
        let theme = &self.theme;
        let bar = scene.bar;
        painter.frosted(bar, Shape::filled(theme.surface, 0.0));
        painter.fill(Rect::new(bar.x, bar.bottom() - 1.0, bar.w, 1.0), theme.border, 0.0);
        // The Tide mark: a tall tile beside two small ones.
        let (left, top, size) = (bar.x + 14.0, bar.y + (BAR_H - 14.0) / 2.0, 6.0);
        painter.fill(Rect::new(left, top, size, 14.0), theme.accent, 1.5);
        painter.fill(Rect::new(left + size + 2.0, top, size, size), theme.accent, 1.5);
        painter.fill(Rect::new(left + size + 2.0, top + size + 2.0, size, size), theme.accent_end, 1.5);
        painter.text(
            &greeter.hostname,
            Rect::new(left + 22.0, bar.y, 240.0, BAR_H),
            Style::new(theme.font_size * 0.95, theme.muted),
        );
        let now = format!("{} \u{00b7} {}", local_time("%A %-d %B"), local_time(&greeter.file.clock_format));
        painter.text(&now, bar, Style::new(theme.font_size, theme.text).bold().align(Align::Centre));
        let style = Style::new(theme.font_size * 0.9, theme.muted);
        if let Some((rect, label)) = &scene.battery {
            painter.text(label, *rect, style.align(Align::Centre));
        }
        if let Some((rect, label)) = &scene.keyboard {
            let pointer = Point::new(self.pointer.x, self.pointer.y);
            if rect.contains(pointer) {
                painter.fill(*rect, theme.surface_raised, theme.radius);
            }
            painter.glyph(glyph::KEYBOARD, Rect::new(rect.x + 4.0, rect.y, 18.0, rect.h), 14, theme.muted);
            painter.text(label, Rect::new(rect.x + 26.0, rect.y, rect.w - 28.0, rect.h), style);
        }
        let open = greeter.palette.is_some();
        if open {
            painter.fill(scene.launcher_button, theme.accent.alpha(0.16), theme.radius);
        }
        painter.glyph(glyph::POWER, scene.launcher_button, 16, if open { theme.accent } else { theme.text });
    }

    fn greeter_draw_login(&self, painter: &mut Painter, greeter: &Greeter, scene: &Scene, accent: (Colour, Colour)) {
        let theme = &self.theme;
        self.greeter_draw_cards(painter, greeter, scene, accent);
        let strip =
            scene.tabs.iter().map(|(_, rect)| *rect).chain(scene.tab_arrows.iter().map(|(rect, _, _)| *rect)).reduce(
                |merged, tab| {
                    Rect::new(
                        merged.x.min(tab.x),
                        merged.y,
                        tab.right().max(merged.right()) - merged.x.min(tab.x),
                        merged.h,
                    )
                },
            );
        if let Some(strip) = strip {
            let around = Rect::new(strip.x - 3.0, strip.y - 3.0, strip.w + 6.0, strip.h + 6.0);
            painter.fill(around, theme.background.alpha(0.5), theme.radius);
        }
        for (person, rect) in &scene.tabs {
            let active = *person == greeter.user;
            let (accent_start, accent_end) = greeter.accent_of(theme, *person);
            if active {
                let tint =
                    Shape { fill: (accent.0.alpha(0.16), accent.0.alpha(0.05)), radius: 4.0, ..Default::default() };
                painter.shape(*rect, tint);
                let underline = Rect::new(rect.x + 2.0, rect.bottom() - 2.0, rect.w - 4.0, 2.0);
                painter.shape(underline, Shape { radius: 1.0, fill: accent, ..Default::default() });
            }
            let colour = if active { theme.text } else { theme.muted };
            match greeter.accounts.get(*person) {
                Some(account) => {
                    let dot = Rect::new(rect.x + 8.0, rect.y + (rect.h - 18.0) / 2.0, 18.0, 18.0);
                    self.greeter_draw_avatar(painter, greeter, *person, dot, (accent_start, accent_end), 0.62);
                    let label = Rect::new(dot.right() + 7.0, rect.y, rect.w - 40.0, rect.h);
                    let style = Style::new(theme.font_size * 0.95, colour);
                    painter.text(&account.name, label, if active { style.bold() } else { style });
                }
                None => painter.glyph(PLUS, *rect, 14, colour),
            }
        }
        for (rect, target, left) in &scene.tab_arrows {
            let colour = if target.is_some() { theme.muted } else { theme.muted.alpha(0.3) };
            painter.glyph(if *left { CHEVRON_LEFT } else { CHEVRON_RIGHT }, *rect, 14, colour);
        }
        if let (Some(tab), Some(account)) = (scene.locked_tab, greeter.selected()) {
            painter.fill(
                Rect::new(tab.x - 3.0, tab.y - 3.0, tab.w + 6.0, tab.h + 6.0),
                theme.background.alpha(0.5),
                theme.radius,
            );
            painter.shape(
                tab,
                Shape { fill: (accent.0.alpha(0.16), accent.0.alpha(0.05)), radius: 4.0, ..Default::default() },
            );
            let underline = Rect::new(tab.x + 2.0, tab.bottom() - 2.0, tab.w - 4.0, 2.0);
            painter.shape(underline, Shape { radius: 1.0, fill: accent, ..Default::default() });
            painter.glyph(glyph::LOCK, Rect::new(tab.x + 6.0, tab.y, 22.0, tab.h), 14, accent.0);
            let label = format!("{} \u{00b7} locked", account.name);
            painter.text(
                &label,
                Rect::new(tab.x + 32.0, tab.y, tab.w - 40.0, tab.h),
                Style::new(theme.font_size * 0.95, theme.text).bold(),
            );
        }

        let Some(layout) = &scene.login else { return };
        let account = greeter.selected();
        painter.shape(
            Rect::new(layout.avatar.x - 5.0, layout.avatar.y - 5.0, layout.avatar.w + 10.0, layout.avatar.h + 10.0),
            Shape {
                radius: (layout.avatar.w / 2.0 + 5.0) as f32,
                border_width: 1.5,
                border: accent.0.alpha(0.45),
                glow_radius: 18.0,
                glow: accent.0.alpha(0.18),
                ..Default::default()
            },
        );
        self.greeter_draw_avatar(painter, greeter, greeter.user, layout.avatar, accent, 0.42);

        let typed_name = greeter.name.text.as_str();
        let name = match account {
            Some(account) => account.name.clone(),
            None if greeter.named => typed_name.trim().to_string(),
            None => "Someone not listed".to_string(),
        };
        let (name_size, align) = if layout.compact.is_some() { (1.5, Align::Left) } else { (1.7, Align::Centre) };
        painter.text(&name, layout.name, Style::new(theme.font_size * name_size, theme.text).bold().align(align));
        if let Some(mark) = layout.compact {
            painter.glyph(glyph::LOCK, mark, 16, accent.0);
        }
        let session = greeter
            .sessions
            .get(greeter.session_of_selected())
            .map(|entry| entry.name.as_str())
            .unwrap_or("no session");
        let sub = match (&greeter.auth, account) {
            _ if greeter.notice.is_some() => greeter.notice.clone().unwrap_or_default(),
            (Auth::Answering, _) if greeter.locked() => "Unlocking...".to_string(),
            _ if greeter.locked() => match &greeter.mode {
                super::Mode::Lock { locked_at, .. } => format!("Locked at {locked_at}"),
                super::Mode::Login => String::new(),
            },
            (Auth::Asking { text, .. }, _) if !text.is_empty() => text.clone(),
            (Auth::Creating | Auth::Answering, _) => "Logging in...".to_string(),
            (Auth::Starting, _) => format!("Starting {session}..."),
            (_, Some(account)) => {
                let last = greeter
                    .last_login(&account.login)
                    .and_then(|timestamp| last_login(timestamp, &greeter.file.clock_format));
                match (last, account.login != account.name) {
                    (Some(last), true) => format!("{} \u{00b7} last login {last}", account.login),
                    (Some(last), false) => format!("Last login {last}"),
                    (None, true) => format!("{} \u{00b7} {session}", account.login),
                    (None, false) => session.to_string(),
                }
            }
            (_, None) if greeter.named => session.to_string(),
            (_, None) => "Log in with an account that is not listed".to_string(),
        };
        let sub_colour = if greeter.notice.is_some() { theme.danger } else { theme.muted };
        painter.text(&sub, layout.sub, Style::new(theme.font_size * 0.95, sub_colour).align(align));

        // The field, shaking briefly after a wrong answer.
        let failed_for = greeter.failed_at.map(|failed_at| failed_at.elapsed().as_secs_f64());
        let still = greeter.file.reduce_motion;
        let shake = failed_for.map_or(0.0, |elapsed| shake_offset(elapsed, still));
        let failed = failed_for.is_some_and(|elapsed| elapsed < FAILED_FOR);
        let field = Rect::new(layout.field.x + shake, layout.field.y, layout.field.w, layout.field.h);
        let focused = greeter.focus == Panel::Login && greeter.palette.is_none();
        let edge = if failed {
            theme.danger
        } else if focused {
            accent.0
        } else {
            theme.border
        };
        painter.shape(
            field,
            Shape {
                border_width: 1.0,
                border: edge,
                glow_radius: if focused || failed { theme.glow * 0.8 } else { 0.0 },
                glow: edge.alpha(0.2),
                ..Shape::filled(theme.background.alpha(0.9), theme.radius)
            },
        );
        let naming = greeter.naming();
        let busy = greeter.busy();
        let submit = Rect::new(layout.submit.x + shake, layout.submit.y, layout.submit.w, layout.submit.h);
        let ready = !busy && !greeter.typed_nothing();
        let hover = submit.contains(Point::new(self.pointer.x, self.pointer.y));
        painter.button(submit, Button::glyph(glyph::ARROW_RIGHT, Look::Primary).enabled(ready), hover);

        let inner = field_text(field, submit);
        let caret_on = focused && !busy && greeter.typed_at.elapsed().as_millis() % 1000 < 600;
        if busy && !naming {
            // Show pulsing dots while waiting for authentication.
            let (pitch, since) = (15.0, self.start.elapsed().as_secs_f64());
            let shown = ((inner.w - 8.0) / pitch).floor().clamp(1.0, 6.0) as usize;
            for index in 0..shown {
                let alpha = waiting_dot_alpha(since, index, still);
                let dot = Rect::new(inner.x + index as f64 * pitch + 3.5, field.y + field.h / 2.0 - 4.0, 8.0, 8.0);
                painter.fill(dot, theme.text.alpha(alpha as f32), 4.0);
            }
        } else {
            if greeter.typed_nothing() {
                let placeholder = match &greeter.auth {
                    _ if naming => "Username".to_string(),
                    Auth::Asking { text, .. } if !text.is_empty() => text.trim_end_matches(':').to_string(),
                    _ => "Password".to_string(),
                };
                painter.text(&placeholder, inner, Style::new(theme.font_size * super::field::TEXT_SCALE, theme.muted));
            }
            let shown = greeter.shown(theme.font_size);
            let look = crate::text::Field {
                cursor: shown.cursor,
                anchor: shown.anchor.filter(|_| focused && !busy),
                visible: caret_on,
                accent: accent.0.straight_rgba8(),
            };
            let colour = if busy { theme.muted } else { theme.text };
            let image =
                self.text.borrow_mut().field(&shown.text, &theme.font, shown.size, colour, inner.w as f32, look);
            if let Some(image) = image {
                painter.image(&image.buffer, (inner.x, field.y + (field.h - image.height) / 2.0));
            }
        }

        // Caps Lock first: it spoils passwords.
        if greeter.caps_lock && !naming {
            let style = Style::new(theme.font_size * 0.9, theme.warning).bold();
            let (width, _) = painter.measure("Caps Lock is on", 400.0, style);
            let chip = Rect::new(
                layout.hint.x + (layout.hint.w - width - 46.0) / 2.0,
                layout.hint.y - 2.0,
                width + 46.0,
                28.0,
            );
            painter.shape(
                chip,
                Shape {
                    border_width: 1.0,
                    border: theme.warning.alpha(0.5),
                    ..Shape::filled(theme.warning.alpha(0.12), 14.0)
                },
            );
            painter.glyph(glyph::CAPS, Rect::new(chip.x + 8.0, chip.y, 20.0, chip.h), 14, theme.warning);
            painter.text("Caps Lock is on", Rect::new(chip.x + 32.0, chip.y, width + 4.0, chip.h), style);
            return;
        }
        let super_key = if self.nested { "Alt" } else { "Super" };
        let tab = format!("{super_key}+Tab");
        let hints: Vec<(&str, &str)> = if busy {
            Vec::new()
        } else if greeter.locked() {
            vec![("Enter", "unlock"), (super_key, "actions")]
        } else if naming {
            vec![("Enter", "continue"), (super_key, "actions")]
        } else if greeter.other() {
            vec![("Enter", "log in"), ("Esc", "change username")]
        } else if greeter.accounts.len() > 1 {
            vec![(tab.as_str(), "next user"), (super_key, "actions")]
        } else {
            vec![("Enter", "log in"), (super_key, "actions")]
        };
        let width = painter.key_hints(&hints, 0.0, 0.0, true);
        painter.key_hints(
            &hints,
            layout.hint.x + (layout.hint.w - width) / 2.0,
            layout.hint.y + layout.hint.h / 2.0,
            false,
        );
    }

    /// People as tiles, framed like the other tiles with a title of their
    /// own: each over the wallpaper they shared, or else what
    /// `wallpaper_fallback` gives (their accent by default),
    /// darkened so text reads on it. The selected one, in the main tile, gets
    /// the login form from [`Self::greeter_draw_login`]; the others their
    /// picture and name.
    fn greeter_draw_cards(&self, painter: &mut Painter, greeter: &Greeter, scene: &Scene, accent: (Colour, Colour)) {
        let theme = &self.theme;
        let focused = greeter.focus == Panel::Login && greeter.palette.is_none();
        let contrast = greeter.aid_on(Aid::HighContrast);
        for (person, rect) in &scene.cards {
            let active = *person == greeter.user;
            let own = greeter.accent_of(theme, *person);
            let lit = active && focused;
            draw_frame(painter, *rect, lit, own);
            if !contrast {
                let shared = greeter
                    .wallpapers
                    .get(person)
                    .filter(|_| greeter.file.per_user.wallpaper)
                    .map(|(wallpaper, size)| (wallpaper, centred(scene.screen, self.scale, *size)));
                let system = self
                    .wallpaper
                    .picture
                    .as_ref()
                    .map(|wallpaper| (&wallpaper.buffer, (scene.screen.x, scene.screen.y)));
                let fallback = wallpaper_fallback(greeter);
                let picture = match (shared, fallback) {
                    (Some(wallpaper), _) => Some(wallpaper),
                    (None, WallpaperFallback::System) => system,
                    (None, WallpaperFallback::Generated | WallpaperFallback::Flat | WallpaperFallback::Rain) => None,
                };
                match picture {
                    Some((picture, position)) => {
                        painter.clipped(*rect, |clipped| clipped.image(picture, position));
                        let shade = if active { 0.55 } else { 0.65 };
                        painter.fill(*rect, Colour([0.0, 0.0, 0.0, shade]), theme.radius);
                    }
                    None if fallback == WallpaperFallback::Generated => {
                        // Their accent, fading from one colour to the other.
                        let strength = if active { 0.24 } else { 0.14 };
                        let fill = (own.0.alpha(strength), own.1.alpha(strength * 0.6));
                        painter.shape(*rect, Shape { fill, radius: theme.radius, ..Default::default() });
                    }
                    None => {}
                }
            }
            // The frame again over the picture, so its edge stays crisp.
            painter.shape(
                *rect,
                Shape {
                    border_width: 1.0,
                    border: if lit { accent.0.mix(theme.border, 0.35) } else { theme.border },
                    radius: theme.radius,
                    ..Default::default()
                },
            );
            let title = greeter.accounts.get(*person).map_or("Not listed", |account| account.login.as_str());
            draw_title(painter, theme, *rect, title, lit.then_some(accent.0));
            if active {
                continue;
            }
            let font_size = f64::from(theme.font_size);
            // Picture and name centred under the title, smaller in a short tile.
            let name_h = (font_size * 1.6).max(22.0);
            let (below, room) = (rect.y + 32.0, rect.h - 32.0);
            let size = (rect.w * 0.5).min(room - name_h - 22.0).clamp(32.0, 64.0);
            let top = below + ((room - size - 10.0 - name_h) / 2.0).max(0.0);
            let picture = Rect::new(rect.x + (rect.w - size) / 2.0, top, size, size);
            self.greeter_draw_avatar(painter, greeter, *person, picture, own, 0.42);
            let name = greeter.accounts.get(*person).map_or("Someone else", |account| account.name.as_str());
            painter.text(
                name,
                Rect::new(rect.x + 8.0, picture.bottom() + 10.0, rect.w - 16.0, name_h),
                Style::new(theme.font_size, theme.text).align(Align::Centre),
            );
        }
    }

    /// Switches for larger text and high contrast.
    fn greeter_draw_accessibility(
        &self,
        painter: &mut Painter,
        greeter: &Greeter,
        scene: &Scene,
        rect: Rect,
        focused: bool,
        accent: (Colour, Colour),
    ) {
        let theme = &self.theme;
        draw_title(painter, theme, rect, "Accessibility", focused.then_some(accent.0));
        for (row, line) in &scene.aids {
            let Some(aid) = Aid::ALL.get(*row).copied() else { continue };
            let enabled = greeter.aid_on(aid);
            if focused && *row == greeter.aid_cursor {
                painter.shape(
                    *line,
                    Shape {
                        border_width: 1.0,
                        border: accent.0.alpha(0.7),
                        radius: theme.radius,
                        ..Default::default()
                    },
                );
            }
            painter.glyph(
                aid.glyph(),
                Rect::new(line.x + 6.0, line.y, 28.0, line.h),
                16,
                if enabled { accent.0 } else { theme.muted },
            );
            painter.text(
                aid.label(),
                Rect::new(line.x + 42.0, line.y, (line.w - 42.0 - 60.0).max(0.0), line.h),
                Style::new(theme.font_size, theme.text),
            );
            let track = Rect::new(line.right() - 48.0, line.y + (line.h - 22.0) / 2.0, 38.0, 22.0);
            crate::panel::draw_switch(painter, track, enabled, false, true);
        }
    }

    /// An avatar picture, or the initial on the accent gradient.
    fn greeter_draw_avatar(
        &self,
        painter: &mut Painter,
        greeter: &Greeter,
        index: usize,
        rect: Rect,
        accent: (Colour, Colour),
        text: f32,
    ) {
        let theme = &self.theme;
        let account = greeter.accounts.get(index);
        if let Some(picture) = account.and_then(|entry| self.greeter_avatar_buffer(greeter, entry, rect.w)) {
            painter.image(&picture, (rect.x, rect.y));
            return;
        }
        painter.shape(rect, Shape { radius: (rect.w / 2.0) as f32, fill: accent, ..Default::default() });
        match account {
            Some(account) => {
                let initial: String = account.name.chars().take(1).collect::<String>().to_uppercase();
                let style = Style::new((rect.h as f32 * text).max(6.0), theme.on_accent).bold().align(Align::Centre);
                painter.text(&initial, rect, style);
            }
            None => painter.glyph(USER, rect, (rect.w * 0.5).round().max(8.0) as u32, theme.on_accent),
        }
    }

    fn greeter_avatar_buffer(
        &self,
        greeter: &Greeter,
        account: &super::Account,
        size: f64,
    ) -> Option<MemoryRenderBuffer> {
        let path = account.icon.as_ref()?;
        let pixels = (size * self.scale).round().max(1.0) as u32;
        let key = (account.login.clone(), pixels);
        greeter
            .avatars
            .borrow_mut()
            .entry(key)
            .or_insert_with(|| {
                let rgba = super::accounts::avatar_pixels(path, pixels)?;
                Some(MemoryRenderBuffer::from_slice(
                    &rgba,
                    smithay::backend::allocator::Fourcc::Abgr8888,
                    (pixels as i32, pixels as i32),
                    1,
                    smithay::utils::Transform::Normal,
                    None,
                ))
            })
            .clone()
    }

    /// The time and date centred, the current week under them and the
    /// battery and machine as pills along the bottom, each when there is room.
    fn greeter_draw_clock(
        &self,
        painter: &mut Painter,
        greeter: &Greeter,
        rect: Rect,
        focused: bool,
        accent: (Colour, Colour),
    ) {
        let theme = &self.theme;
        draw_title(painter, theme, rect, "Clock", focused.then_some(accent.0));
        let inner = body(rect);
        let font_size = f64::from(theme.font_size);
        let min_time = font_size * 1.6 * 1.25 + 24.0;
        let pill_style = Style::new(theme.font_size * 0.85, theme.muted);
        // Plugins' readings first, while locked; then the machine.
        let mut pills: Vec<(Option<&'static str>, String)> =
            self.lock_readings(greeter).into_iter().map(|(symbol, label)| (Some(symbol), label)).collect();
        pills.extend(self.battery.reading.as_ref().map(|reading| (None, reading.describe())));
        pills.extend(machine(&greeter.hostname, &greeter.kernel).into_iter().map(|label| (None, label)));
        let mut room = inner.h;
        if !pills.is_empty() && room >= PILL_H + 12.0 + min_time {
            room -= PILL_H + 12.0;
            let mut left = inner.x;
            for (symbol, label) in &pills {
                let icon = if symbol.is_some() { 18.0 } else { 0.0 };
                let width = painter.measure(label, 400.0, pill_style).0 + 20.0 + icon;
                if left + width > inner.right() {
                    break;
                }
                let pill = Rect::new(left, inner.bottom() - PILL_H, width, PILL_H);
                painter.fill(pill, theme.surface_raised, (PILL_H / 2.0) as f32);
                if let Some(symbol) = symbol {
                    painter.glyph(symbol, Rect::new(pill.x + 8.0, pill.y, 16.0, pill.h), 13, theme.muted);
                }
                let text = Rect::new(pill.x + icon, pill.y, pill.w - icon, pill.h);
                painter.text(label, text, pill_style.align(Align::Centre));
                left += width + 6.0;
            }
        }
        let now = local_tm();
        let strip_h = (font_size * 4.2).round();
        let strip_w = inner.w.min(7.0 * 84.0 + 6.0 * 6.0);
        let strip = now.filter(|_| strip_w >= 7.0 * 40.0 && room >= font_size * 3.5 * 1.25 + 24.0 + 20.0 + strip_h);
        let below = 24.0 + if strip.is_some() { 20.0 + strip_h } else { 0.0 };
        // Wider tiles get a bigger time, up to about one and a half times.
        let grow = (rect.w / 600.0).clamp(1.0, 1.6) as f32;
        let size = (theme.font_size * 5.6 * grow).min(((room - below) / 1.25) as f32).max(theme.font_size * 1.6);
        let block = f64::from(size) * 1.25 + below;
        let top = inner.y + ((room - block) / 2.0).max(0.0);
        let time = Rect::new(inner.x, top, inner.w, f64::from(size) * 1.25);
        painter.text(
            &local_time(&greeter.file.clock_format),
            time,
            Style::new(size, theme.text).weight(300).align(Align::Centre),
        );
        let date = Rect::new(inner.x, time.bottom(), inner.w, 24.0);
        painter.text(
            &local_time("%A %-d %B"),
            date,
            Style::new(theme.font_size * 1.05, theme.muted).align(Align::Centre),
        );
        if let Some(now) = strip {
            let week = Rect::new(inner.x + (inner.w - strip_w) / 2.0, date.bottom() + 20.0, strip_w, strip_h);
            draw_week(painter, theme, week, &now, accent);
        }
    }

    /// Locked with rain: where the clock, the login card and the away strip go.
    pub(super) fn greeter_rain_lock(&self, greeter: &Greeter) -> super::layout::RainLock {
        let screen = self.output_rect();
        let area = Rect::new(screen.x, screen.y + BAR_H, screen.w, (screen.h - BAR_H).max(0.0));
        let grid = rain::Grid::new(screen);
        let text = local_time(&greeter.file.clock_format);
        let clock_height = |area: Rect| {
            let height = rain::clock_height(&text, &grid, area);
            if height > 0.0 { height } else { rain::clock_height(&local_time("%H:%M"), &grid, area) }
        };
        let (count, rows, media) = self.away_strip(greeter);
        let away = (count > 0 || media).then_some(2.0 * STRIP_PAD + ROW_H + rows as f64 * (AWAY_ROW_H + 6.0));
        super::layout::rain_lock(area, (grid.left, grid.top), grid.cell, self.card_size(), away, clock_height)
    }

    /// Larger text needs taller lines: the name's and the line under it.
    fn login_lines(&self) -> (f64, f64) {
        let font_size = f64::from(self.theme.font_size);
        ((font_size * 1.7 * 1.35).max(30.0), (font_size * 1.7).max(22.0))
    }

    /// The login card's size, from what it holds.
    fn card_size(&self) -> (f64, f64) {
        let (name_h, sub_h) = self.login_lines();
        let top = CARD_AVATAR.max(name_h + sub_h);
        let width = (f64::from(self.theme.font_size) * 37.0).max(480.0);
        (width, CARD_PAD + top + 24.0 + FIELD_H + 12.0 + 24.0 + CARD_PAD * 0.75)
    }

    /// The login card: the avatar beside the name, the field and hints
    /// under them, a lock in the corner.
    fn card_login(&self, card: Rect) -> LoginLayout {
        let (name_h, sub_h) = self.login_lines();
        let top = CARD_AVATAR.max(name_h + sub_h);
        // The card is whole cells of the rain tall: what it holds goes in
        // the middle of it.
        let content = top + 24.0 + FIELD_H + 12.0 + 24.0;
        let first = card.y + ((card.h - content) / 2.0).max(0.0);
        let avatar = Rect::new(card.x + CARD_PAD, first + (top - CARD_AVATAR) / 2.0, CARD_AVATAR, CARD_AVATAR);
        let mark = Rect::new(card.right() - CARD_PAD - 20.0, first, 20.0, 20.0);
        let text_x = avatar.right() + 18.0;
        let text_w = (mark.x - 8.0 - text_x).max(1.0);
        let name = Rect::new(text_x, first + (top - name_h - sub_h) / 2.0, text_w, name_h);
        let sub = Rect::new(text_x, name.bottom(), text_w, sub_h);
        let field = Rect::new(card.x + CARD_PAD, first + top + 24.0, (card.w - 2.0 * CARD_PAD).max(1.0), FIELD_H);
        let submit = Rect::new(field.right() - 40.0, field.y + 8.0, 32.0, 32.0);
        let hint = Rect::new(card.x + 16.0, field.bottom() + 12.0, card.w - 32.0, 24.0);
        LoginLayout { avatar, name, sub, field, submit, hint, compact: Some(mark) }
    }

    /// What the away strip shows: how many notifications came in (when the
    /// count is shown), how many it lists, and whether there is a player.
    fn away_strip(&self, greeter: &Greeter) -> (usize, usize, bool) {
        let lock = &greeter.file.lock;
        let (count, listed) = if lock.show_notification_count && self.notification_status().is_some() {
            let (count, listed) = self.lock_screen_notifications();
            (count, listed.len())
        } else {
            (0, 0)
        };
        let media = lock.show_media && self.media.snapshot.media.active().is_some();
        // As many as fit under the card on this screen, with a cell to
        // spare above and below; the count says how many more there are.
        let screen = self.output_rect();
        let cell = rain::Grid::new(screen).cell.max(1.0);
        let card = (self.card_size().1 / cell).ceil() * cell;
        let room = screen.h - BAR_H - card - 3.0 * cell - 2.0 * STRIP_PAD - ROW_H;
        let fit = (room / (AWAY_ROW_H + 6.0)).floor().max(0.0) as usize;
        let rows = if count > 0 { listed.min(STRIP_ROWS).min(fit) } else { 0 };
        (count, rows, media)
    }

    /// Locked with rain: a strip under the card with what came in and the
    /// player, there only with something in it.
    fn greeter_draw_away_strip(&self, painter: &mut Painter, scene: &Scene, rect: Rect, accent: (Colour, Colour)) {
        let theme = &self.theme;
        let summary = strip_summary(rect, scene.away_rows.len());
        let right = scene.media.map_or(summary.right(), |button| button.x - 12.0);
        if let Some(row) = scene.away {
            let (count, listed) = self.lock_screen_notifications();
            painter.glyph(glyph::BELL, Rect::new(row.x + 4.0, row.y, 28.0, row.h), 16, accent.0);
            let label = if count == 1 { "1 notification".to_string() } else { format!("{count} notifications") };
            let style = Style::new(theme.font_size, theme.text).bold();
            let (width, _) =
                painter.text(&label, Rect::new(row.x + 38.0, row.y, (right - row.x - 38.0).max(0.0), row.h), style);
            let hidden = count.saturating_sub(scene.away_rows.len());
            if hidden > 0 {
                let note = if hidden == count {
                    "hidden until unlock".to_string()
                } else {
                    format!("{hidden} more after unlock")
                };
                let left = row.x + 38.0 + width + 10.0;
                painter.text(
                    &note,
                    Rect::new(left, row.y, (right - left).max(0.0), row.h),
                    Style::new(theme.font_size * 0.9, theme.muted),
                );
            }
            for (row, (notification, shown)) in scene.away_rows.iter().zip(&listed) {
                self.greeter_draw_away_row(painter, *row, notification, *shown, accent);
            }
        } else if scene.media.is_some() {
            painter.glyph(glyph::MUSIC, Rect::new(summary.x + 4.0, summary.y, 28.0, summary.h), 16, accent.0);
            painter.text(
                "Title hidden until unlock",
                Rect::new(summary.x + 38.0, summary.y, (right - summary.x - 38.0).max(0.0), summary.h),
                Style::new(theme.font_size * 0.9, theme.muted),
            );
        }
        let (Some(button), Some(player)) = (scene.media, self.media.snapshot.media.active()) else { return };
        let playing = player.status == tileception_media::Status::Playing;
        painter.shape(
            button,
            Shape { border_width: 1.0, border: theme.border, ..Shape::filled(theme.surface_raised, theme.radius) },
        );
        painter.glyph(
            if playing { glyph::PAUSE } else { glyph::PLAY },
            Rect::new(button.x + 8.0, button.y, 24.0, button.h),
            14,
            theme.text,
        );
        painter.text(
            if playing { "Playing" } else { "Paused" },
            Rect::new(button.x + 36.0, button.y, button.w - 44.0, button.h),
            Style::new(theme.font_size * 0.9, theme.text).bold(),
        );
    }

    /// Locked: counts of what came in, and the player without its title.
    fn greeter_draw_away(
        &self,
        painter: &mut Painter,
        greeter: &Greeter,
        scene: &Scene,
        rect: Rect,
        focused: bool,
        accent: (Colour, Colour),
    ) {
        let theme = &self.theme;
        draw_title(painter, theme, rect, "While you were away", focused.then_some(accent.0));
        if !greeter.file.lock.show_notification_count && !greeter.file.lock.show_media {
            painter.text(
                "Shown after unlocking",
                body(rect),
                Style::new(theme.font_size, theme.muted).align(Align::Centre),
            );
            return;
        }
        if let (Some(row), Some(_)) = (scene.away, self.notification_status()) {
            let (count, listed) = self.lock_screen_notifications();
            painter.fill(row, theme.surface_raised.alpha(0.6), theme.radius);
            painter.glyph(
                glyph::BELL,
                Rect::new(row.x + 6.0, row.y, 28.0, row.h),
                16,
                if count > 0 { accent.0 } else { theme.muted },
            );
            let label = match count {
                0 => "No new notifications".to_string(),
                1 => "1 notification".to_string(),
                number => format!("{number} notifications"),
            };
            painter.text(
                &label,
                Rect::new(row.x + 42.0, row.y, row.w - 180.0, row.h),
                Style::new(theme.font_size, theme.text),
            );
            // Those counted but not shown, or not all of them.
            let hidden = count.saturating_sub(scene.away_rows.len());
            if hidden > 0 {
                let label = if hidden == count {
                    "hidden until unlock".to_string()
                } else {
                    format!("{hidden} more after unlock")
                };
                let style = Style::new(theme.font_size * 0.8, theme.muted);
                let (width, _) = painter.measure(&label, 300.0, style);
                painter.text(&label, Rect::new(row.right() - width - 12.0, row.y, width + 2.0, row.h), style);
            }
            for (row, (notification, shown)) in scene.away_rows.iter().zip(&listed) {
                self.greeter_draw_away_row(painter, *row, notification, *shown, accent);
            }
        }
        let (Some(button), Some(player)) = (scene.media, self.media.snapshot.media.active()) else { return };
        let panel = Rect::new(rect.x + 14.0, button.y - 14.0, rect.w - 28.0, 64.0);
        painter.fill(panel, theme.surface_raised.alpha(0.6), theme.radius);
        let art = Rect::new(panel.x + 12.0, panel.y + 12.0, 40.0, 40.0);
        painter.shape(
            art,
            Shape { radius: theme.radius, fill: (accent.0.alpha(0.5), accent.1.alpha(0.5)), ..Default::default() },
        );
        painter.glyph(glyph::MUSIC, art, 18, theme.on_accent);
        let playing = player.status == tileception_media::Status::Playing;
        let text = Rect::new(art.right() + 12.0, panel.y + 12.0, button.x - art.right() - 24.0, 20.0);
        painter.text(if playing { "Playing" } else { "Paused" }, text, Style::new(theme.font_size, theme.text).bold());
        let below = Rect::new(text.x, text.bottom(), text.w, 20.0);
        painter.text("Title hidden until unlock", below, Style::new(theme.font_size * 0.85, theme.muted));
        painter.shape(
            button,
            Shape { border_width: 1.0, border: theme.border, ..Shape::filled(theme.surface_raised, theme.radius) },
        );
        painter.glyph(if playing { glyph::PAUSE } else { glyph::PLAY }, button, 16, theme.text);
    }

    /// One notification on the lock screen: which app, and in full what it
    /// says. Never its buttons.
    fn greeter_draw_away_row(
        &self,
        painter: &mut Painter,
        row: Rect,
        notification: &tileception_notify::Notification,
        shown: crate::lock::Shown,
        accent: (Colour, Colour),
    ) {
        let theme = &self.theme;
        painter.fill(row, theme.surface_raised.alpha(0.6), theme.radius);
        let icon = Rect::new(row.x + 8.0, row.y + (row.h - 24.0) / 2.0, 24.0, 24.0);
        match self.notification_icon(notification, 24) {
            IconState::Ready(image) => painter.image(&image, (icon.x, icon.y)),
            IconState::Loading => {}
            IconState::Missing => painter.glyph(glyph::BELL, icon, 16, accent.0),
        }
        let app = if notification.app_name.is_empty() { "Notification" } else { &notification.app_name };
        let full = shown >= crate::lock::Shown::Full;
        let body = crate::notifications::plain_body(&notification.body);
        let (title, detail) = if full {
            let first = body.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or(app);
            (notification.summary.as_str(), first.to_string())
        } else {
            (app, "Hidden until unlock".to_string())
        };
        let when = ago(notification.created);
        let small = Style::new(theme.font_size * 0.8, theme.muted);
        let (when_w, _) = painter.measure(&when, 200.0, small);
        let text_x = icon.right() + 10.0;
        let text_w = (row.right() - 12.0 - when_w - 8.0 - text_x).max(0.0);
        painter.text(
            title,
            Rect::new(text_x, row.y + 6.0, text_w, 20.0),
            Style::new(theme.font_size * 0.95, theme.text).bold().lines(1),
        );
        painter.text(
            &detail,
            Rect::new(text_x, row.y + 26.0, text_w, 20.0),
            Style::new(theme.font_size * 0.85, theme.muted).lines(1),
        );
        painter.text(&when, Rect::new(row.right() - 12.0 - when_w, row.y + 6.0, when_w + 2.0, 20.0), small);
    }

    fn greeter_draw_sessions(
        &self,
        painter: &mut Painter,
        greeter: &Greeter,
        scene: &Scene,
        rect: Rect,
        focused: bool,
        accent: (Colour, Colour),
    ) {
        let theme = &self.theme;
        draw_title(painter, theme, rect, "Session", focused.then_some(accent.0));
        let current = greeter.session_of_selected();
        let last = greeter.selected().and_then(|account| greeter.last_session(&account.login));
        if greeter.sessions.is_empty() {
            painter.text(
                "No sessions installed",
                body(rect),
                Style::new(theme.font_size, theme.muted).align(Align::Centre),
            );
        }
        for (index, row) in &scene.rows {
            let Some(session) = greeter.sessions.get(*index) else { continue };
            let is_current = *index == current;
            if is_current {
                painter.shape(
                    *row,
                    Shape {
                        fill: (accent.0.alpha(0.14), accent.0.alpha(0.04)),
                        radius: theme.radius,
                        ..Default::default()
                    },
                );
            }
            if focused && *index == greeter.session_cursor {
                painter.shape(
                    *row,
                    Shape {
                        border_width: 1.0,
                        border: accent.0.alpha(0.7),
                        radius: theme.radius,
                        ..Default::default()
                    },
                );
            }
            let mark = Rect::new(row.x + 10.0, row.y + (row.h - 20.0) / 2.0, 20.0, 20.0);
            let icons = &self.launcher.icons;
            let logo = session.logo.as_deref();
            let logo = logo.map_or(IconState::Missing, |path| icons.image(path, mark.w as u32)).or_else(|| {
                if !session.session_id.starts_with("tileception") {
                    return IconState::Missing;
                }
                icons.embedded("tileception-badge", TILECEPTION_BADGE, mark.w as u32)
            });
            if let IconState::Ready(logo) = &logo {
                painter.image(logo, (mark.x, mark.y));
            } else if logo.is_missing() {
                // No logo installed: the name's initial.
                painter.fill(mark, theme.surface_raised, 4.0);
                let initial = session.name.chars().take(1).collect::<String>().to_uppercase();
                painter.text(
                    &initial,
                    mark,
                    Style::new(theme.font_size * 0.8, theme.muted).bold().align(Align::Centre),
                );
            }
            let colour = if is_current { theme.text } else { theme.muted };
            let label = Rect::new(mark.right() + 10.0, row.y, row.w - 130.0, row.h);
            painter.text(&session.name, label, Style::new(theme.font_size, colour));
            if Some(*index) == last {
                let style = Style::new(theme.font_size * 0.8, theme.muted);
                let (width, _) = painter.measure("last used", 200.0, style);
                painter.text("last used", Rect::new(row.right() - width - 12.0, row.y, width + 2.0, row.h), style);
            }
        }
        if let Some((_, first)) = scene.power.first() {
            painter.fill(Rect::new(first.x, first.y - 10.0, body(rect).w, 1.0), theme.text.alpha(0.06), 0.0);
        }
        for (action, button) in &scene.power {
            painter.shape(
                *button,
                Shape { border_width: 1.0, border: theme.border, ..Shape::filled(theme.surface_raised, theme.radius) },
            );
            let icon = match action {
                Action::Suspend => glyph::MOON,
                Action::Restart => glyph::RESTART,
                _ => glyph::POWER,
            };
            painter.glyph(icon, *button, 16, theme.muted);
        }
        if let Some((_, last)) = scene.power.last() {
            let hints = [(if self.nested { "Alt" } else { "Super" }, "more actions")];
            let width = painter.key_hints(&hints, 0.0, 0.0, true);
            let right = body(rect).right();
            if right - width > last.right() + 12.0 {
                painter.key_hints(&hints, right - width, last.y + last.h / 2.0, false);
            }
        }
    }

    fn greeter_draw_palette(
        &self,
        painter: &mut Painter,
        greeter: &Greeter,
        palette: &PaletteLayout,
        accent: (Colour, Colour),
    ) {
        let theme = &self.theme;
        let Some(state) = &greeter.palette else { return };
        let opened = state.opened.map_or(1.0, |opened_at| ease_out(opened_at.elapsed().as_secs_f64() / 0.16));
        painter.alpha = opened as f32;
        painter.fill(self.output_rect(), Colour([0.0, 0.0, 0.0, 0.32]), 0.0);
        // Sliding down into place, or with reduced motion only fading in.
        painter.offset = (0.0, if greeter.file.reduce_motion { 0.0 } else { (opened - 1.0) * 12.0 });
        painter.popup(palette.panel);
        painter.shape(
            palette.field,
            Shape {
                border_width: 1.0,
                border: accent.0.alpha(0.45),
                glow_radius: theme.glow * 0.6,
                glow: accent.0.alpha(0.12),
                ..Shape::filled(theme.background, theme.radius)
            },
        );
        let typing = !state.query.is_empty();
        painter.glyph(
            glyph::SEARCH,
            Rect::new(palette.field.x + 8.0, palette.field.y, 28.0, palette.field.h),
            18,
            if typing { accent.0 } else { theme.muted },
        );
        let text = Rect::new(palette.field.x + 42.0, palette.field.y, palette.field.w - 54.0, palette.field.h);
        let style = Style::new(theme.font_size * 1.15, theme.text);
        let (width, _) = if typing {
            painter.text(&state.query, text, style)
        } else {
            painter.text(
                match state.page {
                    super::PalettePage::More => "More...",
                    super::PalettePage::ConfirmFirmware => "Restart into UEFI settings?",
                    super::PalettePage::Main if greeter.locked() => "Power and media",
                    super::PalettePage::Main => "Power, sessions, people",
                },
                text,
                Style { colour: theme.muted, ..style },
            );
            (0.0, 0.0)
        };
        if self.start.elapsed().as_millis() % 1000 < 600 {
            painter.fill(Rect::new(text.x + width + 1.0, text.y + 12.0, 2.0, text.h - 24.0), accent.0, 1.0);
        }
        let actions = self.greeter_actions();
        if actions.is_empty() {
            let row = Rect::new(palette.field.x, palette.field.bottom() + 10.0, palette.field.w, ROW_H);
            painter.text("No matches", row, Style::new(theme.font_size, theme.muted).align(Align::Centre));
        }
        let first = palette_first(greeter);
        for (index, row) in palette.rows.iter().enumerate() {
            let Some((action, label)) = actions.get(first + index) else { break };
            let selected = first + index == state.selected;
            if selected {
                painter.shape(
                    *row,
                    Shape {
                        fill: (accent.0.alpha(0.16), accent.0.alpha(0.05)),
                        radius: theme.radius,
                        ..Default::default()
                    },
                );
            }
            let icon = match action {
                Action::Media => glyph::MUSIC,
                Action::Suspend => glyph::MOON,
                Action::Restart | Action::Firmware | Action::ConfirmFirmware => glyph::RESTART,
                Action::More => glyph::CHEVRON_RIGHT,
                Action::Back => glyph::ARROW_LEFT,
                Action::PowerOff => glyph::POWER,
                Action::Session(_) => glyph::OVERVIEW,
                Action::Person(_) => USER,
                Action::Layout(_) | Action::Keymap(_) => glyph::KEYBOARD,
                Action::Aid(aid) => aid.glyph(),
            };
            painter.glyph(
                icon,
                Rect::new(row.x + 6.0, row.y, 28.0, row.h),
                16,
                if selected { accent.0 } else { theme.muted },
            );
            painter.text(
                label,
                Rect::new(row.x + 42.0, row.y, row.w - 110.0, row.h),
                Style::new(theme.font_size, if selected { theme.text } else { theme.muted }),
            );
            if selected {
                let style = Style::new(theme.font_size * 0.8, theme.muted);
                let (width, _) = painter.measure("Enter", 100.0, style);
                painter.text("Enter", Rect::new(row.right() - width - 12.0, row.y, width + 2.0, row.h), style);
            }
        }
        painter.alpha = 1.0;
        painter.offset = (0.0, 0.0);
    }
}

/// The first launcher row shown, so the selected one is in view.
fn palette_first(greeter: &Greeter) -> usize {
    let selected = greeter.palette.as_ref().map_or(0, |palette| palette.selected);
    (selected + 1).saturating_sub(PALETTE_ROWS)
}

/// Where a picture of `size` pixels goes to show its middle on `screen`, at
/// `scale` pixels per point.
fn centred(screen: Rect, scale: f64, (width, height): (i32, i32)) -> (f64, f64) {
    let scale = if scale > 0.0 { scale } else { 1.0 };
    (screen.x + (screen.w - f64::from(width) / scale) / 2.0, screen.y + (screen.h - f64::from(height) / scale) / 2.0)
}

/// What shows where nobody's shared wallpaper does: with per-user looks
/// off, the `[theme]` wallpaper in place of a wash of someone's accent.
fn wallpaper_fallback(greeter: &Greeter) -> WallpaperFallback {
    match greeter.file.per_user.wallpaper_fallback {
        WallpaperFallback::Generated if !greeter.file.per_user.wallpaper => WallpaperFallback::System,
        other => other,
    }
}

/// A tile, as windows are framed on the desktop.
fn draw_frame(painter: &mut Painter, rect: Rect, focused: bool, accent: (Colour, Colour)) {
    frame(painter, rect, focused, accent, 0.985);
}

/// The away strip's first row: in the middle of the strip, which is whole
/// cells of the rain tall, with the `rows` notifications under it.
fn strip_summary(strip: Rect, rows: usize) -> Rect {
    let content = ROW_H + rows as f64 * (AWAY_ROW_H + 6.0);
    let top = strip.y + ((strip.h - content) / 2.0).max(STRIP_PAD.min(strip.h / 2.0));
    Rect::new(strip.x + STRIP_PAD, top, (strip.w - 2.0 * STRIP_PAD).max(0.0), ROW_H)
}

/// A tile's frame, filled at `fill` opacity.
fn frame(painter: &mut Painter, rect: Rect, focused: bool, accent: (Colour, Colour), fill: f32) {
    let theme = painter.theme();
    // Frosted, the shadow cannot be offset: it would show through.
    let drop = if theme.frost { 0.0 } else { 4.0 };
    painter.shape(
        Rect::new(rect.x, rect.y + drop, rect.w, rect.h),
        Shape { radius: theme.radius, glow_radius: 14.0, glow: Colour([0.0, 0.0, 0.0, 0.2]), ..Default::default() },
    );
    painter.frosted(
        rect,
        Shape {
            border_width: 1.0,
            border: if focused { accent.0.mix(theme.border, 0.35) } else { theme.border },
            glow_radius: if focused { theme.glow * 0.7 } else { 0.0 },
            glow: accent.0.alpha(0.12),
            ..Shape::filled(theme.surface.alpha(fill), theme.radius)
        },
    );
}

/// A panel's title, with a small dot before it.
/// The administrator's message, paragraph by paragraph, as far as it fits.
fn greeter_draw_motd(
    painter: &mut Painter,
    theme: &crate::theme::Theme,
    greeter: &Greeter,
    rect: Rect,
    lit: Option<Colour>,
) {
    draw_title(painter, theme, rect, &greeter.file.motd.title, lit);
    let inner = body(rect);
    let style = Style::new(theme.font_size, theme.text.alpha(0.86)).lines(12);
    let mut top = inner.y;
    for paragraph in greeter.motd.split("\n\n").map(|raw| raw.split_whitespace().collect::<Vec<_>>().join(" ")) {
        let (_, height) = painter.measure(&paragraph, inner.w, style);
        if paragraph.is_empty() || top + height > inner.bottom() {
            continue;
        }
        painter.text(&paragraph, Rect::new(inner.x, top, inner.w, height), style);
        top += height + 10.0;
    }
}

/// A tile's title after a status dot, lit in `lit` while the tile has focus.
fn draw_title(painter: &mut Painter, theme: &crate::theme::Theme, rect: Rect, title: &str, lit: Option<Colour>) {
    painter.fill(Rect::new(rect.x + 14.0, rect.y + 17.0, 6.0, 6.0), lit.unwrap_or(theme.muted.alpha(0.8)), 3.0);
    painter.text(
        title,
        Rect::new(rect.x + 26.0, rect.y + 8.0, rect.w - 40.0, 24.0),
        Style::new(theme.font_size * 0.95, theme.muted).bold(),
    );
}

const USER: &str = r#"<circle cx="12" cy="8" r="4"/><path d="M4 21a8 8 0 0 1 16 0"/>"#;
const PLUS: &str = r#"<path d="M12 5v14M5 12h14"/>"#;
const CHEVRON_LEFT: &str = r#"<path d="M15 6l-6 6 6 6"/>"#;
const CHEVRON_RIGHT: &str = r#"<path d="M9 6l6 6-6 6"/>"#;

/// People as tiles in `area`, laid out as windows are: the selected person
/// in the main tile, the others stacked beside it, `gap` apart, or below it
/// on a tall panel. Which of `count` people (someone not listed last, always
/// shown) get a tile, and where. When the stack would get too crowded, it
/// shows fewer people, those nearest the selected one.
fn card_tiles(area: Rect, gap: f64, count: usize, selected: usize) -> Vec<(usize, Rect)> {
    let listed = count.saturating_sub(1);
    let tall = area.h > area.w;
    let (main, stack) = if tall {
        let main_h = ((area.h - gap) * CARD_MAIN).round();
        (
            Rect::new(area.x, area.y, area.w, main_h),
            Rect::new(area.x, area.y + main_h + gap, area.w, area.h - main_h - gap),
        )
    } else {
        let main_w = ((area.w - gap) * CARD_MAIN).round();
        (
            Rect::new(area.x, area.y, main_w, area.h),
            Rect::new(area.x + main_w + gap, area.y, area.w - main_w - gap, area.h),
        )
    };
    // Along the stack: down it beside the main tile, across it below.
    let length = if tall { stack.w } else { stack.h };
    let fits = (((length + gap) / (CARD_MIN + gap)).floor() as usize).max(1);
    let others: Vec<usize> = (0..listed).filter(|person| *person != selected).collect();
    let unlisted = selected != listed;
    let room = fits.saturating_sub(usize::from(unlisted)).max(1);
    let around = others.partition_point(|person| *person < selected);
    let mut stacked: Vec<usize> = others[tab_window(others.len(), around, room)].to_vec();
    if unlisted {
        stacked.push(listed);
    }
    let shown = stacked.len() as f64;
    let each = ((length - gap * (shown - 1.0)) / shown).max(1.0);
    let mut tiles = vec![(selected, main)];
    tiles.extend(stacked.into_iter().enumerate().map(|(index, person)| {
        let start = index as f64 * (each + gap);
        let tile = if tall {
            Rect::new(stack.x + start, stack.y, each, stack.h)
        } else {
            Rect::new(stack.x, stack.y + start, stack.w, each)
        };
        (person, tile)
    }));
    tiles
}

/// Which of `count` people's tabs show when only `fits` do: a run around the
/// selected one, or the last ones while someone not listed is selected.
fn tab_window(count: usize, selected: usize, fits: usize) -> std::ops::Range<usize> {
    if fits >= count {
        return 0..count;
    }
    let first = selected.min(count - 1).saturating_sub(fits / 2).min(count - fits);
    first..first + fits
}

/// Now, broken down in the local time zone.
#[allow(unsafe_code, reason = "the current time comes from libc's time")]
fn local_tm() -> Option<libc::tm> {
    // SAFETY: time accepts a null pointer and only returns the current time.
    local_tm_at(unsafe { libc::time(std::ptr::null_mut()) })
}

/// How far the password field is moved sideways `elapsed` seconds after a
/// wrong answer: a shake that dies down, or with reduced motion none (the
/// red edge says it alone).
fn shake_offset(elapsed: f64, still: bool) -> f64 {
    if still || elapsed >= SHAKE {
        return 0.0;
    }
    (elapsed * 46.0).sin() * 10.0 * (1.0 - elapsed / SHAKE)
}

/// How bright the `index`th dot is while the password is checked, `since`
/// seconds into the greeter: a wave along the dots, or with reduced motion a
/// steady dimmed row.
fn waiting_dot_alpha(since: f64, index: usize, still: bool) -> f64 {
    if still {
        return 0.5;
    }
    0.3 + 0.7 * (0.5 + 0.5 * (since * 7.0 - index as f64 * 0.7).sin())
}

/// `timestamp` (seconds since 1970), broken down in the local time zone.
#[allow(unsafe_code, reason = "local time comes from libc's localtime_r")]
fn local_tm_at(timestamp: libc::time_t) -> Option<libc::tm> {
    let mut datetime = std::mem::MaybeUninit::<libc::tm>::uninit();
    // SAFETY: localtime_r reads `timestamp` and fills the caller-owned `datetime`, which lives past the call.
    if unsafe { libc::localtime_r(&timestamp, datetime.as_mut_ptr()) }.is_null() {
        return None;
    }
    // SAFETY: localtime_r succeeded, so `datetime` is initialised.
    Some(unsafe { datetime.assume_init() })
}

/// Now, as `format` (strftime) gives it in the local time zone.
#[allow(unsafe_code, reason = "the clock is formatted by libc's strftime")]
pub fn local_time(format: &str) -> String {
    local_tm().map(|datetime| format_tm(format, &datetime)).unwrap_or_default()
}

/// `datetime` as `format` (strftime) gives it.
#[allow(unsafe_code, reason = "times are formatted by libc's strftime")]
fn format_tm(format: &str, datetime: &libc::tm) -> String {
    let Ok(format) = std::ffi::CString::new(format) else { return String::new() };
    let mut buffer = [0u8; 128];
    // SAFETY: strftime reads the initialised `datetime`, writes at most buffer.len()
    // bytes and returns how many it wrote before the NUL.
    let written = unsafe { libc::strftime(buffer.as_mut_ptr().cast(), buffer.len(), format.as_ptr(), datetime) };
    String::from_utf8_lossy(&buffer[..written.min(buffer.len())]).into_owned()
}

/// Whether a clock in strftime's `format` shows seconds, with any flag or
/// modifier (`%S`, `%-S`, `%OS`, `%T`, `%c`...): asked of strftime itself, by
/// formatting two times a second apart.
fn shows_seconds(format: &str) -> bool {
    // SAFETY: libc::tm is plain data, and all zeroes is a valid value.
    #[allow(unsafe_code, reason = "a zeroed libc::tm to format")]
    let mut datetime: libc::tm = unsafe { std::mem::zeroed() };
    (datetime.tm_year, datetime.tm_mday, datetime.tm_hour, datetime.tm_min) = (126, 1, 12, 30);
    datetime.tm_sec = 10;
    let before = format_tm(format, &datetime);
    datetime.tm_sec = 11;
    before != format_tm(format, &datetime)
}

/// When someone last logged in, `timestamp` seconds since 1970, said the way the
/// rest of the sentence "Last login ..." needs: "today at 09:12",
/// "yesterday at 18:02", "3 days ago", "last week" or "on 12 October".
fn last_login(timestamp: i64, clock_format: &str) -> Option<String> {
    let then = local_tm_at(timestamp as libc::time_t)?;
    let days = days_between(&then, &local_tm()?)?;
    let time = format_tm(clock_format, &then);
    describe_login(days, &time, &format_tm("%-d %B", &then), &format_tm("%-d %B %Y", &then))
}

/// Calendar days from `then` to `now`, each taken at local noon so daylight
/// saving changes do not shift a day.
#[allow(unsafe_code, reason = "dates are turned back into times by libc's mktime")]
fn days_between(then: &libc::tm, now: &libc::tm) -> Option<i64> {
    let noon = |datetime: &libc::tm| {
        let mut day = *datetime;
        (day.tm_hour, day.tm_min, day.tm_sec, day.tm_isdst) = (12, 0, 0, -1);
        // SAFETY: mktime reads and normalises the caller-owned copy.
        let timestamp = unsafe { libc::mktime(&mut day) };
        (timestamp != -1).then_some(timestamp)
    };
    Some(((noon(now)? - noon(then)?) as f64 / 86_400.0).round() as i64)
}

fn describe_login(days: i64, time: &str, date: &str, dated: &str) -> Option<String> {
    Some(match days {
        ..0 => return None,
        0 => format!("today at {time}"),
        1 => format!("yesterday at {time}"),
        2..=6 => format!("{days} days ago"),
        7..=13 => "last week".to_string(),
        14..=300 => format!("on {date}"),
        _ => format!("on {dated}"),
    })
}

/// How long since the machine started, suspend included, in whole seconds.
fn uptime() -> Option<std::time::Duration> {
    Some(std::time::Duration::from_secs(boot_time()?.as_secs()))
}

/// How long since the machine started, suspend included.
#[allow(unsafe_code, reason = "boot time comes from libc's clock_gettime")]
fn boot_time() -> Option<std::time::Duration> {
    let mut now = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: clock_gettime only writes the caller-owned `now`.
    if unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut now) } != 0 {
        return None;
    }
    Some(std::time::Duration::new(u64::try_from(now.tv_sec).ok()?, u32::try_from(now.tv_nsec).ok()?))
}

/// When the uptime shown next changes: at its next whole minute.
fn uptime_due(now: std::time::Instant) -> Due {
    let since = std::time::Instant::now().saturating_duration_since(now);
    boot_time().map(|booted| booted.saturating_sub(since)).map_or(Due::Never, |since_boot| {
        let into = since_boot.as_nanos() % 60_000_000_000;
        let left = u64::try_from(60_000_000_000 - into).unwrap_or(0);
        Due::Then(now + std::time::Duration::from_nanos(left) + std::time::Duration::from_millis(2))
    })
}

/// The host, how long it has been up and its kernel, such as
/// "workstation", "up 3 d 4 h" and "Linux 6.17.0".
fn machine(hostname: &str, kernel: &str) -> Vec<String> {
    let uptime_text = uptime().map(|elapsed| {
        let minutes = elapsed.as_secs() / 60;
        let (days, hours, minutes) = (minutes / (24 * 60), minutes / 60 % 24, minutes % 60);
        match (days, hours) {
            (0, 0) => format!("up {minutes} min"),
            (0, _) => format!("up {hours} h {minutes} min"),
            _ => format!("up {days} d {hours} h"),
        }
    });
    let kernel = (!kernel.is_empty()).then(|| format!("Linux {kernel}"));
    [Some(hostname.to_string()).filter(|name| !name.is_empty()), uptime_text, kernel].into_iter().flatten().collect()
}

/// The days of `year`'s `month` (0 is January).
fn days_in_month(year: i32, month: i32) -> i32 {
    match month {
        1 if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 => 29,
        1 => 28,
        3 | 5 | 8 | 10 => 30,
        _ => 31,
    }
}

/// The days of `now`'s week, Monday to Sunday, running into the months
/// either side.
fn week_days(now: &libc::tm) -> [i32; 7] {
    let year = now.tm_year + 1900;
    let length = days_in_month(year, now.tm_mon);
    let before = if now.tm_mon == 0 { 31 } else { days_in_month(year, now.tm_mon - 1) };
    // Columns from Monday; tm_wday counts from Sunday.
    let monday = now.tm_mday - (now.tm_wday + 6) % 7;
    std::array::from_fn(|offset| match monday + offset as i32 {
        day if day < 1 => before + day,
        day if day > length => day - length,
        day => day,
    })
}

/// This week as seven chips, weekday over day, today lit.
fn draw_week(painter: &mut Painter, theme: &crate::theme::Theme, rect: Rect, now: &libc::tm, accent: (Colour, Colour)) {
    let gap = 6.0;
    let width = (rect.w - gap * 6.0) / 7.0;
    let today = ((now.tm_wday + 6) % 7) as usize;
    for (weekday, (day, name)) in week_days(now).iter().zip(["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su"]).enumerate() {
        let chip = Rect::new(rect.x + weekday as f64 * (width + gap), rect.y, width, rect.h);
        if weekday == today {
            painter.shape(
                chip,
                Shape {
                    radius: theme.radius,
                    fill: (accent.0.alpha(0.16), accent.1.alpha(0.06)),
                    ..Default::default()
                },
            );
            painter.fill(Rect::new(chip.x + 4.0, chip.bottom() - 2.0, chip.w - 8.0, 2.0), accent.0, 1.0);
        } else {
            painter.fill(chip, theme.surface_raised.alpha(0.7), theme.radius);
        }
        let colour = if weekday == today { theme.text } else { theme.muted };
        let half = chip.h * 0.42;
        painter.text(
            name,
            Rect::new(chip.x, chip.y + 4.0, chip.w, half),
            Style::new(theme.font_size * 0.8, colour).align(Align::Centre),
        );
        let number = Style::new(
            theme.font_size * 1.35,
            if weekday == today || weekday < 5 { theme.text } else { theme.text.alpha(0.6) },
        );
        painter.text(
            &day.to_string(),
            Rect::new(chip.x, chip.y + half, chip.w, chip.h - half - 4.0),
            if weekday == today { number.bold() } else { number }.align(Align::Centre),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date_tm(year: i32, month: i32, mday: i32, wday: i32) -> libc::tm {
        // SAFETY: libc::tm is plain data, and all zeroes is a valid value.
        #[allow(unsafe_code, reason = "a zeroed libc::tm for tests")]
        let mut datetime: libc::tm = unsafe { std::mem::zeroed() };
        (datetime.tm_year, datetime.tm_mon, datetime.tm_mday, datetime.tm_wday) = (year - 1900, month, mday, wday);
        datetime
    }

    #[test]
    fn a_clock_shows_seconds_with_any_flag() {
        for format in ["%H:%M:%S", "%H:%M:%OS", "%H:%M:%-S", "%T", "%r", "%_S"] {
            assert!(shows_seconds(format), "{format}");
        }
        for format in ["%H:%M", "%-I:%M %p", "%R", "100%%S"] {
            assert!(!shows_seconds(format), "{format}");
        }
    }

    /// The filled rectangles of an SVG made of plain `<rect>`s, scaled by
    /// `scale`, ignoring the clip path's rectangle.
    fn svg_tiles(svg: &str, scale: f64) -> Vec<(String, [f64; 4])> {
        let attr = |tag: &str, name: &str| {
            let start = tag.find(&format!(" {name}=\"")).map(|found| found + name.len() + 3)?;
            tag[start..].split('"').next().map(str::to_owned)
        };
        svg.split("<rect")
            .skip(1)
            .filter_map(|tag| {
                let fill = attr(tag, "fill")?;
                let num = |name| attr(tag, name).map_or(0.0, |value| value.parse::<f64>().expect("a number") * scale);
                Some((fill, [num("x"), num("y"), num("width"), num("height")]))
            })
            .collect()
    }

    #[test]
    fn the_built_in_badge_is_the_favicon() {
        let favicon = include_str!("../../../../website/public/favicon.svg");
        let badge = std::str::from_utf8(TILECEPTION_BADGE).expect("the badge is text");
        assert_eq!(svg_tiles(badge, 1.0), svg_tiles(favicon, 2.0), "the badge has the favicon's tiles");
    }

    #[test]
    fn the_week_runs_into_the_months_around_it() {
        // Thursday 29 October 2026.
        assert_eq!(week_days(&date_tm(2026, 9, 29, 4)), [26, 27, 28, 29, 30, 31, 1]);
        // Sunday 1 March 2026: the week began in February.
        assert_eq!(week_days(&date_tm(2026, 2, 1, 0)), [23, 24, 25, 26, 27, 28, 1]);
        // Friday 1 January 2027: back into December.
        assert_eq!(week_days(&date_tm(2027, 0, 1, 5)), [28, 29, 30, 31, 1, 2, 3]);
    }

    #[test]
    fn the_tab_strip_keeps_the_selected_person_in_view() {
        assert_eq!(tab_window(3, 0, 5), 0..3);
        assert_eq!(tab_window(10, 0, 4), 0..4);
        assert_eq!(tab_window(10, 5, 4), 3..7);
        assert_eq!(tab_window(10, 9, 4), 6..10);
        // Someone not listed: the last tabs, beside the + tab.
        assert_eq!(tab_window(10, 10, 4), 6..10);
    }

    #[test]
    fn people_as_tiles_put_the_selected_one_in_the_main_tile() {
        let area = Rect::new(0.0, 0.0, 1000.0, 800.0);
        // Three listed and someone not listed: the selected one first and
        // widest, the others stacked beside it in order.
        let tiles = card_tiles(area, 10.0, 4, 1);
        assert_eq!(tiles.iter().map(|(person, _)| *person).collect::<Vec<_>>(), [1, 0, 2, 3]);
        let (_, main) = tiles[0];
        assert_eq!((main.x, main.y, main.h), (0.0, 0.0, 800.0));
        assert!(main.w > 600.0);
        for (_, tile) in &tiles[1..] {
            assert!((tile.x - (main.right() + 10.0)).abs() < 1e-9);
            assert!((tile.right() - 1000.0).abs() < 1e-9);
        }
        assert!((tiles[3].1.bottom() - 800.0).abs() < 1e-9);
        assert!((tiles[2].1.y - (tiles[1].1.bottom() + 10.0)).abs() < 1e-9);
        // Someone not listed selected: everyone else in the stack.
        let tiles = card_tiles(area, 10.0, 4, 3);
        assert_eq!(tiles.iter().map(|(person, _)| *person).collect::<Vec<_>>(), [3, 0, 1, 2]);
    }

    #[test]
    fn a_crowded_stack_shows_those_nearest_the_selected_one() {
        let area = Rect::new(0.0, 0.0, 1000.0, 500.0);
        let tiles = card_tiles(area, 10.0, 21, 12);
        let people: Vec<usize> = tiles.iter().map(|(person, _)| *person).collect();
        assert_eq!(people[0], 12);
        assert_eq!(people.last(), Some(&20));
        assert!(people.len() < 21);
        assert!(tiles[1..].iter().all(|(_, tile)| tile.h >= CARD_MIN));
        assert!(people[1..people.len() - 1].iter().all(|person| person.abs_diff(12) <= 3));
    }

    #[test]
    fn on_a_tall_panel_the_stack_goes_below() {
        let tiles = card_tiles(Rect::new(0.0, 0.0, 600.0, 1000.0), 10.0, 3, 0);
        let (_, main) = tiles[0];
        assert_eq!((main.w, main.y), (600.0, 0.0));
        assert!(tiles[1..].iter().all(|(_, tile)| tile.y > main.bottom() && (tile.h - tiles[1].1.h).abs() < 1e-9));
        assert!((tiles[2].1.right() - 600.0).abs() < 1e-9);
    }

    #[test]
    fn logins_are_said_relative_to_today() {
        let say = |days| describe_login(days, "18:02", "12 October", "12 October 2025");
        assert_eq!(say(0).as_deref(), Some("today at 18:02"));
        assert_eq!(say(1).as_deref(), Some("yesterday at 18:02"));
        assert_eq!(say(3).as_deref(), Some("3 days ago"));
        assert_eq!(say(9).as_deref(), Some("last week"));
        assert_eq!(say(20).as_deref(), Some("on 12 October"));
        assert_eq!(say(400).as_deref(), Some("on 12 October 2025"));
        // A clock set back since.
        assert_eq!(say(-1), None);
    }

    #[test]
    fn february_follows_leap_years() {
        assert_eq!(days_in_month(2024, 1), 29);
        assert_eq!(days_in_month(2026, 1), 28);
        assert_eq!(days_in_month(1900, 1), 28);
        assert_eq!(days_in_month(2000, 1), 29);
    }

    #[test]
    fn reduced_motion_holds_the_field_and_dots_still() {
        let moved = (1..20).map(|step| shake_offset(f64::from(step) * 0.02, false));
        assert!(moved.into_iter().any(|offset| offset.abs() > 1.0));
        assert!((1..20).all(|step| shake_offset(f64::from(step) * 0.02, true) == 0.0));
        assert_eq!(shake_offset(SHAKE, false), 0.0);

        let wave: Vec<f64> = (0..6).map(|index| waiting_dot_alpha(0.4, index, false)).collect();
        assert!(wave.iter().any(|alpha| (alpha - wave[0]).abs() > 0.1));
        let held = waiting_dot_alpha(0.4, 3, true);
        assert!((0..10u8).all(|step| waiting_dot_alpha(f64::from(step) * 0.1, usize::from(step), true) == held));
    }
}
