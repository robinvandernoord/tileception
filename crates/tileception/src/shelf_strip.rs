//! The shelf on screen (see `shelf.rs`): drawn above the windows at the
//! right edge, opened by the pointer, and the drag that takes an item's
//! files out of it.
//!
//! Pressing an item and moving starts a drag of Tileception's own, as
//! `file_delivery.rs` does for a result, but held by the real button: any
//! program that takes files can take the drop, which offers the files'
//! URIs and paths, to copy. The item stays on the shelf.

use std::{
    collections::{HashMap, HashSet},
    os::fd::OwnedFd,
    path::{Path, PathBuf},
    time::Duration,
};

use smithay::{
    backend::{input::ButtonState, renderer::gles::GlesRenderer},
    input::pointer::{ButtonEvent, CursorIcon, GrabStartData, MotionEvent},
    reexports::{
        calloop::{
            channel,
            timer::{TimeoutAction, Timer},
        },
        wayland_server::protocol::wl_data_device_manager::DndAction,
    },
    utils::{Logical, SERIAL_COUNTER},
    wayland::selection::data_device::{SourceMetadata, start_dnd},
};
use tileception_core::{Point, Rect};
use tileception_handoff::{DragKind, DragPreview};

use crate::{
    Tileception,
    drag::Card,
    file_actions::icon,
    file_jobs,
    render::OutputElement,
    shapes::Shape,
    shelf::{self, Hit, Items, Layout, ShelfCommand},
    theme::Colour,
    ui::{Align, Button, Look, Painter, PointerAction, PointerTarget, Style, glyph},
};

const BTN_LEFT: u32 = 0x110;
/// How long a program gets to answer before `shelf drop` lets go.
const ANSWER: Duration = Duration::from_millis(160);
/// The most a thumbnail or icon takes of a tile.
const PICTURE: f64 = 44.0;
/// What the shelf's drag offers.
const MIME_TYPES: [&str; 3] = ["text/uri-list", "text/plain;charset=utf-8", "text/plain"];

#[derive(Default)]
pub struct Shelf {
    items: Items,
    /// Opened by the pointer over its tab, folded again once it leaves.
    open: bool,
    /// An item pressed, and where: moved far enough, it is dragged out.
    press: Option<(u64, Point)>,
    /// The files the shelf's drag offers, until the program that took them
    /// is done reading.
    serving: Option<Vec<PathBuf>>,
    /// The item whose card follows the pointer.
    dragging: Option<u64>,
    /// Thumbnails and names, worked out in the background.
    cards: HashMap<u64, Card>,
    asked: HashSet<u64>,
    previews: Option<channel::Sender<(u64, DragPreview)>>,
}

fn exists(path: &Path) -> bool {
    path.exists()
}

impl Shelf {
    /// The shelf as the last session left it, without files that are gone.
    pub fn load() -> Shelf {
        let text = std::fs::read_to_string(shelf::saved_path()).unwrap_or_default();
        let mut items = Items::from_lists(shelf::decode(&text));
        items.prune(exists);
        Shelf { items, ..Shelf::default() }
    }

    fn save(&self) {
        let path = shelf::saved_path();
        let written = path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| {
            let fresh = path.with_extension("new");
            std::fs::write(&fresh, self.items.encode())?;
            std::fs::rename(&fresh, &path)
        });
        if let Err(error) = written {
            tracing::warn!("shelf: cannot save it in {}: {error}", path.display());
        }
    }

    /// Leaves out files that are gone, and saves when that changed.
    fn prune(&mut self) {
        if self.items.prune(exists) {
            self.forget_cards();
            self.save();
        }
    }

    fn forget_cards(&mut self) {
        let items = &self.items;
        self.cards.retain(|key, _| items.by_key(*key).is_some());
        self.asked.retain(|key| items.by_key(*key).is_some());
    }

    fn changed(&mut self) {
        self.forget_cards();
        if self.items.is_empty() {
            self.open = false;
            self.press = None;
        }
        self.save();
    }
}

/// What a press on the shelf is over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShelfAction {
    /// Its button that takes an item off the shelf.
    Remove(u64),
    Clear,
    /// An item, to drag out (see `shelf_button`).
    Item,
    /// The folded tab, or the strip between its items.
    Strip,
}

