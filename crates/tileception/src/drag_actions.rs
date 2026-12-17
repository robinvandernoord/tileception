//! The file-action reel: when `general.file_actions` is on, dragging local
//! files shows a small panel beside the drag's card with what Shift, Ctrl
//! and Alt hold for them (Convert, Tools, Actions; see `catalog.rs` in `tileception-files`).
//!
//! Tapping one of those keys opens its list as a reel; the wheel and Up and
//! Down browse it, going around within the open list. Tapping
//! the same key again steps through its list. Held, the keys still reach
//! the dragging program for its own copy or move choice, and Super is left
//! alone. Esc closes the list again, back to a normal drop.
//!
//! With an action chosen, releasing the button calls the drop off (the
//! program under the pointer gets nothing and the dragging program hears
//! it was cancelled) and then carries out the action (`file_delivery.rs`):
//! what it makes is dropped on the window under the pointer once it is
//! ready, or saved beside the original. Actions that are not available
//! here do nothing at all.

use std::time::{Duration, Instant};

use smithay::{
    input::{
        keyboard::{keysyms, xkb},
        pointer::{ButtonEvent, MotionEvent},
    },
    utils::{SERIAL_COUNTER, Serial},
};
use tileception_core::Rect;

use crate::{
    Tileception,
    config::Mods,
    file_actions::{self, Entry, Family, Selection, Status},
    file_delivery::Target,
    input::AxisInput,
    launcher::Paste,
    shapes::Shape,
    text_input::TextInput,
    theme::Colour,
    ui::{Align, Painter, Style},
};

/// A modifier let go sooner than this after being pressed is a tap.
const TAP: Duration = Duration::from_millis(450);
/// Scrolling stopped this long ago starts counting afresh.
const WHEEL_PAUSE: Duration = Duration::from_millis(260);
/// Touchpad travel, in its scroll units, for one step.
const FINGER_STEP: f64 = 40.0;
const WIDTH: f64 = 280.0;
const ROW: f64 = 28.0;
/// Rows the open reel shows, the chosen one in the middle.
const REEL_ROWS: usize = 5;
const PREVIEWS: usize = 3;

/// The panel's state for one drag.
pub struct Reel {
    selection: Selection,
    lists: [Vec<Entry>; 3],
    preview: bool,
    open: Option<Family>,
    search: Option<Search>,
    index: [usize; 3],
    wheel_rest: f64,
    wheel_at: Option<Instant>,
}

struct Search {
    input: TextInput,
    compose: Option<xkb::compose::State>,
    serial: Serial,
    results: Vec<(Family, usize)>,
    index: usize,
}

impl Reel {
    /// None when nothing could be done with the selection.
    pub fn new(selection: Selection, preview: bool) -> Option<Reel> {
        let provider = file_actions::provider();
        let lists = Family::ALL.map(|family| provider.actions(&selection, family));
        if lists.iter().all(Vec::is_empty) {
            return None;
        }
        Some(Reel {
            selection,
            lists,
            preview,
            open: None,
            search: None,
            index: [0; 3],
            wheel_rest: 0.0,
            wheel_at: None,
        })
    }

    pub fn visible(&self) -> bool {
        self.preview || self.expanded()
    }

    fn expanded(&self) -> bool {
        self.open.is_some() || self.search.is_some()
    }

    fn refresh_search(&mut self) {
        let Some(search) = &mut self.search else { return };
        let query = search.input.text.to_lowercase();
        let terms: Vec<_> = query.split_whitespace().collect();
        search.results.clear();
        search.index = 0;
        if terms.is_empty() {
            return;
        }
        for family in Family::ALL {
            for (index, entry) in self.lists[family.index()].iter().enumerate() {
                let label =
                    [entry.label.as_str(), entry.key, entry.short.as_str(), entry.tag.unwrap_or(""), family.label()]
                        .join(" ")
                        .to_lowercase();
                if terms.iter().all(|term| label.contains(term)) {
                    search.results.push((family, index));
                }
            }
        }
    }

    fn result(&self, search: &Search, position: usize) -> Option<&Entry> {
        let &(family, index) = search.results.get(position)?;
        self.list(family).get(index)
    }

    fn list(&self, family: Family) -> &[Entry] {
        &self.lists[family.index()]
    }

    /// What a release would carry out.
    pub fn chosen(&self) -> Option<&Entry> {
        if let Some(search) = &self.search {
            return self.result(search, search.index);
        }
        let family = self.open?;
        self.list(family).get(self.index[family.index()])
    }

    /// One row on, around from the last to the first within the open list.
    fn step(&mut self, direction: i64) {
        if let Some(search) = &mut self.search {
            if !search.results.is_empty() {
                search.index = (search.index as i64 + direction).rem_euclid(search.results.len() as i64) as usize;
            }
            return;
        }
        let Some(family) = self.open else {
            self.open = Family::ALL.into_iter().find(|family| !self.list(*family).is_empty());
            return;
        };
        let length = self.list(family).len() as i64;
        if length > 0 {
            self.index[family.index()] = (self.index[family.index()] as i64 + direction).rem_euclid(length) as usize;
        }
    }

    /// A tapped key opens its list, or steps through it when already open.
    pub(crate) fn jump(&mut self, family: Family) {
        if self.search.take().is_none() && self.open == Some(family) {
            let length = self.list(family).len();
            if length > 0 {
                self.index[family.index()] = (self.index[family.index()] + 1) % length;
            }
        } else {
            self.open = Some(family);
        }
    }

    fn scroll(&mut self, amount: f64) -> i64 {
        let now = Instant::now();
        if self.wheel_at.is_none_or(|last| now.duration_since(last) > WHEEL_PAUSE) {
            self.wheel_rest = 0.0;
        }
        self.wheel_at = Some(now);
        self.wheel_rest += amount;
        let steps = self.wheel_rest.trunc();
        self.wheel_rest -= steps;
        steps as i64
    }
}

fn family_of(sym: u32) -> Option<Family> {
    match sym {
        keysyms::KEY_Shift_L | keysyms::KEY_Shift_R => Some(Family::Convert),
        keysyms::KEY_Control_L | keysyms::KEY_Control_R => Some(Family::Tools),
        keysyms::KEY_Alt_L | keysyms::KEY_Alt_R | keysyms::KEY_Meta_L | keysyms::KEY_Meta_R => Some(Family::Actions),
        _ => None,
    }
}

impl Tileception {
    /// The reel of a local drag still here, once its files are known.
    fn drag_reel(&mut self) -> Option<&mut Reel> {
        if self.handoff.drags.sent_away() {
            return None;
        }
        let drag = self.drag.as_mut()?;
        drag.preview();
        drag.reel.as_mut()
    }

    /// A key during a drag. True when the reel took it from the programs.
    pub(crate) fn drag_reel_key(&mut self, raw: u32, sym: u32, pressed: bool, held: Mods) -> bool {
        if let Some(family) = family_of(raw) {
            let away = self.handoff.drags.sent_away();
            let Some(drag) = self.drag.as_mut().filter(|drag| !away && drag.offers_file_actions()) else {
                return false;
            };
            if pressed {
                // Only on its own: Super with it is a shortcut.
                drag.tap = (!held.logo).then(|| (family, Instant::now()));
            } else if let Some((tapped, since)) = drag.tap.take()
                && tapped == family
                && since.elapsed() < TAP
            {
                // The files may not be known yet, just after the drag
                // began: the list then opens as soon as they are.
                drag.preview();
                match drag.reel.as_mut() {
                    Some(reel) => reel.jump(family),
                    None if drag.card.is_none() => drag.wanted = Some(family),
                    None => {}
                }
                self.schedule_render();
            }
            // The program still sees its modifiers, for copy or move.
            return false;
        }
        if let Some(drag) = self.drag.as_mut() {
            drag.tap = None;
        }
        let Some(reel) = self.drag_reel() else { return false };
        if !pressed || held.logo || !reel.visible() {
            return false;
        }
        if held == Mods::default() {
            match crate::text_input::plain(sym) {
                keysyms::KEY_Up => reel.step(-1),
                keysyms::KEY_Down => reel.step(1),
                keysyms::KEY_Escape if reel.expanded() => {
                    reel.open = None;
                    reel.search = None;
                }
                _ => return self.drag_reel_search_key(sym, held),
            }
        } else {
            return self.drag_reel_search_key(sym, held);
        }
        self.schedule_render();
        true
    }