impl PointerAction for ShelfAction {
    fn activate(&self, state: &mut Tileception, _rect: Rect, _point: Point) {
        match *self {
            ShelfAction::Remove(key) => {
                let place = state.shelf.items.iter().position(|item| item.key == key);
                if let Some(place) = place {
                    state.shelf.items.remove(place);
                    state.shelf.changed();
                }
            }
            ShelfAction::Clear => {
                state.shelf.items.clear();
                state.shelf.changed();
            }
            ShelfAction::Item | ShelfAction::Strip => {}
        }
        state.schedule_render();
    }
}

impl Tileception {
    /// Puts files on the shelf as one item. Returns its key.
    pub(crate) fn shelf_add(&mut self, files: Vec<PathBuf>) -> Option<u64> {
        let key = self.shelf.items.add(files)?;
        self.shelf.changed();
        self.shelf_previews();
        self.schedule_render();
        Some(key)
    }

    /// Where the shelf is on the active screen; None while it is empty or
    /// cannot be used.
    fn shelf_layout(&self) -> Option<Layout> {
        if self.is_locked() || self.fullscreen.is_some() {
            return None;
        }
        Layout::new(self.output_rect(), self.shelf.items.len(), self.shelf.open)
    }

    /// Works out the cards of items that have none, in the background.
    fn shelf_previews(&mut self) {
        let wanted: Vec<(u64, Vec<String>)> = self
            .shelf
            .items
            .iter()
            .filter(|item| !self.shelf.cards.contains_key(&item.key) && !self.shelf.asked.contains(&item.key))
            .map(|item| (item.key, item.paths.iter().map(|path| crate::drag::file_uri(path)).collect()))
            .collect();
        if wanted.is_empty() {
            return;
        }
        let sender = match &self.shelf.previews {
            Some(sender) => sender.clone(),
            None => {
                let (sender, previews) = channel::channel::<(u64, DragPreview)>();
                let inserted = self.loop_handle.insert_source(previews, |event, _, state| {
                    let channel::Event::Msg((key, preview)) = event else { return };
                    if state.shelf.items.by_key(key).is_some() {
                        state.shelf.cards.insert(key, Card::new(preview));
                        state.schedule_render();
                    }
                });
                if let Err(error) = inserted {
                    tracing::warn!("shelf: cannot make thumbnails: {error}");
                    return;
                }
                self.shelf.previews = Some(sender.clone());
                sender
            }
        };
        self.shelf.asked.extend(wanted.iter().map(|(key, _)| *key));
        let spawned = std::thread::Builder::new().name("tileception-shelf-previews".into()).spawn(move || {
            for (key, uris) in wanted {
                let _ = sender.send((key, crate::drag::preview_of_uris(&uris)));
            }
        });
        if let Err(error) = spawned {
            tracing::warn!("shelf: cannot make thumbnails: {error}");
        }
    }

    /// Pointer motion: the strip opens over its tab and folds once the
    /// pointer leaves it, and a pressed item that moved is dragged out.
    /// True when the shelf has the pointer, which programs then do not see.
    pub(crate) fn shelf_motion(&mut self, point: Point) -> bool {
        if let Some((key, origin)) = self.shelf.press {
            if (point.x - origin.x).hypot(point.y - origin.y) < crate::input::DRAG_THRESHOLD {
                return true;
            }
            self.shelf.press = None;
            // Folded, so the windows it covered can take the drop.
            self.shelf.open = false;
            if let Err(error) = self.start_shelf_drag(key, (point.x, point.y).into(), BTN_LEFT) {
                tracing::warn!("shelf: cannot drag it out: {error}");
            }
            self.schedule_render();
            // The drag goes on along the usual path, over the windows.
            return false;
        }
        let pointer = self.seat.get_pointer().expect("seat has a pointer");
        let Some(layout) = self.shelf_layout().filter(|_| !pointer.is_grabbed()) else {
            if std::mem::take(&mut self.shelf.open) {
                self.schedule_render();
            }
            return false;
        };
        match (layout.open, layout.hit(point)) {
            (false, Some(_)) => {
                self.open_shelf();
                true
            }
            (false, None) => false,
            (true, _) if layout.left(point) => {
                self.shelf.open = false;
                self.schedule_render();
                false
            }
            (true, hit) => {
                // For the hover of its buttons.
                self.schedule_render();
                hit.is_some()
            }
        }
    }