    fn drag_reel_search_key(&mut self, sym: u32, held: Mods) -> bool {
        let Some(reel) = self.drag_reel() else { return false };
        if reel.search.is_none() && (held.ctrl || held.alt) {
            return false;
        }
        let was_searching = reel.search.is_some();
        let mut search = reel.search.take().unwrap_or_else(|| Search {
            input: TextInput::default(),
            compose: crate::ui::compose_state(),
            serial: SERIAL_COUNTER.next_serial(),
            results: Vec::new(),
            index: 0,
        });
        let key = search.input.key(&mut search.compose, sym, held);
        let serial = search.serial;
        if was_searching
            || key.changed
            || search.compose.as_ref().is_some_and(|compose| compose.status() == xkb::compose::Status::Composing)
        {
            reel.search = Some(search);
        }
        if key.changed {
            reel.refresh_search();
        }
        if key.used && reel.search.is_some() {
            self.field_clipboard(key.clipboard, Paste::DragActions(serial));
            self.schedule_render();
            return true;
        }
        false
    }

    pub(crate) fn drag_reel_paste(&mut self, serial: Serial, text: &str) {
        if let Some(reel) = self.drag_reel()
            && let Some(search) = &mut reel.search
            && search.serial == serial
            && search.input.paste(text)
        {
            reel.refresh_search();
        }
    }

    /// The wheel during a drag browses the reel. True when it took it.
    pub(crate) fn drag_reel_scroll(&mut self, event: &AxisInput) -> bool {
        let Some(reel) = self.drag_reel().filter(|reel| reel.visible()) else { return false };
        let amount = match (event.vertical_v120, event.vertical) {
            (Some(v120), _) => v120 / 120.0,
            (None, Some(amount)) => amount / FINGER_STEP,
            (None, None) => 0.0,
        };
        if amount == 0.0 {
            return false;
        }
        let steps = reel.scroll(amount);
        for _ in 0..steps.abs() {
            reel.step(steps.signum());
        }
        if steps != 0 {
            self.schedule_render();
        }
        true
    }

    /// The button that holds the drag came up with an action chosen: call
    /// the drop off, then carry the action out. False leaves the release
    /// to the normal path, which drops as usual.
    pub(crate) fn drag_reel_release(&mut self, button: u32, time: u32) -> bool {
        let pointer = self.seat.get_pointer().expect("seat has a pointer");
        if pointer.grab_start_data().is_none_or(|start| start.button != button) {
            return false;
        }
        let Some(reel) = self.drag_reel() else { return false };
        let Some(entry) = reel.chosen().cloned() else { return false };
        let selection = reel.selection.clone();
        // Away from every surface first, so the release drops onto nothing
        // and the dragging program is told the drag was cancelled.
        let location = pointer.current_location();
        // Over a program's window, that is where a result goes.
        let target = self.surface_under(location).map(|(surface, _)| Target { surface, location });
        pointer.motion(self, None, &MotionEvent { location, serial: SERIAL_COUNTER.next_serial(), time });
        let state = smithay::backend::input::ButtonState::Released;
        pointer.button(self, &ButtonEvent { button, state, serial: SERIAL_COUNTER.next_serial(), time });
        pointer.frame(self);
        let effect = file_actions::provider().run(&selection, &entry);
        self.carry_out_file_action(effect, &entry.label, target);
        self.schedule_render();
        true
    }
}

/// The panel beside the drag's card (`anchor`): a line per key with a few
/// of its actions, the open one a reel, and what a release would do.
pub fn draw_reel(painter: &mut Painter, reel: &Reel, anchor: Rect, pointer: (f64, f64), screen: Rect) {
    let theme = painter.theme();
    let line_style = Style::new(theme.font_size * 0.85, theme.text);
    let small = Style::new(theme.font_size * 0.78, theme.muted);
    let chosen = reel.chosen();
    // What a release would do, with room for its wrapped lines.
    let search = reel.search.as_ref();
    let (headline, detail) = match chosen {
        Some(entry) => describe(entry, &reel.selection),
        None if let Some(search) = search => {
            let headline = if search.input.text.trim().is_empty() { "Type to search" } else { "No matching actions" };
            (headline.to_string(), "Esc for a normal drop".to_string())
        }
        None if reel.open.is_some() => {
            ("Nothing here for these files".to_string(), "Esc for a normal drop".to_string())
        }
        None => (String::new(), "Type to search, or tap a key to browse".to_string()),
    };
    let text_width = WIDTH - 28.0;
    let headline_height =
        if headline.is_empty() { 0.0 } else { painter.measure(&headline, text_width, line_style.lines(2)).1 };
    let detail_height = painter.measure(&detail, text_width, small.lines(3)).1;
    let foot_height =
        if reel.expanded() { headline_height + detail_height + 16.0 + 10.0 } else { detail_height + 10.0 };
    let reel_height = REEL_ROWS as f64 * ROW;
    let groups = if search.is_some() { 1.0 } else { 3.0 };
    let height = 6.0 + groups * (ROW + 4.0) + if reel.expanded() { reel_height } else { 0.0 } + foot_height;

    // Beside the card, or to the left of the pointer when there is no room;
    // the chosen row level with the card.
    let mut left = anchor.right() + 8.0;
    if left + WIDTH > screen.right() - 6.0 {
        left = pointer.0 - WIDTH - 14.0;
    }
    let open_at = if search.is_some() { 0 } else { reel.open.map_or(0, Family::index) } as f64;
    let anchor_y = 3.0 + open_at * (ROW + 4.0) + 2.0 + if reel.expanded() { ROW + 2.5 * ROW } else { ROW / 2.0 };
    let wanted = anchor.y + anchor.h.min(60.0) / 2.0 - anchor_y;
    let top = wanted.min(screen.bottom() - height - 6.0).max(screen.y + 6.0);
    let panel = Rect::new(left, top, WIDTH, height);
    // Framed like the drag's card beside it.
    let frame = Shape {
        border_width: 1.0,
        border: theme.border,
        glow_radius: 18.0,
        glow: Colour([0.0, 0.0, 0.0, 0.35]),
        ..Shape::filled(theme.surface_raised.alpha(0.96), theme.popup_radius)
    };
    painter.shape(panel, frame);

    let well = theme.background.alpha(0.55);
    let line_top = if let Some(search) = search {
        let block = Rect::new(panel.x + 5.0, panel.y + 5.0, panel.w - 10.0, ROW + reel_height);
        painter.fill(block, well, 7.0);
        let field = Rect::new(block.x + 12.0, block.y, block.w - 24.0, ROW);
        painter.field(field, &search.input, line_style);
        if !search.results.is_empty() {
            let rows = Rect::new(block.x, block.y + ROW, block.w, reel_height);
            draw_rows(painter, rows, search.index, |position| reel.result(search, position));
        }
        block.bottom() + 2.0
    } else {
        draw_groups(painter, reel, panel, reel_height, line_style, small)
    };

    // What a release does, or how to start.
    if reel.expanded() {
        let not_yet = chosen.is_some_and(|entry| entry.status != Status::Ready);
        let note = Rect::new(panel.x + 5.0, line_top + 3.0, panel.w - 10.0, headline_height + detail_height + 14.0);
        painter.fill(note, well, 7.0);
        let colour = if not_yet { theme.warning } else { theme.text };
        let headline_rect = Rect::new(note.x + 9.0, note.y + 6.0, text_width, headline_height);
        painter.text(&headline, headline_rect, line_style.colour(colour).lines(2));
        let detail_rect = Rect::new(note.x + 9.0, headline_rect.bottom() + 2.0, text_width, detail_height);
        painter.text(&detail, detail_rect, small.lines(3));
    } else {
        painter.text(&detail, Rect::new(panel.x + 13.0, line_top + 2.0, text_width, detail_height), small.lines(3));
    }
}