    fn open_shelf(&mut self) {
        self.shelf.open = true;
        self.shelf.prune();
        self.shelf_previews();
        self.schedule_render();
    }

    /// The left button let go of with an item pressed but not moved:
    /// nothing is dragged. True when that was so.
    pub(crate) fn shelf_release(&mut self, button: u32) -> bool {
        button == BTN_LEFT && self.shelf.press.take().is_some()
    }

    /// A button pressed over the shelf. True when the shelf took it. Its
    /// buttons are pressed through `shell_pointer_target`; this takes the
    /// press on an item, and keeps presses on the rest from the windows
    /// under it.
    pub(crate) fn shelf_press(&mut self, button: u32, point: Point) -> bool {
        let Some(layout) = self.shelf_layout() else { return false };
        match layout.hit(point) {
            None => false,
            Some(Hit::Item(place)) if button == BTN_LEFT => {
                self.shelf.press = self.shelf.items.get(place).map(|item| (item.key, point));
                true
            }
            Some(Hit::Tab) => {
                // Without a pointer that hovers, such as on a touchscreen.
                self.open_shelf();
                true
            }
            Some(_) => true,
        }
    }

    pub(crate) fn shelf_pointer_target(&self, point: Point) -> Option<PointerTarget> {
        let layout = self.shelf_layout()?;
        let strip = || Some(PointerTarget::new(layout.panel, ShelfAction::Strip, CursorIcon::Default));
        match layout.hit(point)? {
            Hit::Remove(place) => {
                let key = self.shelf.items.get(place)?.key;
                Some(PointerTarget::button(layout.tiles.get(place)?.remove, ShelfAction::Remove(key)))
            }
            Hit::Clear => Some(PointerTarget::button(layout.clear?, ShelfAction::Clear)),
            Hit::Item(place) => {
                Some(PointerTarget::new(layout.tiles.get(place)?.rect, ShelfAction::Item, CursorIcon::Grab))
            }
            Hit::Tab | Hit::Panel => strip(),
        }
    }

    /// Starts the drag that offers an item's files, held by `button`.
    fn start_shelf_drag(
        &mut self,
        key: u64,
        location: smithay::utils::Point<f64, Logical>,
        button: u32,
    ) -> Result<(), String> {
        self.shelf.prune();
        let paths = self.shelf.items.by_key(key).map(|item| item.paths.clone()).ok_or("its files are gone")?;
        let pointer = self.seat.get_pointer().expect("seat has a pointer");
        if self.drag.is_some()
            || pointer.is_grabbed()
            || self.is_locked()
            || self.handoff.drags.carrying()
            || self.file_jobs.delivering()
        {
            return Err("another drag is under way".into());
        }
        // A drop of a file action's result that was never read is over.
        self.file_jobs.forget_served();
        self.shelf.serving = Some(paths);
        self.shelf.dragging = Some(key);
        let metadata =
            SourceMetadata { mime_types: MIME_TYPES.map(String::from).to_vec(), dnd_action: DndAction::Copy };
        let start = GrabStartData { focus: None, button, location };
        let (display, seat) = (self.display_handle.clone(), self.seat.clone());
        start_dnd(&display, &seat, self, SERIAL_COUNTER.next_serial(), Some(start), None, metadata);
        Ok(())
    }

    /// Whether Tileception's own drag is the shelf's.
    pub(crate) fn shelf_serving(&self) -> bool {
        self.shelf.serving.is_some() && !self.handoff.drags.carrying()
    }

    /// Another drag of Tileception's own starts: the shelf's is over.
    pub(crate) fn shelf_forget_drag(&mut self) {
        self.shelf.serving = None;
        self.shelf.dragging = None;
    }

    /// The shelf's drag was let go of; the program under it reads the
    /// files next, or `shelf_drag_cancelled` follows.
    pub(crate) fn shelf_dropped(&mut self) {
        self.shelf.dragging = None;
        self.schedule_render();
    }

    pub(crate) fn shelf_drag_cancelled(&mut self) {
        self.shelf_forget_drag();
        self.schedule_render();
    }

    /// The program the files were dropped on reads them.
    pub(crate) fn shelf_drag_send(&mut self, mime_type: &str, pipe: OwnedFd) {
        let Some(files) = &self.shelf.serving else { return };
        let bytes = if mime_type == "text/uri-list" {
            file_jobs::uri_list(files).into_bytes()
        } else {
            let paths: Vec<String> = files.iter().map(|path| path.to_string_lossy().into_owned()).collect();
            paths.join("\n").into_bytes()
        };
        file_jobs::serve(pipe, bytes);
    }