fn draw_groups(
    painter: &mut Painter,
    reel: &Reel,
    panel: Rect,
    reel_height: f64,
    line_style: Style,
    small: Style,
) -> f64 {
    let theme = painter.theme();
    let mut line_top = panel.y + 3.0;
    for family in Family::ALL {
        let list = reel.list(family);
        let open = reel.open == Some(family);
        let block =
            Rect::new(panel.x + 5.0, line_top + 2.0, panel.w - 10.0, ROW + if open { reel_height } else { 0.0 });
        if open {
            painter.fill(block, theme.background.alpha(0.55), 7.0);
        }
        let centre = block.y + ROW / 2.0;
        let cap_style = Style::new(theme.font_size * 0.68, if open { theme.on_accent } else { theme.muted }).bold();
        let cap_width = (painter.measure(family.key(), 60.0, cap_style).0 + 10.0).max(30.0);
        let cap = Rect::new(block.x + 8.0, centre - 8.0, cap_width, 16.0);
        if open {
            painter.shape(cap, Shape { radius: 4.0, fill: theme.accent_fill(), ..Default::default() });
        } else {
            painter.shape(
                cap,
                Shape { border_width: 1.0, border: theme.border, ..Shape::filled(theme.surface_raised, 4.0) },
            );
        }
        painter.text(family.key(), cap, cap_style.align(Align::Centre));
        let name = Rect::new(cap.right() + 7.0, block.y, 58.0, ROW);
        painter.text(family.label(), name, line_style.bold());
        let more = if open {
            format!("{} of {}", reel.index[family.index()] + 1, list.len())
        } else if list.len() > PREVIEWS {
            format!("+{}", list.len() - PREVIEWS)
        } else {
            String::new()
        };
        let faint = Style::new(theme.font_size * 0.75, theme.muted.alpha(0.8));
        let more_width = if more.is_empty() { 0.0 } else { painter.measure(&more, 80.0, faint).0 };
        painter.text(&more, Rect::new(block.right() - 8.0 - more_width, block.y, more_width + 1.0, ROW), faint);
        if !open {
            let peek = peek(list);
            let room = block.right() - 8.0 - more_width - 6.0 - name.right();
            painter.text(&peek, Rect::new(name.right(), block.y, room.max(1.0), ROW), small);
        } else {
            let rows = Rect::new(block.x, block.y + ROW, block.w, reel_height);
            draw_rows(painter, rows, reel.index[family.index()], |position| list.get(position));
        }
        line_top += block.h + 4.0;
    }

    line_top
}

/// The open list as a drum: the chosen row in a band in the middle.
fn draw_rows<'a>(painter: &mut Painter, area: Rect, index: usize, entry_at: impl Fn(usize) -> Option<&'a Entry>) {
    let theme = painter.theme();
    let middle = (REEL_ROWS / 2) as f64;
    let band = Rect::new(area.x + 4.0, area.y + middle * ROW, area.w - 8.0, ROW);
    painter.fill(band, theme.accent.alpha(0.16), 6.0);
    painter.fill(Rect::new(band.x, band.y + 4.0, 2.0, ROW - 8.0), theme.accent, 1.0);
    let alpha = painter.alpha;
    for slot in 0..REEL_ROWS {
        let offset = slot as i64 - middle as i64;
        let Some(entry) = usize::try_from(index as i64 + offset).ok().and_then(&entry_at) else {
            continue;
        };
        let row = Rect::new(area.x + 8.0, area.y + slot as f64 * ROW, area.w - 16.0, ROW);
        let fade = match offset.abs() {
            0 => 1.0,
            1 => 0.75,
            _ => 0.35,
        };
        let not_yet = entry.status != Status::Ready;
        painter.alpha = alpha * fade * if not_yet { 0.6 } else { 1.0 };
        let current = offset == 0;
        let colour = if current { theme.text } else { theme.muted };
        let lead = Rect::new(row.x, row.y, 40.0, ROW);
        match entry.tag {
            Some(tag) => {
                let badge = Rect::new(lead.x, row.y + 7.0, 40.0, 14.0);
                painter.shape(
                    badge,
                    Shape { border_width: 1.0, border: theme.border, ..Shape::filled(Colour::TRANSPARENT, 4.0) },
                );
                let style = Style::new(theme.font_size * 0.62, colour).bold().align(Align::Centre);
                painter.text(tag, badge, style);
            }
            None => painter.glyph(
                entry.icon,
                Rect::new(lead.x + 12.0, row.y + 6.0, 16.0, 16.0),
                16,
                if current { theme.accent } else { colour },
            ),
        }
        let state_text = if not_yet { "Not here" } else { "" };
        let state_style =
            Style::new(theme.font_size * 0.72, if current && not_yet { theme.warning } else { theme.muted });
        let state_width = if not_yet { painter.measure(state_text, 80.0, state_style).0 } else { 0.0 };
        let label = Rect::new(lead.right() + 8.0, row.y, row.right() - lead.right() - 14.0 - state_width, ROW);
        painter.text(&entry.label, label, Style::new(theme.font_size * 0.88, colour));
        if not_yet {
            painter.text(state_text, Rect::new(row.right() - state_width, row.y, state_width + 1.0, ROW), state_style);
        }
    }
    painter.alpha = alpha;
}

/// A few of a list's actions, the working ones first.
fn peek(list: &[Entry]) -> String {
    if list.is_empty() {
        return "Nothing for these files".into();
    }
    let ready = list.iter().filter(|entry| entry.status == Status::Ready);
    let rest = list.iter().filter(|entry| entry.status != Status::Ready);
    ready.chain(rest).take(PREVIEWS).map(|entry| entry.short.as_str()).collect::<Vec<_>>().join(", ")
}

/// Two lines on what releasing would do with this entry chosen.
fn describe(entry: &Entry, selection: &Selection) -> (String, String) {
    match &entry.status {
        Status::Ready => {
            let headline = match entry.key {
                _ if entry.asks_first().is_some() => format!("Release: {}", entry.label),
                _ if entry.makes => format!("Release to make {}", entry.outcome),
                "path" if selection.count() > 1 => format!("Release to copy the paths of {}", selection.subject()),
                "path" => format!("Release to copy the path of {}", selection.subject()),
                "reveal" => format!("Release to show {} in the file manager", selection.subject()),
                "shelf" => format!("Release to keep {} on the shelf", selection.subject()),
                "terminal" => {
                    let folder =
                        selection.folder().map(|folder| folder.to_string_lossy().into_owned()).unwrap_or_default();
                    format!("Release to open a terminal in {folder}")
                }
                _ => format!("Release: {}", entry.label),
            };
            let detail = if let Some(first) = entry.asks_first() {
                format!("{first}. Nothing is dropped. Esc for a normal drop.")
            } else if entry.makes {
                "Over a window, it is dropped there; otherwise it is saved beside the original. \
                 Esc for a normal drop."
                    .to_string()
            } else {
                format!("{}. Nothing is dropped. Esc for a normal drop.", entry.outcome)
            };
            (headline, detail)
        }
        Status::Unavailable(why) => (
            format!("{}: not available here", entry.label),
            format!("{why}. Releasing changes nothing and drops nothing. Esc for a normal drop."),
        ),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test setup and assertions should fail immediately on unexpected errors")]
mod tests {
    use super::*;

    #[test]
    fn browsing_stays_in_the_open_list_and_goes_around() {
        let mut reel = Reel::new(Selection::new(vec!["/p/photo.png".into()]), false).unwrap();
        assert!(!reel.visible());
        reel.jump(Family::Actions);
        assert!(reel.visible());
        let length = reel.list(Family::Actions).len();
        assert!(length > 1);
        // Back from the first row is the last one, of the same list.
        reel.step(-1);
        assert_eq!((reel.open, reel.index[Family::Actions.index()]), (Some(Family::Actions), length - 1));
        reel.step(1);
        assert_eq!((reel.open, reel.index[Family::Actions.index()]), (Some(Family::Actions), 0));
        for _ in 0..length {
            reel.step(1);
        }
        assert_eq!((reel.open, reel.index[Family::Actions.index()]), (Some(Family::Actions), 0));
        // Its key again steps on; another key opens that key's list.
        reel.jump(Family::Actions);
        assert_eq!(reel.index[Family::Actions.index()], 1);
        reel.jump(Family::Tools);
        assert_eq!(reel.open, Some(Family::Tools));
    }
}