    /// The card of the shelf's item being dragged.
    pub(crate) fn shelf_drag_card(&self) -> Option<&Card> {
        self.shelf.dragging.and_then(|key| self.shelf.cards.get(&key))
    }

    /// `tileception msg shelf`.
    pub(crate) fn shelf_command(&mut self, command: ShelfCommand) -> Result<String, String> {
        let item_at = |state: &Tileception, number: usize| {
            let count = state.shelf.items.len();
            state.shelf.items.get(number - 1).cloned().ok_or_else(|| match count {
                0 => "the shelf is empty".to_string(),
                count => format!("the shelf has {count} item(s); {number} is not one of them"),
            })
        };
        match command {
            ShelfCommand::List => {
                self.shelf.prune();
                if self.shelf.items.is_empty() {
                    return Ok("the shelf is empty".into());
                }
                let lines: Vec<String> = self
                    .shelf
                    .items
                    .iter()
                    .enumerate()
                    .map(|(place, item)| {
                        let paths: Vec<String> = item.paths.iter().map(|path| path.display().to_string()).collect();
                        format!("{}\t{}\t{}", place + 1, item.label(), paths.join("\t"))
                    })
                    .collect();
                Ok(lines.join("\n"))
            }
            ShelfCommand::Add(files) => {
                if let Some(missing) = files.iter().find(|path| !path.is_absolute() || !exists(path)) {
                    return Err(format!("{} is not a file here (use full paths)", missing.display()));
                }
                self.shelf_add(files);
                Ok("kept on the shelf as item 1".into())
            }
            ShelfCommand::Remove(number) => {
                let item = item_at(self, number)?;
                self.shelf.items.remove(number - 1);
                self.shelf.changed();
                self.schedule_render();
                Ok(format!("took {} off the shelf", item.label()))
            }
            ShelfCommand::Clear => {
                self.shelf.items.clear();
                self.shelf.changed();
                self.schedule_render();
                Ok(String::new())
            }
            ShelfCommand::Drop(number, x_pos, y_pos) => {
                let item = item_at(self, number)?;
                self.shelf_drop_at(item.key, (x_pos, y_pos).into())?;
                Ok(format!("dropping {} at {x_pos},{y_pos}", item.label()))
            }
        }
    }

    /// Drags an item to a point and lets go there once the program under
    /// it had time to answer, as a pointer would.
    fn shelf_drop_at(&mut self, key: u64, location: smithay::utils::Point<f64, Logical>) -> Result<(), String> {
        let (surface, origin) =
            self.surface_under(location).ok_or_else(|| format!("no window at {},{}", location.x, location.y))?;
        self.start_shelf_drag(key, location, BTN_LEFT)?;
        let pointer = self.seat.get_pointer().expect("seat has a pointer");
        let time = self.input_time();
        pointer.motion(
            self,
            Some((surface, origin)),
            &MotionEvent { location, serial: SERIAL_COUNTER.next_serial(), time },
        );
        pointer.frame(self);
        let release = |state: &mut Tileception| {
            let pointer = state.seat.get_pointer().expect("seat has a pointer");
            let time = state.input_time();
            let state_of = ButtonState::Released;
            let event = ButtonEvent { button: BTN_LEFT, state: state_of, serial: SERIAL_COUNTER.next_serial(), time };
            pointer.button(state, &event);
            pointer.frame(state);
        };
        let answer = self.loop_handle.insert_source(Timer::from_duration(ANSWER), move |_, _, state| {
            release(state);
            TimeoutAction::Drop
        });
        if answer.is_err() {
            release(self);
        }
        Ok(())
    }

    /// The shelf: its tab, or the open strip with its items.
    pub fn shelf_elements(&self, renderer: &mut GlesRenderer) -> Vec<OutputElement> {
        let Some(layout) = self.shelf_layout() else { return Vec::new() };
        let pointer = Point::new(self.pointer.x, self.pointer.y);
        let hover = layout.hit(pointer);
        let mut painter = Painter::new(self, renderer);
        let theme = painter.theme();
        let frame = |radius: f32| Shape {
            border_width: 1.0,
            border: theme.border,
            glow_radius: 18.0,
            glow: Colour([0.0, 0.0, 0.0, 0.35]),
            ..Shape::filled(theme.surface_raised.alpha(0.96), radius)
        };
        if !layout.open {
            // Rounded on the side away from the edge, the rest off screen.
            let tab = layout.panel;
            let radius = theme.popup_radius;
            painter.shape(Rect::new(tab.x, tab.y, tab.w + f64::from(radius), tab.h), frame(radius));
            let lit = hover.is_some() || self.shelf.press.is_some();
            painter.glyph(icon::SHELF, Rect::new(tab.x + 5.0, tab.y + 9.0, 20.0, 20.0), 18, theme.accent);
            let count = self.shelf.items.len().to_string();
            let style = Style::new(theme.font_size * 0.8, if lit { theme.text } else { theme.muted }).bold();
            painter.text(&count, Rect::new(tab.x, tab.y + 32.0, tab.w, 20.0), style.align(Align::Centre));
            return painter.finish();
        }
        painter.shape(layout.panel, frame(theme.popup_radius));
        let name_style = Style::new(theme.font_size * 0.78, theme.text).align(Align::Centre);
        for (place, tile) in layout.tiles.iter().enumerate() {
            let Some(item) = self.shelf.items.get(place) else { continue };
            let over = matches!(hover, Some(Hit::Item(under) | Hit::Remove(under)) if under == place);
            if over {
                painter.fill(tile.rect, theme.text.alpha(0.06), 6.0);
            }
            let card = self.shelf.cards.get(&item.key);
            let picture = Rect::new(tile.rect.x + (tile.rect.w - PICTURE) / 2.0, tile.rect.y + 8.0, PICTURE, PICTURE);
            match card.and_then(|card| Some((card.thumbnail()?, card.preview.thumbnail.as_ref()?))) {
                Some((buffer, thumbnail)) => {
                    let pixels = (f64::from(thumbnail.width), f64::from(thumbnail.height));
                    painter.image_scaled(buffer, pixels, fit(pixels, picture));
                }
                None => {
                    let kind = card.map_or(DragKind::Files, |card| card.preview.kind);
                    let shape = match kind {
                        DragKind::Folder => glyph::FOLDER,
                        DragKind::Image => glyph::CAMERA,
                        _ => glyph::FILE,
                    };
                    painter.glyph(shape, picture.inset(8.0), 28, theme.accent);
                }
            }
            if item.paths.len() > 1 {
                let count = item.paths.len().to_string();
                let style = Style::new(theme.font_size * 0.72, theme.on_accent).bold();
                let width = (painter.measure(&count, 60.0, style).0 + 10.0).max(18.0);
                let badge = Rect::new(picture.right() - width / 2.0, picture.y - 4.0, width, 18.0);
                painter.shape(badge, Shape { radius: 9.0, fill: theme.accent_fill(), ..Default::default() });
                painter.text(&count, badge, style.align(Align::Centre));
            }
            let name = Rect::new(tile.rect.x + 4.0, picture.bottom() + 6.0, tile.rect.w - 8.0, 20.0);
            painter.text(&item.label(), name, name_style);
            let remove = Button::glyph(glyph::CLOSE, Look::Quiet).round();
            painter.button(tile.remove, remove, hover == Some(Hit::Remove(place)));
        }
        if let Some(clear) = layout.clear {
            painter.button(clear, Button::quiet("Clear all"), hover == Some(Hit::Clear));
        }
        painter.finish()
    }
}

/// The largest rect of a picture's proportions inside `area`, centred.
fn fit(pixels: (f64, f64), area: Rect) -> Rect {
    let scale = (area.w / pixels.0.max(1.0)).min(area.h / pixels.1.max(1.0));
    let (width, height) = (pixels.0 * scale, pixels.1 * scale);
    Rect::new(area.x + (area.w - width) / 2.0, area.y + (area.h - height) / 2.0, width, height)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_fit_their_place() {
        let area = Rect::new(10.0, 10.0, 44.0, 44.0);
        assert_eq!(fit((80.0, 40.0), area), Rect::new(10.0, 21.0, 44.0, 22.0));
        assert_eq!(fit((40.0, 80.0), area), Rect::new(21.0, 10.0, 22.0, 44.0));
    }
}
