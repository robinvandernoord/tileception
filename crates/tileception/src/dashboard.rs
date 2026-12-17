//! The dashboard: columns of cards and pictures beside the welcome screen,
//! shown while the desk is clear or empty and behind a peek. Tileception adds
//! a summary of the notifications; plugins with a `[dashboard]` block add
//! the items of their `tileception://dashboard` resource.
//!
//! A plugin's item is a card (drawn like the panel's), a picture it writes
//! in any format and language it likes, or a surface it draws itself over a
//! restricted Wayland connection (see `dashboard_surface.rs`).

use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    hash::{Hash, Hasher},
    io::Read,
    path::Path,
    sync::{Arc, Mutex},
};

use serde::{Deserialize, Serialize};
use smithay::{
    backend::{allocator::Fourcc, renderer::element::memory::MemoryRenderBuffer},
    utils::Transform,
};
use tileception_core::{Point, Rect};

use crate::{
    Tileception,
    panel::{CardLayout, block::Card},
    plugins::ActionKind,
    shapes::Shape,
    theme::Colour,
    ui::{Align, Button, Look, Painter, Style, glyph},
};

/// The most pictures and surfaces, together, one plugin puts on the
/// dashboard. Each can hold tens of megabytes: a picture decodes up to
/// [`PICTURE_SIDE`] square and is read again on every update, and a surface
/// keeps several such buffers in shared memory, whose per-plugin limits in
/// `dashboard_shm` are sized from this number.
pub const PLUGIN_FRAMES: usize = 6;
/// The most cards one plugin puts on the dashboard. Cards are only text and
/// buttons, but each is laid out on every frame the dashboard shows, so a
/// plugin listing thousands could stall the desktop; far more than fit.
pub const PLUGIN_CARDS: usize = 64;
/// Space around and between the columns.
const MARGIN: f64 = 24.0;
/// The widest an item gets unless it is made wider.
const COLUMN: f64 = 340.0;
/// The grid items snap to, and grow and shrink by: an item `n` cells wide
/// is `n` cells less one gap, so 8 cells make [`COLUMN`].
const CELL: f64 = 44.0;
/// The fewest cells an item takes across, and down.
const MIN_COLUMNS: u32 = 5;
const MIN_ROWS: u32 = 2;
/// The notifications item's height: two cells.
const NOTIFICATIONS: f64 = 2.0 * CELL - GAP;
/// A picture's or surface's title strip.
const TITLE: f64 = 28.0;
/// The largest picture file read, and the largest side decoded.
const PICTURE_BYTES: u64 = 8 * 1024 * 1024;
const PICTURE_SIDE: u32 = 4096;
/// The largest side a card's image is kept at, after decoding: cards show
/// it small, so a large picture need not stay large in memory.
pub(crate) const CARD_PICTURE_SIDE: u32 = 128;
/// Cards' images in the pictures' cache, by this owner and their source.
const CARD_PICTURES: &str = "\0card";

/// A plugin's `tileception://dashboard` resource.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Items {
    pub items: Vec<Item>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Item {
    /// The panel's card.
    Card(Box<Card>),
    /// A PNG, JPEG, WebP or SVG from a file or a `data:` URI.
    Image(Picture),
    /// A Wayland surface the plugin draws itself.
    Surface(Surface),
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Picture {
    /// `id`.
    #[serde(rename = "id")]
    pub key: String,
    pub title: String,
    pub size: Size,
    /// An absolute path, or a `data:image/...;base64,` URI.
    pub src: String,
    /// What clicking it does.
    pub action: Option<ActionKind>,
    /// Which picture `src` names, worked out once when the resource is
    /// read, so the source itself need not be copied or hashed each frame.
    #[serde(skip)]
    pub digest: u64,
}

impl Picture {
    /// Notes which picture this is and keeps a copy of it without its
    /// source, which may be a large `data:` URI, for laying out.
    pub fn seal(&mut self) {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        self.src.hash(&mut hasher);
        self.digest = hasher.finish();
    }

    fn light(&self) -> Picture {
        Picture {
            key: self.key.clone(),
            title: self.title.clone(),
            size: self.size,
            src: String::new(),
            action: self.action.clone(),
            digest: self.digest,
        }
    }
}

/// The item keys given out so far. Items with the same id get the first
/// key free with `+` added; a plugin may offer many, so a key is found
/// without searching every one before it.
#[derive(Default)]
struct KeyRing {
    taken: HashSet<String>,
    /// How many `+` each id's next free key has at least.
    pluses: HashMap<String, usize>,
}

impl KeyRing {
    /// The first key from `item`'s that is not taken, which it does not take.
    fn free(&mut self, item: String) -> String {
        let pluses = self.pluses.entry(item.clone()).or_default();
        let mut key = item;
        key.extend(std::iter::repeat_n('+', *pluses));
        while self.taken.contains(&key) {
            key.push('+');
            *pluses += 1;
        }
        key
    }

    fn take(&mut self, key: &str) {
        self.taken.insert(key.to_owned());
    }
}

impl Items {
    /// Reads a plugin's resource item by item: one that does not parse is
    /// left out, with why, instead of taking the plugin's others with it.
    /// Only a resource that is not a list of items at all is an error.
    pub fn read(value: serde_json::Value) -> Result<(Items, Vec<String>), serde_json::Error> {
        #[derive(Default, Deserialize)]
        #[serde(default)]
        struct Listed {
            items: Vec<serde_json::Value>,
        }
        let listed: Listed = serde_json::from_value(value)?;
        let mut skipped = Vec::new();
        let items = listed
            .items
            .into_iter()
            .enumerate()
            .filter_map(|(index, item)| {
                serde_json::from_value::<Item>(item)
                    .inspect_err(|error| skipped.push(format!("item {}: {error}", index + 1)))
                    .ok()
            })
            .collect();
        Ok((Items { items }, skipped))
    }

    /// Keeps the first [`PLUGIN_CARDS`] cards and the first
    /// [`PLUGIN_FRAMES`] pictures and surfaces.
    pub fn limit(&mut self) {
        let (mut cards, mut frames) = (0, 0);
        self.items.retain(|item| {
            if matches!(item, Item::Card(_)) {
                cards += 1;
                return cards <= PLUGIN_CARDS;
            }
            frames += 1;
            frames <= PLUGIN_FRAMES
        });
    }

    /// Seals every picture; see [`Picture::seal`].
    pub fn seal(&mut self) {
        for item in &mut self.items {
            if let Item::Image(picture) = item {
                picture.seal();
            }
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Surface {
    /// `id`.
    #[serde(rename = "id")]
    pub key: String,
    pub title: String,
    pub size: Size,
}

/// How tall an item is; every item is as wide as its column.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Size {
    #[default]
    Small,
    Medium,
    Large,
}

impl Size {
    /// How many cells of the grid it takes down.
    pub fn rows(self) -> u32 {
        match self {
            Size::Small => 3,
            Size::Medium => 6,
            Size::Large => 9,
        }
    }

    pub fn height(self) -> f64 {
        span(self.rows())
    }
}

/// How far `cells` cells of the grid reach, without the gap after them.
pub(crate) fn span(cells: u32) -> f64 {
    f64::from(cells) * CELL - GAP
}

/// This length rounded up to whole cells of the grid, as [`span`] counts
/// them: what the welcome screen's panel takes, so it lines up with the
/// items around it.
pub(crate) fn whole_cells(length: f64) -> f64 {
    span(((length + GAP) / CELL - 1e-9).ceil().max(1.0) as u32)
}

/// The cells nearest to this length, as [`span`] counts them.
fn cells_near(length: f64) -> u32 {
    ((length + GAP) / CELL).round().max(1.0) as u32
}

/// The size between `now` and `wanted`, both included, that `fits` and is
/// nearest to `wanted`, so a pointer that leaps past where an item can grow
/// still grows it as far as it can go. On a tie, the one nearest in width.
fn nearest_fitting(now: Cells, wanted: Cells, fits: impl Fn(Cells) -> bool) -> Option<Cells> {
    let between = |start: u32, target: u32| {
        let (low, high) = (start.min(target), start.max(target));
        (low..=high).map(move |cells| (cells.abs_diff(target), cells))
    };
    let rows: Vec<(u32, Option<u32>)> = match (now.rows, wanted.rows) {
        (Some(now_rows), Some(wanted_rows)) => {
            between(now_rows, wanted_rows).map(|(off, rows)| (off, Some(rows))).collect()
        }
        (_, wanted_rows) => vec![(0, wanted_rows)],
    };
    between(now.columns, wanted.columns)
        .flat_map(|(columns_off, columns)| {
            rows.iter().map(move |&(rows_off, rows)| ((columns_off + rows_off, columns_off), Cells { columns, rows }))
        })
        .filter(|(_, cells)| fits(*cells))
        .min_by_key(|(off, _)| *off)
        .map(|(_, cells)| cells)
}

/// The most cells that fit in this length.
fn cells_within(length: f64) -> u32 {
    ((length + GAP) / CELL).floor().max(0.0) as u32
}

/// A decoded picture and its size in pixels.
pub(crate) type Decoded = (MemoryRenderBuffer, (f64, f64));
/// Premultiplied RGBA pixels, their width and height.
type Pixels = (Vec<u8>, u32, u32);
/// A picture by plugin and digest of its source.
type PictureKey = (String, u64);
/// What the decoding threads finished: `None` for a picture that failed.
type Finished = Arc<Mutex<Vec<(PictureKey, Option<Pixels>)>>>;

/// A picture being read and decoded on its own thread, or done.
enum Loading {
    Busy,
    Ready(Decoded),
    Failed,
}

/// The keys of Tileception's own items. A plugin's are `plugin/id`.
const NOTIFICATIONS_KEY: &str = "notifications";
const MEDIA_KEY: &str = "media";

/// The title of one of Tileception's own items in the list of what can be
/// added, or the key itself for a plugin's item that is not offered now.
fn title_of(key: &str) -> String {
    match key {
        NOTIFICATIONS_KEY => "Notifications".to_string(),
        MEDIA_KEY => "Now playing".to_string(),
        _ => key.to_string(),
    }
}

/// The file in the state directory with where the user put the items, by
/// key: `notifications`, `media` or `plugin/id`.
const LAYOUT: &str = "dashboard-layout.toml";
/// Space between items.
const GAP: f64 = MARGIN / 2.0;
/// The round buttons on an item's corners that remove it and resize it.
const REMOVE: f64 = 24.0;
/// The button in the welcome screen's footer that opens what can be added
/// to the dashboard, and the width of that list.
const ADD: f64 = 32.0;
const OFFER_LIST: f64 = 320.0;
/// A row of that list.
const OFFER_ROW: f64 = 44.0;

/// Pictures by plugin and source. They are read and decoded off the
/// compositor's thread, which a large or complex picture would hold up.
/// Also where the user put the items, and a drag under way.
#[derive(Default)]
pub struct Dashboard {
    /// Items by key, as last put; others go in the first free place.
    spots: BTreeMap<String, Spot>,
    /// Items the user removed, by key. They keep their spot for when they
    /// come back.
    hidden: BTreeSet<String>,
    /// Items made larger or smaller, by key; others keep their own size.
    sizes: BTreeMap<String, Cells>,
    drag: Option<Drag>,
    /// Whether the list of what can be added is open.
    adding: bool,
    pictures: RefCell<HashMap<PictureKey, Loading>>,
    /// Decoded on their threads, waiting to become buffers here.
    decoded: Finished,
    /// Rung by a thread that finished, for a frame that shows it.
    ping: Option<smithay::reexports::calloop::ping::Ping>,
}

impl Dashboard {
    /// With the places saved last time.
    pub fn load() -> Self {
        let stored = crate::panel::order::read_state(LAYOUT)
            .and_then(|text| toml::from_str::<Stored>(&text).ok())
            .unwrap_or_default();
        Dashboard { spots: stored.spots, hidden: stored.hidden, sizes: stored.sizes, ..Default::default() }
    }

    fn save(&self) {
        let stored = Stored { hidden: self.hidden.clone(), spots: self.spots.clone(), sizes: self.sizes.clone() };
        match toml::to_string(&stored) {
            Ok(text) => crate::panel::order::write_state(LAYOUT, &text),
            Err(error) => tracing::warn!("could not save {LAYOUT}: {error}"),
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Stored {
    /// Before `spots`: TOML puts plain values ahead of tables.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    hidden: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    spots: BTreeMap<String, Spot>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    sizes: BTreeMap<String, Cells>,
}

/// The size the user gave an item, in cells of the grid. A card's height
/// follows from its width, so it has only `columns`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Cells {
    columns: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rows: Option<u32>,
}

/// Where the user put an item: its distance from the nearest corner of the
/// dashboard's room, so it keeps its place on a screen of another size.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub(crate) struct Spot {
    /// From the left edge, or the right with `right`.
    #[serde(rename = "x")]
    across: f64,
    /// From the top edge, or the bottom with `bottom`.
    #[serde(rename = "y")]
    down: f64,
    #[serde(default)]
    right: bool,
    #[serde(default)]
    bottom: bool,
}

impl Spot {
    fn from_rect(rect: Rect, bounds: Rect) -> Spot {
        let (centre, middle) = (rect.center(), bounds.center());
        let (right, bottom) = (centre.x > middle.x, centre.y > middle.y);
        Spot {
            across: if right { bounds.right() - rect.right() } else { rect.x - bounds.x },
            down: if bottom { bounds.bottom() - rect.bottom() } else { rect.y - bounds.y },
            right,
            bottom,
        }
    }

    fn rect(self, bounds: Rect, width: f64, height: f64) -> Rect {
        Rect::new(
            if self.right { bounds.right() - self.across - width } else { bounds.x + self.across },
            if self.bottom { bounds.bottom() - self.down - height } else { bounds.y + self.down },
            width,
            height,
        )
    }
}

/// An item held with the pointer: dragged elsewhere once the pointer goes
/// further than the threshold, else a click when let go.
struct Drag {
    key: String,
    origin: Point,
    /// Where it was held, from the item's top left; for a resize, from
    /// its bottom right.
    grab: Point,
    /// Held by the button on its bottom right corner, to resize it.
    resize: bool,
    dragging: bool,
    /// What letting go without dragging does.
    click: Option<Click>,
}

/// One item on the dashboard and where it goes.
pub(crate) struct Slot {
    /// `notifications`, `media` or `plugin/id`.
    pub key: String,
    pub rect: Rect,
    pub what: Shown,
}

impl Shown {
    /// Its height at this width, made `rows` cells tall where it can be.
    fn height(&self, width: f64, rows: Option<u32>) -> f64 {
        let rows = |size: Size| span(rows.unwrap_or_else(|| size.rows()).max(MIN_ROWS));
        match self {
            Shown::Notifications { .. } => NOTIFICATIONS,
            Shown::Media { .. } => crate::controls::media_card_layout(0.0, 0.0, width).rect.h,
            Shown::Card { card, .. } => crate::panel::card_layout(card, 0.0, 0.0, width).rect.h,
            Shown::Picture { picture, .. } => rows(picture.size),
            Shown::Surface { surface, .. } => rows(surface.size),
        }
    }

    /// Whether its height can be changed: a picture's or surface's, not
    /// what Tileception lays out to fit its text.
    fn tall(&self) -> bool {
        matches!(self, Shown::Picture { .. } | Shown::Surface { .. })
    }

    /// Whether it goes under the panel, as wide as it, until the user puts
    /// it elsewhere: what is playing and the plugins' cards for the
    /// launcher, which sat there before the welcome screen had a dashboard.
    fn under_panel(&self) -> bool {
        matches!(self, Shown::Media { .. } | Shown::Card { launcher: true, .. })
    }
}

pub(crate) enum Shown {
    /// How many notifications there are, and the newest one's summary.
    Notifications {
        count: usize,
        latest: String,
    },
    /// What is playing, with its buttons.
    Media {
        card: crate::controls::MediaCard,
    },
    Card {
        plugin: String,
        card: Box<Card>,
        laid: CardLayout,
        /// One of the plugin's cards for the launcher, not a dashboard item.
        launcher: bool,
    },
    Picture {
        plugin: String,
        picture: Picture,
    },
    Surface {
        plugin: String,
        surface: Surface,
    },
}

/// What a click on the dashboard does.
#[derive(Clone, PartialEq)]
pub(crate) enum Click {
    Notifications,
    Plugin(String, ActionKind),
    /// The button that removes the item with this key.
    Remove(String),
    /// The button that opens or closes the list of what can be added.
    Add,
    /// Brings back the removed item with this key.
    Restore(String),
    /// Switches on a plugin's dashboard items, and with `true` the plugin
    /// itself, in config.toml.
    SwitchOn(String, bool),
}

/// Something the list of the "+" button offers to put on the dashboard.
pub(crate) struct Offer {
    title: String,
    detail: &'static str,
    click: Click,
}

/// The "+" button and, while it is open, its list with a rectangle for
/// each row.
pub(crate) struct Adding {
    pub button: Rect,
    pub list: Option<Rect>,
    rows: Vec<(Rect, Offer)>,
}

impl Adding {
    /// The button or row here, as a pointer target.
    pub(crate) fn target_at(&self, point: Point) -> Option<(Rect, Click)> {
        if self.button.contains(point) {
            return Some((self.button, Click::Add));
        }
        self.rows.iter().find(|(rect, _)| rect.contains(point)).map(|(rect, offer)| (*rect, offer.click.clone()))
    }

    pub(crate) fn covers(&self, point: Point) -> bool {
        self.button.contains(point) || self.list.is_some_and(|list| list.contains(point))
    }
}

/// Where the "+" goes in the welcome screen's footer: left of the
/// settings button (see `launcher_settings_button`).
pub(crate) fn add_button(footer: Rect) -> Rect {
    Rect::new(footer.right() - 80.0, footer.y + (footer.h - ADD) / 2.0, ADD, ADD)
}

/// The button that removes an item: round, on its top right corner.
pub(crate) fn remove_button(rect: Rect) -> Rect {
    Rect::new(rect.right() - REMOVE * 0.75, rect.y - REMOVE * 0.25, REMOVE, REMOVE)
}

/// The button held to resize an item: round, on its bottom right corner.
pub(crate) fn resize_button(rect: Rect) -> Rect {
    Rect::new(rect.right() - REMOVE * 0.75, rect.bottom() - REMOVE * 0.75, REMOVE, REMOVE)
}

/// The dashboard's room around the welcome screen: the screen within a
/// margin, less the clock and the panel under it. The grid starts at the
/// panel's top left corner, so the items beside, above and below the panel
/// line up with it.
pub(crate) struct Room {
    bounds: Rect,
    /// Where the grid's lines cross: the panel's top left corner.
    origin: Point,
    /// Where no item goes: the clock and the panel in whole cells, a gap
    /// around them.
    blocked: Rect,
    /// Where a fresh dashboard fills, in turn: left and right of the
    /// panel, then above the clock, then below the panel.
    zones: [Rect; 4],
    /// The width an item gets unless it was resized: whole cells.
    width: f64,
}

/// An item to place: where the user put it, if anywhere, its size, and
/// whether its first place is under the panel instead of beside it.
#[derive(Debug, Clone, Copy)]
struct Want {
    spot: Option<Spot>,
    width: f64,
    height: f64,
    under: bool,
}

#[cfg(test)]
impl Want {
    fn new(spot: Option<Spot>, width: f64, height: f64) -> Want {
        Want { spot, width, height, under: false }
    }
}

impl Room {
    /// Around the welcome screen's `panel`, whose clock begins at
    /// `clock_top` above it. None when there is no room for an item beside
    /// it.
    pub(crate) fn beside(area: Rect, panel: Rect, clock_top: f64) -> Option<Room> {
        let bounds = area.inset(MARGIN);
        let origin = Point::new(panel.x, panel.y);
        let clock_rows = ((panel.y - clock_top) / CELL - 1e-9).ceil().max(0.0);
        let top = panel.y - clock_rows * CELL;
        let blocked = Rect::new(panel.x - GAP, top - GAP, panel.w + 2.0 * GAP, panel.bottom() - top + 2.0 * GAP);
        let left = Rect::new(bounds.x, bounds.y, (blocked.x - bounds.x).max(0.0), bounds.h);
        let right = Rect::new(blocked.right(), bounds.y, (bounds.right() - blocked.right()).max(0.0), bounds.h);
        let above = Rect::new(blocked.x, bounds.y, blocked.w, (blocked.y - bounds.y).max(0.0));
        let below = Rect::new(blocked.x, blocked.bottom(), blocked.w, (bounds.bottom() - blocked.bottom()).max(0.0));
        let columns = cells_within(left.w.min(right.w).min(COLUMN));
        (columns >= MIN_COLUMNS).then_some(Room {
            bounds,
            origin,
            blocked,
            zones: [left, right, above, below],
            width: span(columns),
        })
    }

    /// Whether a rectangle lies in the room, clear of the clock and panel
    /// and a gap away from the others.
    fn free(&self, rect: &Rect, others: &[Rect]) -> bool {
        let spaced =
            Rect::new(rect.x - GAP + 0.5, rect.y - GAP + 0.5, rect.w + 2.0 * GAP - 1.0, rect.h + 2.0 * GAP - 1.0);
        self.bounds.contains_rect(rect) && !self.blocks(rect) && others.iter().all(|other| !spaced.intersects(other))
    }

    fn blocks(&self, rect: &Rect) -> bool {
        rect.intersects(&self.blocked.inset(0.5))
    }

    /// The rectangle moved into the room, and out from over the clock and
    /// panel to the nearest side, if it fits there: left, right, above or
    /// below.
    fn clamp(&self, rect: Rect) -> Option<Rect> {
        let bounds = self.bounds;
        if rect.w > bounds.w + 1e-9 || rect.h > bounds.h + 1e-9 {
            return None;
        }
        let inside = Rect::new(
            rect.x.clamp(bounds.x, bounds.right() - rect.w),
            rect.y.clamp(bounds.y, bounds.bottom() - rect.h),
            rect.w,
            rect.h,
        );
        if !self.blocks(&inside) {
            return Some(inside);
        }
        let blocked = self.blocked;
        [
            Rect::new(blocked.x - rect.w, inside.y, rect.w, rect.h),
            Rect::new(blocked.right(), inside.y, rect.w, rect.h),
            Rect::new(inside.x, blocked.y - rect.h, rect.w, rect.h),
            Rect::new(inside.x, blocked.bottom(), rect.w, rect.h),
        ]
        .into_iter()
        .filter(|moved| bounds.contains_rect(moved) && !self.blocks(moved))
        .min_by(|one, other| distance(one, &inside).total_cmp(&distance(other, &inside)))
    }

    /// The left edges of the grid's columns where something this wide
    /// fits within `zone`, and the top edges of its rows for this height.
    fn grid(&self, zone: Rect, width: f64, height: f64) -> (Vec<f64>, Vec<f64>) {
        let steps = |origin: f64, start: f64, end: f64, length: f64| {
            let first = ((start - origin) / CELL - 1e-9).ceil() as i32;
            (first..)
                .map(move |index| origin + f64::from(index) * CELL)
                .take_while(move |edge| edge + length <= end + 1e-9)
                .collect::<Vec<f64>>()
        };
        (steps(self.origin.x, zone.x, zone.right(), width), steps(self.origin.y, zone.y, zone.bottom(), height))
    }

    /// The width of the panel, which what goes under it takes.
    fn panel_width(&self) -> f64 {
        self.blocked.w - 2.0 * GAP
    }

    /// The first free place on the grid for an item this large, as a fresh
    /// dashboard fills: down beside the panel on the left, then on the
    /// right, each column nearer the panel first, then above the clock,
    /// then below the panel. With `under`, below the panel comes first:
    /// for what sat under the panel before there was a dashboard.
    fn first_free(&self, width: f64, height: f64, under: bool, others: &[Rect]) -> Option<Rect> {
        let order: [usize; 4] = if under { [3, 0, 1, 2] } else { [0, 1, 2, 3] };
        for index in order {
            let zone = &self.zones[index];
            let (mut across, down) = self.grid(*zone, width, height);
            let near = match index {
                0 => zone.right() - width,
                1 => zone.x,
                _ => zone.center().x - width / 2.0,
            };
            across.sort_by(|one, other| (one - near).abs().total_cmp(&(other - near).abs()));
            for left in &across {
                for top in &down {
                    let rect = Rect::new(*left, *top, width, height);
                    if self.free(&rect, others) {
                        return Some(rect);
                    }
                }
            }
        }
        None
    }

    /// The place on the grid nearest to this rectangle, within the room.
    /// A spot saved on a grid that started elsewhere, or measured from the
    /// room's far side, lands between its lines.
    fn snap(&self, rect: Rect) -> Option<Rect> {
        let (across, down) = self.grid(self.bounds, rect.w, rect.h);
        let nearest = |edges: Vec<f64>, wanted: f64| {
            edges.into_iter().min_by(|one, other| (one - wanted).abs().total_cmp(&(other - wanted).abs()))
        };
        Some(Rect::new(nearest(across, rect.x)?, nearest(down, rect.y)?, rect.w, rect.h))
    }

    /// The free place on the grid nearest to where an item is wanted.
    fn nearest_free(&self, wanted: Rect, others: &[Rect]) -> Option<Rect> {
        let (across, down) = self.grid(self.bounds, wanted.w, wanted.h);
        let mut best: Option<(f64, Rect)> = None;
        for top in &down {
            for left in &across {
                let rect = Rect::new(*left, *top, wanted.w, wanted.h);
                let away = distance(&rect, &wanted);
                if best.is_none_or(|(closest, _)| away < closest) && self.free(&rect, others) {
                    best = Some((away, rect));
                }
            }
        }
        best.map(|(_, rect)| rect)
    }

    /// Where each item, by its spot and size, goes: where the user put it
    /// if that is still free, else in the first free place; `None` for
    /// one that does not fit.
    fn arrange(&self, items: &[Want]) -> Vec<Option<Rect>> {
        let mut placed: Vec<Rect> = Vec::new();
        let mut rects = vec![None; items.len()];
        for (index, want) in items.iter().enumerate() {
            let Some(spot) = want.spot else { continue };
            if let Some(rect) =
                self.clamp(spot.rect(self.bounds, want.width, want.height)).and_then(|rect| self.snap(rect))
                && self.free(&rect, &placed)
            {
                placed.push(rect);
                rects[index] = Some(rect);
            }
        }
        for (index, want) in items.iter().enumerate() {
            if rects[index].is_none()
                && let Some(rect) = self.first_free(want.width, want.height, want.under, &placed)
            {
                placed.push(rect);
                rects[index] = Some(rect);
            }
        }
        rects
    }
}

/// How far apart two rectangles' top left corners are.
fn distance(one: &Rect, other: &Rect) -> f64 {
    (one.x - other.x).hypot(one.y - other.y)
}

impl Tileception {
    /// Whether the dashboard shows: with the welcome screen, or behind a peek.
    pub(crate) fn dashboard_shown(&self) -> bool {
        (self.launcher.open && self.launcher.home) || self.desk.peeking
    }

    /// Makes sure a decoded picture asks for a frame that shows it: the
    /// dashboard's, and cards' in the panel and under the launcher.
    pub(crate) fn picture_ping(&mut self) {
        if self.dashboard.ping.is_some() {
            return;
        }
        match smithay::reexports::calloop::ping::make_ping() {
            Ok((ping, source)) => {
                let inserted = self.loop_handle.insert_source(source, |_, _, state| state.schedule_render());
                match inserted {
                    Ok(_) => self.dashboard.ping = Some(ping),
                    Err(error) => tracing::warn!("dashboard pictures: {error}"),
                }
            }
            Err(error) => tracing::warn!("dashboard pictures: {error}"),
        }
    }

    /// A plugin's items were read again, or all plugins' (`None`). Its
    /// pictures from files are read anew; a `data:` URI names its picture
    /// by its content, so one that stays the same is kept.
    pub(crate) fn dashboard_changed(&mut self, plugin: Option<&str>) {
        self.picture_ping();
        let offered = self.plugins.as_ref().map(crate::plugins::Host::dashboard_items).unwrap_or_default();
        let keep: std::collections::HashSet<(String, u64)> = offered
            .iter()
            .filter_map(|(owner, item)| match item {
                Item::Image(picture) if plugin.is_some_and(|plugin| plugin != *owner) => {
                    Some((owner.to_string(), picture.digest))
                }
                Item::Image(picture) if plugin.is_some() && picture.src.starts_with("data:") => {
                    Some((owner.to_string(), picture.digest))
                }
                _ => None,
            })
            .collect();
        self.dashboard.pictures.borrow_mut().retain(|key, _| key.0 == CARD_PICTURES || keep.contains(key));
        if self.dashboard_shown() {
            self.schedule_render();
        }
    }

    /// The dashboard's room around the welcome screen's clock and panel.
    /// Across the whole screen: the welcome screen and the peek both
    /// centre on it, also on a split screen, and the peek keeps the room
    /// the welcome screen leaves, so items stay put between the two.
    pub(crate) fn dashboard_room(&self) -> Option<Room> {
        let panel = self.home_panel();
        Room::beside(self.screen_room(), panel, self.home_clock_top().min(panel.y))
    }

    /// The items and where they go around the welcome screen's clock and
    /// panel, with one being dragged at the free place nearest the pointer.
    pub(crate) fn dashboard_slots(&self) -> Vec<Slot> {
        let Some(room) = self.dashboard_room() else { return Vec::new() };
        let (keys, shown) = self.dashboard_items(room.width);
        let rects = self.dashboard_rects(&room, &keys, &shown);
        keys.into_iter()
            .zip(shown)
            .zip(rects)
            .filter_map(|((key, mut what), rect)| {
                let rect = rect?;
                match &mut what {
                    Shown::Card { card, laid, .. } => *laid = crate::panel::card_layout(card, rect.x, rect.y, rect.w),
                    Shown::Media { card } => *card = crate::controls::media_card_layout(rect.x, rect.y, rect.w),
                    _ => {}
                }
                Some(Slot { key, rect, what })
            })
            .collect()
    }

    /// Where the items go, by index: see [`Room::arrange`]. The one being
    /// dragged goes to the free place on the grid nearest the pointer.
    fn dashboard_rects(&self, room: &Room, keys: &[String], shown: &[Shown]) -> Vec<Option<Rect>> {
        let items: Vec<Want> = keys
            .iter()
            .zip(shown)
            .map(|(key, what)| {
                let (width, height) = self.dashboard_size(room, key, what);
                Want { spot: self.dashboard.spots.get(key).copied(), width, height, under: what.under_panel() }
            })
            .collect();
        let Some((drag, index)) = self
            .dashboard
            .drag
            .as_ref()
            .filter(|drag| drag.dragging && !drag.resize)
            .and_then(|drag| Some((drag, keys.iter().position(|key| *key == drag.key)?)))
        else {
            return room.arrange(&items);
        };
        let mut rest = items.clone();
        let Want { spot, width, height, .. } = rest.remove(index);
        let mut rects = room.arrange(&rest);
        let others: Vec<Rect> = rects.iter().flatten().copied().collect();
        let wanted = Rect::new(self.pointer.x - drag.grab.x, self.pointer.y - drag.grab.y, width, height);
        let rect =
            room.nearest_free(wanted, &others).or_else(|| spot.map(|spot| spot.rect(room.bounds, width, height)));
        rects.insert(index, rect);
        rects
    }

    /// An item's width and height: the size the user gave it, in cells,
    /// or its own, never wider or taller than the room. What goes under
    /// the panel is as wide as the panel unless resized.
    fn dashboard_size(&self, room: &Room, key: &str, what: &Shown) -> (f64, f64) {
        let given = self.dashboard.sizes.get(key);
        let own = if what.under_panel() { room.panel_width() } else { room.width };
        let width = given.map_or(own, |cells| span(cells.columns.max(MIN_COLUMNS))).min(room.bounds.w);
        let rows = given.and_then(|cells| cells.rows).filter(|_| what.tall());
        (width, what.height(width, rows).min(room.bounds.h))
    }

    /// Resizes the held item so its bottom right corner is as near the
    /// pointer as the grid and the room allow, its top left staying put.
    /// When the size wanted does not fit, it takes the nearest one between
    /// that and its size now that does: see [`nearest_fitting`].
    fn dashboard_resize_to(&mut self, point: Point) {
        let Some(drag) = self.dashboard.drag.as_ref().filter(|drag| drag.resize) else { return };
        let key = drag.key.clone();
        let corner = Point::new(point.x - drag.grab.x, point.y - drag.grab.y);
        let Some(room) = self.dashboard_room() else { return };
        let slots = self.dashboard_slots();
        let Some(slot) = slots.iter().find(|slot| slot.key == key) else { return };
        let others: Vec<Rect> = slots.iter().filter(|slot| slot.key != key).map(|slot| slot.rect).collect();
        let now = Cells { columns: cells_near(slot.rect.w), rows: slot.what.tall().then(|| cells_near(slot.rect.h)) };
        let wanted = Cells {
            columns: cells_near(corner.x - slot.rect.x).max(MIN_COLUMNS),
            rows: slot.what.tall().then(|| cells_near(corner.y - slot.rect.y).max(MIN_ROWS)),
        };
        let rect_for = |cells: Cells| {
            let width = span(cells.columns);
            Rect::new(slot.rect.x, slot.rect.y, width, slot.what.height(width, cells.rows))
        };
        let Some(cells) = nearest_fitting(now, wanted, |cells| room.free(&rect_for(cells), &others)) else { return };
        let rect = rect_for(cells);
        if cells == now {
            return;
        }
        self.dashboard.sizes.insert(key.clone(), cells);
        self.dashboard.spots.insert(key, Spot::from_rect(rect, room.bounds));
        self.schedule_render();
    }

    /// Every item offered now, removed or not: its key, its title in the
    /// list of what can be added, and what it shows. The notifications come
    /// first; what is playing and the plugins' items follow in the order
    /// their chips have in the bar, as the user dragged them, with what is
    /// playing first until then. A plugin's cards for the launcher come
    /// after its items.
    fn dashboard_offered_items(&self, width: f64) -> Vec<(String, String, Shown)> {
        let mut offered = self.dashboard_offered_unordered(width);
        let owners: Vec<String> = offered.iter().map(|(key, _, _)| owner_of(key)).collect();
        let mut unique: Vec<&str> = Vec::new();
        for owner in &owners {
            if !unique.contains(&owner.as_str()) {
                unique.push(owner);
            }
        }
        let saved = self.panel.chip_order.as_deref().unwrap_or_default();
        let arranged = crate::panel::order::arrange(&unique, saved);
        let place = |owner: &str| match owner {
            NOTIFICATIONS_KEY => 0,
            _ => 1 + arranged.iter().position(|known| *known == owner).unwrap_or(usize::MAX - 1),
        };
        let mut placed: Vec<(usize, (String, String, Shown))> =
            owners.iter().map(|owner| place(owner)).zip(offered.drain(..)).collect();
        placed.sort_by_key(|(place, _)| *place);
        placed.into_iter().map(|(_, item)| item).collect()
    }

    /// [`Self::dashboard_offered_items`] with Tileception's own first and
    /// the plugins' in priority order.
    fn dashboard_offered_unordered(&self, width: f64) -> Vec<(String, String, Shown)> {
        let mut offered = Vec::new();
        let mut ring = KeyRing::default();
        // There until removed, also with none: an item that comes and goes
        // with the count could not be put back on purpose.
        if self.shell().notifications().is_builtin() {
            ring.take(NOTIFICATIONS_KEY);
            let latest = self.latest_notification().unwrap_or_default();
            let what = Shown::Notifications { count: self.notification_count(), latest };
            offered.push((NOTIFICATIONS_KEY.to_string(), title_of(NOTIFICATIONS_KEY), what));
        }
        // Only while something plays, as it was under the panel.
        if self.media.snapshot.media.active().is_some() {
            ring.take(MEDIA_KEY);
            let card = crate::controls::media_card_layout(0.0, 0.0, width);
            offered.push((MEDIA_KEY.to_string(), title_of(MEDIA_KEY), Shown::Media { card }));
        }
        let mut add = |plugin: &str, item_id: &str, title: &str, what: Shown| {
            // Keys must tell items apart, even ones with the same id.
            let key = ring.free(format!("{plugin}/{item_id}"));
            ring.take(&key);
            let title = if title.is_empty() { item_id } else { title };
            offered.push((key, format!("{title} ({plugin})"), what));
        };
        let items = self.plugins.as_ref().map(crate::plugins::Host::dashboard_items).unwrap_or_default();
        let cards = self.plugins.as_ref().map(crate::plugins::Host::launcher_cards).unwrap_or_default();
        for (plugin, item) in items {
            let plugin_name = plugin.to_string();
            match item {
                Item::Card(card) => {
                    let laid = crate::panel::card_layout(card, 0.0, 0.0, width);
                    add(
                        plugin,
                        &card.key,
                        &card.title,
                        Shown::Card { plugin: plugin_name, card: card.clone(), laid, launcher: false },
                    );
                }
                Item::Image(picture) => {
                    let what = Shown::Picture { plugin: plugin_name, picture: picture.light() };
                    add(plugin, &picture.key, &picture.title, what);
                }
                Item::Surface(surface) => {
                    let what = Shown::Surface { plugin: plugin_name, surface: surface.clone() };
                    add(plugin, &surface.key, &surface.title, what);
                }
            }
        }
        for (plugin, card) in cards {
            let laid = crate::panel::card_layout(card, 0.0, 0.0, width);
            let what = Shown::Card { plugin: plugin.to_string(), card: Box::new(card.clone()), laid, launcher: true };
            add(plugin, &card.key, &card.title, what);
        }
        offered
    }

    /// Every item's key and what it shows, less the removed ones.
    fn dashboard_items(&self, width: f64) -> (Vec<String>, Vec<Shown>) {
        self.dashboard_offered_items(width)
            .into_iter()
            .filter(|(key, _, _)| !self.dashboard.hidden.contains(key))
            .map(|(key, _, what)| (key, what))
            .unzip()
    }

    /// Every item's key that is offered now, removed or not.
    fn dashboard_offered(&self) -> Vec<String> {
        self.dashboard_offered_items(COLUMN).into_iter().map(|(key, _, _)| key).collect()
    }

    /// What can be put on the dashboard: removed items, and installed
    /// plugins with dashboard items that are switched off.
    fn dashboard_offers(&self) -> Vec<Offer> {
        let titles: HashMap<String, String> =
            self.dashboard_offered_items(COLUMN).into_iter().map(|(key, title, _)| (key, title)).collect();
        let counted = self.shell().notifications().is_builtin();
        let mut offers: Vec<Offer> = self
            .dashboard
            .hidden
            .iter()
            .filter(|key| counted || key.as_str() != NOTIFICATIONS_KEY)
            .map(|key| Offer {
                title: titles.get(key).cloned().unwrap_or_else(|| title_of(key)),
                detail: "Hidden \u{2014} click to restore",
                click: Click::Restore(key.clone()),
            })
            .collect();
        let dormant = self.plugins.as_ref().map(crate::plugins::Host::dashboard_dormant).unwrap_or_default();
        offers.extend(dormant.iter().map(|(plugin, running)| Offer {
            title: plugin.clone(),
            detail: if *running { "Show plugin items" } else { "Enable plugin and show items" },
            click: Click::SwitchOn(plugin.clone(), !running),
        }));
        offers
    }

    /// The "+" button in the welcome screen's footer, left of the
    /// settings button, and its list above it while open. None when there
    /// is nothing to add.
    pub(crate) fn dashboard_adding(&self, footer: Rect) -> Option<Adding> {
        let offers = self.dashboard_offers();
        if offers.is_empty() {
            return None;
        }
        let button = add_button(footer);
        if !self.dashboard.adding {
            return Some(Adding { button, list: None, rows: Vec::new() });
        }
        let height = offers.len() as f64 * OFFER_ROW + 12.0;
        let width = OFFER_LIST.min(footer.w - 24.0);
        let top = (button.y - 8.0 - height).max(self.screen_room().y);
        let list = Rect::new(footer.right() - 12.0 - width, top, width, height);
        let rows = offers
            .into_iter()
            .enumerate()
            .map(|(index, offer)| {
                (Rect::new(list.x + 6.0, list.y + 6.0 + index as f64 * OFFER_ROW, list.w - 12.0, OFFER_ROW), offer)
            })
            .collect();
        Some(Adding { button, list: Some(list), rows })
    }

    /// Closes the list of what can be added. True when it was open.
    pub(crate) fn dashboard_close_adding(&mut self) -> bool {
        let open = std::mem::take(&mut self.dashboard.adding);
        if open {
            self.schedule_render();
        }
        open
    }

    /// Brings back a removed item.
    fn dashboard_restore(&mut self, key: &str) {
        if self.dashboard.hidden.remove(key) {
            self.dashboard.save();
        }
        self.schedule_render();
    }

    /// Switches a plugin's dashboard items on in config.toml, and the
    /// plugin too when it is off, then reads the config again.
    fn dashboard_switch_on(&mut self, plugin: &str, also_plugin: bool) {
        let path = crate::config::path();
        match crate::config_edit::show_plugin_dashboard(&path, plugin, also_plugin) {
            Ok(()) => {
                if let Err(error) = self.reload_config() {
                    tracing::warn!("config: {error}");
                }
            }
            Err(error) => tracing::warn!("{}: {error}", path.display()),
        }
        self.schedule_render();
    }

    /// Takes an item off the dashboard until it is brought back.
    pub(crate) fn dashboard_remove(&mut self, key: &str) {
        if self.dashboard.hidden.insert(key.to_string()) {
            self.dashboard.save();
        }
        self.schedule_render();
    }

    /// `msg dashboard`: lists the items, removes one, or brings removed
    /// ones back (`show all` for every one).
    pub(crate) fn dashboard_command(&mut self, args: &[String]) -> Result<String, String> {
        match args {
            [] => {
                let offered = self.dashboard_offered();
                let mut lines: Vec<String> = offered
                    .iter()
                    .map(|key| format!("{key}{}", if self.dashboard.hidden.contains(key) { " removed" } else { "" }))
                    .collect();
                // Removed items that nothing offers now still count.
                lines.extend(
                    self.dashboard
                        .hidden
                        .iter()
                        .filter(|key| !offered.contains(key))
                        .map(|key| format!("{key} removed")),
                );
                Ok(if lines.is_empty() { "no items".to_string() } else { lines.join("\n") })
            }
            [verb, key] if verb == "hide" => {
                self.dashboard_remove(key);
                Ok("ok".to_string())
            }
            [verb, key] if verb == "show" => {
                let changed = if key == "all" {
                    !std::mem::take(&mut self.dashboard.hidden).is_empty()
                } else {
                    self.dashboard.hidden.remove(key.as_str())
                };
                if !changed {
                    return Err(format!("{key} is not removed"));
                }
                self.dashboard.save();
                self.schedule_render();
                Ok("ok".to_string())
            }
            _ => Err("dashboard takes no arguments, hide <item> or show <item>|all".to_string()),
        }
    }

    /// A press on the dashboard of the welcome screen. Its controls (a
    /// card's buttons, a surface's inside) keep it; anywhere else the item
    /// is held, to drag it elsewhere or, let go where it is, to click it.
    pub(crate) fn dashboard_press(&mut self, slots: &[Slot], adding: Option<&Adding>, point: Point) -> bool {
        if Self::dashboard_remove_at(slots, point).is_some() {
            return false;
        }
        if adding.is_none_or(|adding| !adding.covers(point))
            && let Some(slot) = Self::dashboard_resize_at(slots, point)
        {
            self.dashboard_close_adding();
            let grab = Point::new(point.x - slot.rect.right(), point.y - slot.rect.bottom());
            self.dashboard.drag =
                Some(Drag { key: slot.key.clone(), origin: point, grab, resize: true, dragging: false, click: None });
            return true;
        }
        if let Some(adding) = adding {
            if adding.covers(point) {
                return false;
            }
            // A press anywhere else closes the list, and does nothing more.
            if self.dashboard_close_adding() {
                return true;
            }
        }
        let Some(slot) = slots.iter().find(|slot| slot.rect.contains(point)) else { return false };
        match &slot.what {
            Shown::Card { card, laid, .. } if crate::panel::card_action_at(card, laid, point).is_some() => {
                return false;
            }
            Shown::Surface { .. } if inner(slot.rect).contains(point) => return false,
            Shown::Media { card } if media_button(card, point) => return false,
            _ => {}
        }
        let click = Self::dashboard_click_at(slots, point).map(|(_, click)| click);
        let grab = Point::new(point.x - slot.rect.x, point.y - slot.rect.y);
        self.dashboard.drag =
            Some(Drag { key: slot.key.clone(), origin: point, grab, resize: false, dragging: false, click });
        true
    }

    /// The pointer moved while an item is held. True when one is.
    pub(crate) fn dashboard_drag_motion(&mut self, point: Point) -> bool {
        let Some(drag) = &self.dashboard.drag else { return false };
        let starts =
            !drag.dragging && (point.x - drag.origin.x).hypot(point.y - drag.origin.y) > crate::input::DRAG_THRESHOLD;
        if starts {
            // The others stay where they are now while this one moves.
            self.dashboard_pin();
            if let Some(drag) = &mut self.dashboard.drag {
                drag.dragging = true;
            }
        }
        if self.dashboard_resizing() {
            self.dashboard_resize_to(point);
        } else if self.dashboard_dragging() {
            self.schedule_render();
        }
        true
    }

    /// Notes where every item is now as where the user put it.
    fn dashboard_pin(&mut self) {
        let Some(room) = self.dashboard_room() else { return };
        for slot in self.dashboard_slots() {
            self.dashboard.spots.insert(slot.key, Spot::from_rect(slot.rect, room.bounds));
        }
    }

    /// Whether an item is being dragged elsewhere, or resized.
    pub(crate) fn dashboard_dragging(&self) -> bool {
        self.dashboard.drag.as_ref().is_some_and(|drag| drag.dragging)
    }

    /// Whether an item is being resized.
    pub(crate) fn dashboard_resizing(&self) -> bool {
        self.dashboard.drag.as_ref().is_some_and(|drag| drag.dragging && drag.resize)
    }

    /// Whether a press here would take the button that resizes an item of
    /// the welcome screen's dashboard.
    pub(crate) fn dashboard_resizable(&self, point: Point) -> bool {
        self.launcher.open
            && self.launcher.home
            && Self::dashboard_resize_at(&self.home_dashboard_slots(), point).is_some()
    }

    /// Whether a press here would hold an item of the welcome screen's
    /// dashboard to drag it: on an item, but not on a card's controls or
    /// inside a plugin's own surface.
    pub(crate) fn dashboard_grabbable(&self, point: Point) -> bool {
        if !(self.launcher.open && self.launcher.home) {
            return false;
        }
        let slots = self.home_dashboard_slots();
        if Self::dashboard_remove_at(&slots, point).is_some() || Self::dashboard_resize_at(&slots, point).is_some() {
            return false;
        }
        slots.iter().find(|slot| slot.rect.contains(point)).is_some_and(|slot| match &slot.what {
            Shown::Card { card, laid, .. } => crate::panel::card_action_at(card, laid, point).is_none(),
            Shown::Surface { .. } => !inner(slot.rect).contains(point),
            Shown::Media { card } => !media_button(card, point),
            _ => true,
        })
    }

    /// Whether an item is held, so the plugins' surfaces do not get the
    /// pointer meanwhile.
    pub(crate) fn dashboard_holding(&self) -> bool {
        self.dashboard.drag.is_some()
    }

    /// Lets go of a held item: a click clicks it, a drag puts it where it
    /// was dropped and saves where every item is. True when an item was held.
    pub(crate) fn dashboard_release(&mut self) -> bool {
        if self.dashboard.drag.is_none() {
            return false;
        }
        let point = Point::new(self.pointer.x, self.pointer.y);
        let home = self.launcher.open && self.launcher.home;
        // Where everything shows now, the dragged item included.
        let slots = if home { self.dashboard_slots() } else { Vec::new() };
        let Some(drag) = self.dashboard.drag.take() else { return false };
        if !home {
            return true;
        }
        if drag.resize {
            // Resizing saved the size and spot as it went.
            if drag.dragging {
                self.dashboard.save();
            }
            self.schedule_render();
            return true;
        }
        if !drag.dragging {
            let same = slots.iter().any(|slot| slot.key == drag.key && slot.rect.contains(point));
            if let (true, Some(click)) = (same, drag.click) {
                self.dashboard_click(click);
            }
            return true;
        }
        if let Some(room) = self.dashboard_room()
            && let Some(slot) = slots.iter().find(|slot| slot.key == drag.key)
        {
            self.dashboard.spots.insert(drag.key, Spot::from_rect(slot.rect, room.bounds));
            self.dashboard.save();
        }
        self.schedule_render();
        true
    }

    /// The button that removes an item, when the pointer is on it. Items
    /// later in the list are drawn over earlier ones, so they win.
    pub(crate) fn dashboard_remove_at(slots: &[Slot], point: Point) -> Option<(Rect, Click)> {
        slots.iter().rev().find_map(|slot| {
            let button = remove_button(slot.rect);
            button.contains(point).then(|| (button, Click::Remove(slot.key.clone())))
        })
    }

    /// The item whose resize button the pointer is on, as with
    /// [`Self::dashboard_remove_at`].
    pub(crate) fn dashboard_resize_at(slots: &[Slot], point: Point) -> Option<&Slot> {
        slots.iter().rev().find(|slot| resize_button(slot.rect).contains(point))
    }

    /// A card's control here, which is a button of its own, and its rectangle.
    pub(crate) fn dashboard_control_at(slots: &[Slot], point: Point) -> Option<(Rect, Click)> {
        if let Some(remove) = Self::dashboard_remove_at(slots, point) {
            return Some(remove);
        }
        let slot = slots.iter().find(|slot| slot.rect.contains(point))?;
        let Shown::Card { plugin, card, laid, .. } = &slot.what else { return None };
        let (rect, action) = crate::panel::card_action_at(card, laid, point)?;
        Some((rect, Click::Plugin(plugin.clone(), action)))
    }

    /// What clicking here on the dashboard does, and the control's rectangle.
    pub(crate) fn dashboard_click_at(slots: &[Slot], point: Point) -> Option<(Rect, Click)> {
        let slot = slots.iter().find(|slot| slot.rect.contains(point))?;
        match &slot.what {
            Shown::Notifications { .. } => Some((slot.rect, Click::Notifications)),
            Shown::Card { plugin, card, laid, .. } => {
                let (rect, action) = crate::panel::card_action_at(card, laid, point)?;
                Some((rect, Click::Plugin(plugin.clone(), action)))
            }
            Shown::Picture { plugin, picture } => {
                picture.action.clone().map(|action| (slot.rect, Click::Plugin(plugin.clone(), action)))
            }
            Shown::Surface { .. } | Shown::Media { .. } => None,
        }
    }

    pub(crate) fn dashboard_click(&mut self, click: Click) {
        match click {
            Click::Notifications => self.toggle_notifications(),
            Click::Plugin(plugin, action) => self.launcher_card_action(&plugin, action),
            Click::Remove(key) => self.dashboard_remove(&key),
            Click::Add => {
                self.dashboard.adding = !self.dashboard.adding;
                self.schedule_render();
            }
            Click::Restore(key) => {
                self.dashboard.adding = false;
                self.dashboard_restore(&key);
            }
            Click::SwitchOn(plugin, also_plugin) => {
                self.dashboard.adding = false;
                self.dashboard_switch_on(&plugin, also_plugin);
            }
        }
    }

    pub(crate) fn draw_dashboard(&self, painter: &mut Painter, slots: &[Slot]) {
        let theme = painter.theme();
        let dragged = self.dashboard.drag.as_ref().filter(|drag| drag.dragging).map(|drag| drag.key.as_str());
        // Nothing lights up under the pointer while an item is dragged.
        let pointer = match dragged {
            Some(_) => Point::new(f64::NEG_INFINITY, f64::NEG_INFINITY),
            None => Point::new(self.pointer.x, self.pointer.y),
        };
        // The grid what is held snaps to, to line items up by.
        if dragged.is_some()
            && let Some(room) = self.dashboard_room()
        {
            draw_grid(painter, &room, theme.text.alpha(0.12));
        }
        for slot in slots {
            match &slot.what {
                Shown::Notifications { count, latest } => {
                    painter.popup(slot.rect);
                    let icon = Rect::new(slot.rect.x + 12.0, slot.rect.y, 28.0, slot.rect.h);
                    painter.glyph(glyph::BELL, icon, 20, theme.accent);
                    let title = match count {
                        0 => "No notifications".to_string(),
                        1 => "1 notification".to_string(),
                        _ => format!("{count} notifications"),
                    };
                    // Without a latest summary under it, the title is centred.
                    let top = if latest.is_empty() { (slot.rect.h - 22.0) / 2.0 } else { 14.0 };
                    let text = Rect::new(slot.rect.x + 48.0, slot.rect.y + top, slot.rect.w - 60.0, 22.0);
                    painter.text(&title, text, Style::new(theme.font_size * 1.05, theme.text).bold());
                    let detail = Rect::new(text.x, text.bottom() + 2.0, text.w, 22.0);
                    painter.text(latest, detail, Style::new(theme.font_size * 0.9, theme.muted).lines(1));
                }
                Shown::Media { card } => {
                    painter.popup(card.rect);
                    if let Some(player) = self.media.snapshot.media.active() {
                        self.draw_media_card(painter, card, player, pointer);
                    }
                }
                Shown::Card { card, laid, .. } => {
                    painter.popup(laid.rect);
                    self.draw_plugin_card(painter, card, laid, pointer, theme.surface);
                }
                Shown::Picture { plugin, picture } => {
                    let inner = self.draw_frame(painter, slot.rect, &picture.title, plugin);
                    if let Some((buffer, size)) = self.dashboard_picture(plugin, picture) {
                        painter.image_scaled(&buffer, size, fit(size, inner));
                    } else if self.dashboard_picture_failed(plugin, picture.digest) {
                        let style = Style::new(theme.font_size * 0.9, theme.muted).align(Align::Centre);
                        painter.text("No picture", inner, style);
                    }
                }
                Shown::Surface { plugin, surface } => {
                    let inner = self.draw_frame(painter, slot.rect, &surface.title, plugin);
                    if !self.dashboard_surface_drawn(plugin, &surface.key) {
                        let style = Style::new(theme.font_size * 0.9, theme.muted).align(Align::Centre);
                        painter.text("Starting…", inner, style);
                    }
                }
            }
        }
        // The button that removes the item under the pointer, on the welcome
        // screen only: a peek takes no input.
        if dragged.is_none() && self.launcher.open && self.launcher.home {
            let hovered = slots
                .iter()
                .rev()
                .find(|slot| slot.rect.contains(pointer) || remove_button(slot.rect).contains(pointer));
            let hovered = hovered.or_else(|| Self::dashboard_resize_at(slots, pointer));
            if let Some(slot) = hovered {
                let button = remove_button(slot.rect);
                painter.button(button, Button::glyph(glyph::CLOSE, Look::Plain).round(), button.contains(pointer));
                let button = resize_button(slot.rect);
                painter.button(button, Button::glyph(glyph::RESIZE, Look::Plain).round(), button.contains(pointer));
            }
        }
        // Where the dragged item will go, outlined.
        if let Some(slot) = slots.iter().find(|slot| Some(slot.key.as_str()) == dragged) {
            painter.shape(
                slot.rect,
                Shape {
                    border_width: 2.0,
                    border: theme.accent,
                    glow_radius: 16.0,
                    glow: theme.accent.alpha(0.35),
                    ..Shape::filled(Colour::TRANSPARENT, theme.popup_radius)
                },
            );
        }
    }

    /// The "+" button, faint until the pointer is on it, and its list.
    pub(crate) fn draw_adding(&self, painter: &mut Painter, adding: &Adding) {
        if self.dashboard_dragging() {
            return;
        }
        let pointer = Point::new(self.pointer.x, self.pointer.y);
        let theme = painter.theme();
        let lit = adding.list.is_some() || adding.button.contains(pointer);
        painter.button(adding.button, Button::glyph(glyph::PLUS, Look::Quiet), lit);
        let Some(list) = adding.list else { return };
        painter.popup(list);
        for (row, offer) in &adding.rows {
            let badge = Rect::new(row.x + 6.0, row.y + 8.0, 28.0, 28.0);
            let (fill, colour) = crate::panel::tint(theme, crate::panel::block::Tint::Muted);
            painter.fill(badge, fill, 6.0);
            let icon = match offer.click {
                Click::Restore(_) => glyph::PLUS,
                _ => glyph::WINDOW,
            };
            painter.glyph(icon, badge, 15, colour);
            let text_x = badge.right() + 10.0;
            let text_w = (row.right() - text_x - 4.0).max(1.0);
            let title = Style::new(theme.font_size * 0.92, theme.text).lines(1);
            painter.text(&offer.title, Rect::new(text_x, row.y + 5.0, text_w, 18.0), title);
            let detail = Style::new(theme.font_size * 0.78, theme.muted).lines(1);
            painter.text(offer.detail, Rect::new(text_x, row.y + 22.0, text_w, 16.0), detail);
        }
    }

    /// The frame Tileception draws around what a plugin drew: a title
    /// strip with the plugin's name, so it cannot pass for Tileception's
    /// own. Returns the room inside.
    fn draw_frame(&self, painter: &mut Painter, rect: Rect, title: &str, plugin: &str) -> Rect {
        let theme = painter.theme();
        painter.popup(rect);
        let strip = Rect::new(rect.x + 12.0, rect.y + 4.0, rect.w - 24.0, TITLE - 4.0);
        let name = Style::new(theme.font_size * 0.8, theme.muted).lines(1);
        let name_width = painter.measure(plugin, strip.w / 2.0, name).0;
        painter.text(plugin, Rect::new(strip.right() - name_width, strip.y, name_width, strip.h), name);
        let heading = Rect::new(strip.x, strip.y, strip.w - name_width - 8.0, strip.h);
        painter.text(title, heading, Style::new(theme.font_size * 0.9, theme.text).bold().lines(1));
        inner(rect)
    }

    fn dashboard_picture_failed(&self, plugin: &str, digest: u64) -> bool {
        matches!(self.dashboard.pictures.borrow().get(&(plugin.to_string(), digest)), Some(Loading::Failed))
    }

    /// A plugin's picture once decoded; until then `None`, and decoding
    /// starts on a thread of its own.
    fn dashboard_picture(&self, plugin: &str, picture: &Picture) -> Option<Decoded> {
        let key = (plugin.to_string(), picture.digest);
        self.decoded_picture(key, false, || {
            // The source itself stays with the plugin's items, not the layout.
            let offered = self.plugins.as_ref().map(crate::plugins::Host::dashboard_items).unwrap_or_default();
            offered.iter().find_map(|(owner, item)| match item {
                Item::Image(found) if *owner == plugin && found.digest == picture.digest => Some(found.src.clone()),
                _ => None,
            })
        })
    }

    /// A card's `image`, read with a dashboard picture's limits and kept
    /// no larger than [`CARD_PICTURE_SIDE`]; until it is decoded `None`.
    pub(crate) fn card_picture(&self, src: &str) -> Option<Decoded> {
        if src.is_empty() {
            return None;
        }
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        src.hash(&mut hasher);
        self.decoded_picture((CARD_PICTURES.to_string(), hasher.finish()), true, || Some(src.to_string()))
    }

    /// A picture from the cache, or `None` while it is decoded on a thread
    /// of its own; `small` pictures are scaled down for a card.
    fn decoded_picture(
        &self,
        key: PictureKey,
        small: bool,
        source: impl FnOnce() -> Option<String>,
    ) -> Option<Decoded> {
        let mut pictures = self.dashboard.pictures.borrow_mut();
        // Take in what the threads finished.
        let finished =
            std::mem::take(&mut *self.dashboard.decoded.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        for (key, pixels) in finished {
            if !pictures.contains_key(&key) {
                continue;
            }
            let loaded = pixels.map(|(pixels, width, height)| {
                let size = (width as i32, height as i32);
                let buffer =
                    MemoryRenderBuffer::from_slice(&pixels, Fourcc::Abgr8888, size, 1, Transform::Normal, None);
                (buffer, (f64::from(width), f64::from(height)))
            });
            if loaded.is_none() {
                tracing::warn!("Plugin {}: could not load a dashboard picture", key.0);
            }
            pictures.insert(key, loaded.map_or(Loading::Failed, Loading::Ready));
        }
        match pictures.get(&key) {
            Some(Loading::Ready(decoded)) => return Some(decoded.clone()),
            Some(_) => return None,
            None => {}
        }
        let src = source()?;
        if pictures.len() >= 64 {
            pictures.clear();
        }
        pictures.insert(key.clone(), Loading::Busy);
        let decoded = self.dashboard.decoded.clone();
        let ping = self.dashboard.ping.clone();
        let spawned = std::thread::Builder::new().name("dashboard picture".into()).spawn(move || {
            let pixels =
                load_picture(&src).map(|pixels| if small { shrunk(pixels, CARD_PICTURE_SIDE) } else { pixels });
            decoded.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push((key, pixels));
            if let Some(ping) = ping {
                ping.ping();
            }
        });
        if let Err(error) = spawned {
            tracing::warn!("could not start decoding a dashboard picture: {error}");
        }
        None
    }
}

/// Lines between the grid's cells, through the gaps between items, over
/// the room but not the clock and panel.
fn draw_grid(painter: &mut Painter, room: &Room, colour: Colour) {
    let (bounds, blocked, origin) = (room.bounds, room.blocked, room.origin);
    let line = |painter: &mut Painter, rect: Rect| {
        if rect.w > 0.0 && rect.h > 0.0 {
            painter.fill(rect, colour, 0.0);
        }
    };
    // The lines halfway through the gaps, from the first in the room on.
    let lines = |origin: f64, start: f64, end: f64| {
        let first = ((start - origin) / CELL).ceil() as i32;
        (first..)
            .map(move |index| origin + f64::from(index) * CELL - GAP / 2.0)
            .take_while(move |line_at| *line_at <= end)
    };
    for across in lines(origin.x, bounds.x, bounds.right() + GAP) {
        if across > blocked.x && across < blocked.right() {
            line(painter, Rect::new(across - 0.5, bounds.y, 1.0, blocked.y - bounds.y));
            line(painter, Rect::new(across - 0.5, blocked.bottom(), 1.0, bounds.bottom() - blocked.bottom()));
        } else {
            line(painter, Rect::new(across - 0.5, bounds.y, 1.0, bounds.h));
        }
    }
    for down in lines(origin.y, bounds.y, bounds.bottom() + GAP) {
        if down > blocked.y && down < blocked.bottom() {
            line(painter, Rect::new(bounds.x, down - 0.5, blocked.x - bounds.x, 1.0));
            line(painter, Rect::new(blocked.right(), down - 0.5, bounds.right() - blocked.right(), 1.0));
        } else {
            line(painter, Rect::new(bounds.x, down - 0.5, bounds.w, 1.0));
        }
    }
}

/// Who offers an item, by its key, as the bar's saved order names chip
/// owners: `media`, `plugin:<id>`, and `notifications`, which has no chip.
fn owner_of(key: &str) -> String {
    match key.split_once('/') {
        Some((plugin, _)) => format!("plugin:{plugin}"),
        None => key.to_string(),
    }
}

/// Whether the pointer is on one of the media card's buttons, which take
/// a press themselves instead of holding the item.
fn media_button(card: &crate::controls::MediaCard, point: Point) -> bool {
    [card.previous, card.play, card.next].iter().any(|button| button.contains(point))
}

/// The room inside an item's frame, under its title strip.
pub(crate) fn inner(rect: Rect) -> Rect {
    Rect::new(rect.x + 8.0, rect.y + TITLE, rect.w - 16.0, rect.h - TITLE - 8.0)
}

/// The largest rectangle of this aspect that fits in `room`, centred.
pub(crate) fn fit((width, height): (f64, f64), room: Rect) -> Rect {
    if width <= 0.0 || height <= 0.0 {
        return room;
    }
    let scale = (room.w / width).min(room.h / height);
    let (shown_w, shown_h) = (width * scale, height * scale);
    Rect::new(room.x + (room.w - shown_w) / 2.0, room.y + (room.h - shown_h) / 2.0, shown_w, shown_h)
}

/// Pixels no larger than `side` either way, keeping their shape.
fn shrunk((pixels, width, height): Pixels, side: u32) -> Pixels {
    if width <= side && height <= side {
        return (pixels, width, height);
    }
    // The pixels always fill the size they came with.
    let Some(image) = image::RgbaImage::from_raw(width, height, pixels) else { return (vec![0; 4], 1, 1) };
    let scale = f64::from(side) / f64::from(width.max(height));
    let (new_width, new_height) =
        (((f64::from(width) * scale).round() as u32).max(1), ((f64::from(height) * scale).round() as u32).max(1));
    let small = image::imageops::resize(&image, new_width, new_height, image::imageops::FilterType::Triangle);
    (small.into_raw(), new_width, new_height)
}

/// Reads and decodes a picture: an absolute path to a regular file, or a
/// base64 `data:` URI. Runs on a thread of its own.
fn load_picture(src: &str) -> Option<Pixels> {
    let bytes = picture_bytes(src)?;
    let svg = src.ends_with(".svg") || src.starts_with("data:image/svg") || bytes.trim_ascii_start().starts_with(b"<");
    if svg { render_svg(&bytes) } else { decode_raster(&bytes) }
}

fn picture_bytes(src: &str) -> Option<Vec<u8>> {
    if let Some(rest) = src.strip_prefix("data:") {
        let (_, encoded) = rest.split_once(";base64,")?;
        if encoded.len() as u64 > PICTURE_BYTES * 4 / 3 + 4 {
            return None;
        }
        return base64(encoded);
    }
    let path = Path::new(src);
    // A regular file only: a pipe or a device could block or never end.
    let metadata = std::fs::metadata(path).ok()?;
    if !path.is_absolute() || !metadata.is_file() || metadata.len() > PICTURE_BYTES {
        return None;
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path).ok()?.take(PICTURE_BYTES).read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

/// Premultiplied RGBA pixels, as the renderer wants them.
fn decode_raster(bytes: &[u8]) -> Option<(Vec<u8>, u32, u32)> {
    let format = image::guess_format(bytes).ok()?;
    let mut reader = image::ImageReader::with_format(std::io::Cursor::new(bytes), format);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(PICTURE_SIDE);
    limits.max_image_height = Some(PICTURE_SIDE);
    limits.max_alloc = Some(PICTURE_SIDE as u64 * PICTURE_SIDE as u64 * 4);
    reader.limits(limits);
    let mut image = reader.decode().ok()?.into_rgba8();
    for pixel in image.pixels_mut() {
        let alpha = u32::from(pixel[3]);
        for channel in &mut pixel.0[..3] {
            *channel = (u32::from(*channel) * alpha / 255) as u8;
        }
    }
    let (width, height) = image.dimensions();
    Some((image.into_raw(), width, height))
}

/// An SVG drawn with its longest side at 512 pixels.
fn render_svg(bytes: &[u8]) -> Option<(Vec<u8>, u32, u32)> {
    static FONTS: std::sync::OnceLock<std::sync::Arc<resvg::usvg::fontdb::Database>> = std::sync::OnceLock::new();
    let fonts = FONTS.get_or_init(|| {
        let mut fonts = resvg::usvg::fontdb::Database::new();
        fonts.load_system_fonts();
        std::sync::Arc::new(fonts)
    });
    let options = resvg::usvg::Options { resources_dir: None, fontdb: fonts.clone(), ..Default::default() };
    let tree = resvg::usvg::Tree::from_data(bytes, &options).ok()?;
    let size = tree.size();
    let scale = 512.0 / size.width().max(size.height()).max(1.0);
    let (width, height) =
        ((size.width() * scale).ceil().max(1.0) as u32, (size.height() * scale).ceil().max(1.0) as u32);
    let mut pixmap = resvg::tiny_skia::Pixmap::new(width, height)?;
    resvg::render(&tree, resvg::tiny_skia::Transform::from_scale(scale, scale), &mut pixmap.as_mut());
    Some((pixmap.take(), width, height))
}

/// Standard base64, ignoring whitespace; `None` for anything else.
fn base64(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut buffer, mut bits) = (0u32, 0u32);
    for byte in text.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' | b' ' | b'\n' | b'\r' | b'\t' => continue,
            _ => return None,
        };
        buffer = (buffer << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
            buffer &= (1 << bits) - 1;
        }
    }
    Some(out)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test assertions")]
mod tests {
    use super::*;

    /// The panel, nine cells tall, in the middle of the screen.
    const PANEL: Rect = Rect::new(636.0, 324.0, 648.0, 384.0);

    fn room() -> Room {
        // 1920 by 1080, with the clock from 168: four cells above the
        // panel, so what is blocked runs from 136 to 720.
        Room::beside(Rect::new(0.0, 0.0, 1920.0, 1080.0), PANEL, 168.0).unwrap()
    }

    /// Whether a rectangle lies on the grid, which starts at the panel.
    fn on_grid(room: &Room, rect: &Rect) -> bool {
        (rect.x - room.origin.x).rem_euclid(CELL) == 0.0 && (rect.y - room.origin.y).rem_euclid(CELL) == 0.0
    }

    #[test]
    fn the_panel_is_whole_cells() {
        assert_eq!(crate::launcher::PANEL_W, span(15));
        assert_eq!(whole_cells(span(9)), span(9));
        assert_eq!(whole_cells(span(9) - 30.0), span(9));
        assert_eq!(whole_cells(span(9) + 1.0), span(10));
        let room = room();
        assert_eq!(room.blocked, Rect::new(624.0, 136.0, 672.0, 584.0));
    }

    #[test]
    fn removed_items_are_saved_beside_the_spots() {
        let mut stored = Stored::default();
        stored.hidden.insert("notifications".to_string());
        stored.spots.insert("timers/tea".to_string(), Spot { across: 8.0, down: 16.0, right: true, bottom: false });
        stored.sizes.insert("timers/tea".to_string(), Cells { columns: 6, rows: None });
        stored.sizes.insert("lamp/lava".to_string(), Cells { columns: 10, rows: Some(4) });
        let text = toml::to_string(&stored).unwrap();
        let read: Stored = toml::from_str(&text).unwrap();
        assert!(read.hidden.contains("notifications"));
        assert_eq!(read.spots, stored.spots);
        assert_eq!(read.sizes, stored.sizes);
        // A file from before items could be removed still reads.
        let old: Stored = toml::from_str("[spots.notifications]\nx = 0.0\ny = 0.0\n").unwrap();
        assert!(old.hidden.is_empty() && old.sizes.is_empty());
    }

    #[test]
    fn items_with_the_same_id_get_keys_with_pluses() {
        let mut ring = KeyRing::default();
        let mut give = |item: &str| {
            let key = ring.free(item.to_owned());
            ring.take(&key);
            key
        };
        assert_eq!(give("p/a"), "p/a");
        assert_eq!(give("p/a+"), "p/a+");
        assert_eq!(give("p/a"), "p/a++");
        assert_eq!(give("p/a"), "p/a+++");
        assert_eq!(give("p/b"), "p/b");
        // A key looked at but not taken, as for a hidden item, stays free.
        assert_eq!(ring.free("p/b".to_owned()), "p/b+");
        assert_eq!(ring.free("p/b".to_owned()), "p/b+");
    }

    #[test]
    fn cards_pictures_and_surfaces_have_their_own_limits() {
        let mut items = Items { items: Vec::new() };
        for _ in 0..PLUGIN_FRAMES {
            items.items.push(Item::Image(Picture::default()));
        }
        items.items.push(Item::Surface(Surface::default()));
        for _ in 0..PLUGIN_CARDS + 20 {
            items.items.push(Item::Card(Box::default()));
        }
        items.limit();
        let count = |pick: fn(&Item) -> bool| items.items.iter().filter(|item| pick(item)).count();
        assert_eq!(count(|item| matches!(item, Item::Card(_))), PLUGIN_CARDS);
        assert_eq!(count(|item| matches!(item, Item::Image(_))), PLUGIN_FRAMES);
        assert_eq!(count(|item| matches!(item, Item::Surface(_))), 0);
    }

    #[test]
    fn the_remove_button_stays_out_of_the_neighbours() {
        let room = room();
        let items = vec![Want::new(None, room.width, 120.0), Want::new(None, room.width, 120.0)];
        let rects: Vec<Rect> = room.arrange(&items).into_iter().map(Option::unwrap).collect();
        let button = remove_button(rects[1]);
        assert!(!button.intersects(&rects[0]), "{button:?} over {:?}", rects[0]);
        assert!(button.contains(Point::new(rects[1].right() - 2.0, rects[1].y + 2.0)));
        let resize = resize_button(rects[0]);
        assert!(!resize.intersects(&rects[1]), "{resize:?} over {:?}", rects[1]);
        assert!(resize.contains(Point::new(rects[0].right() - 2.0, rects[0].bottom() - 2.0)));
    }

    #[test]
    fn a_fresh_dashboard_fills_beside_the_panel_left_then_right() {
        let room = room();
        let small = Size::Small.height();
        let width = room.width;
        let rects = room.arrange(&[
            Want::new(None, width, small),
            Want::new(None, width, small),
            Want::new(None, width, 900.0),
        ]);
        let first = rects[0].unwrap();
        // A gap from the panel, on the first row of the grid in the room.
        assert_eq!((first.right(), first.y), (PANEL.x - GAP, 60.0), "{first:?}");
        assert_eq!(rects[1].unwrap().y, 60.0 + small + GAP, "below the first");
        let third = rects[2].unwrap();
        assert_eq!((third.x, third.y), (PANEL.right() + GAP, 60.0), "too tall for what is left: {third:?}");
        for rect in rects.iter().flatten() {
            assert!(on_grid(&room, rect), "{rect:?}");
        }
    }

    #[test]
    fn what_sat_under_the_panel_goes_right_under_it() {
        let room = room();
        let width = room.panel_width();
        assert_eq!(width, PANEL.w);
        let items = [
            Want::new(None, room.width, 120.0),
            Want { under: true, ..Want::new(None, width, 100.0) },
            Want { under: true, ..Want::new(None, width, 80.0) },
        ];
        let rects = room.arrange(&items);
        assert!(rects[0].unwrap().right() <= PANEL.x - GAP, "beside the panel: {:?}", rects[0]);
        let media = rects[1].unwrap();
        // A gap below the panel and as wide as it, on the grid.
        assert_eq!((media.x, media.y, media.w), (PANEL.x, PANEL.bottom() + GAP, PANEL.w), "{media:?}");
        assert!(on_grid(&room, &media), "{media:?}");
        let card = rects[2].unwrap();
        assert_eq!(card.x, PANEL.x, "{card:?}");
        assert!(card.y >= media.bottom() + GAP && card.y < media.bottom() + GAP + CELL, "under the first: {card:?}");
    }

    #[test]
    fn with_both_sides_full_items_go_above_the_clock() {
        // The clock begins at 600, three cells above the panel.
        let panel = Rect::new(636.0, 700.0, 648.0, 340.0);
        let room = Room::beside(Rect::new(0.0, 0.0, 1920.0, 1080.0), panel, 600.0).unwrap();
        let tall = span(22);
        let rects = room.arrange(&[
            Want::new(None, room.width, tall),
            Want::new(None, room.width, tall),
            Want::new(None, room.width, 120.0),
        ]);
        let above = rects[2].unwrap();
        assert!(above.bottom() <= 700.0 - 3.0 * CELL - GAP && above.x >= panel.x, "{above:?}");
        assert!(!above.intersects(&room.blocked));
    }

    #[test]
    fn nothing_goes_over_the_clock_or_panel() {
        let room = room();
        // Dropped onto the clock: out to the nearest side, here above it.
        let moved = room.clamp(Rect::new(700.0, 150.0, room.width, 80.0)).unwrap();
        assert!(moved.bottom() <= 136.0 + 1e-9 && moved.x == 700.0, "{moved:?}");
        // Too tall to go above or below: beside it.
        let beside = room.clamp(Rect::new(700.0, 400.0, room.width, 600.0)).unwrap();
        assert!(beside.right() <= PANEL.x - GAP + 1e-9, "{beside:?}");
        assert!(!room.free(&Rect::new(700.0, 500.0, 100.0, 100.0), &[]));
        // Below the panel is free.
        assert!(room.free(&Rect::new(700.0, 720.0, 100.0, 100.0), &[]));
        assert!(!room.free(&Rect::new(700.0, 710.0, 100.0, 100.0), &[]));
    }

    #[test]
    fn a_resize_past_the_room_grows_as_far_as_it_fits() {
        let now = Cells { columns: 8, rows: Some(3) };
        // Room for two more columns and one more row, asked for in one leap.
        let fits = |cells: Cells| cells.columns <= 10 && cells.rows.is_some_and(|rows| rows <= 4);
        let leap = Cells { columns: 11, rows: Some(6) };
        assert_eq!(nearest_fitting(now, leap, fits), Some(Cells { columns: 10, rows: Some(4) }));
        // Shrinking, and a size that fits as asked, are taken as they are.
        let smaller = Cells { columns: 6, rows: Some(2) };
        assert_eq!(nearest_fitting(now, smaller, fits), Some(smaller));
        // A card has no rows of its own.
        let card = Cells { columns: 8, rows: None };
        let wider = |cells: Cells| cells.columns <= 9;
        assert_eq!(
            nearest_fitting(card, Cells { columns: 12, rows: None }, wider),
            Some(Cells { columns: 9, rows: None })
        );
        assert_eq!(nearest_fitting(now, leap, |_| false), None);
    }

    #[test]
    fn sizes_are_whole_cells() {
        assert_eq!(span(8), COLUMN);
        assert_eq!(span(2), NOTIFICATIONS);
        assert_eq!([Size::Small, Size::Medium, Size::Large].map(Size::rows), [3, 6, 9]);
        assert_eq!(cells_near(span(7) + 10.0), 7);
        assert_eq!(cells_near(span(7) + CELL - 10.0), 8);
        assert_eq!(cells_within(span(5) + CELL - 1.0), 5);
        assert_eq!(room().width, COLUMN);
    }

    #[test]
    fn items_stay_where_they_were_put_and_others_go_around_them() {
        let room = room();
        let spot = Spot { across: 0.0, down: 0.0, right: false, bottom: true };
        let rects = room.arrange(&[Want::new(None, COLUMN, 120.0), Want::new(Some(spot), COLUMN, 120.0)]);
        let put = rects[1].unwrap();
        // In the bottom left corner, on the grid that starts at the panel.
        assert!(on_grid(&room, &put), "{put:?}");
        assert!(put.x >= MARGIN && put.x < MARGIN + CELL, "{put:?}");
        assert!(put.bottom() <= 1080.0 - MARGIN && put.bottom() > 1080.0 - MARGIN - CELL, "{put:?}");
        assert!(!rects[0].unwrap().intersects(&put));
        // A spot on top of another item's gives way.
        let clash = room.arrange(&[Want::new(Some(spot), COLUMN, 120.0), Want::new(Some(spot), COLUMN, 120.0)]);
        assert!(!clash[0].unwrap().intersects(&clash[1].unwrap()));
    }

    #[test]
    fn spots_keep_to_the_nearest_corner() {
        let bounds = Rect::new(0.0, 0.0, 1000.0, 800.0);
        let rect = Rect::new(900.0, 700.0, 80.0, 60.0);
        let spot = Spot::from_rect(rect, bounds);
        assert!(spot.right && spot.bottom);
        assert!(spot.rect(bounds, 80.0, 60.0).approx_eq(&rect, 1e-9));
        // On a larger screen it stays as far from that corner.
        let larger = spot.rect(Rect::new(0.0, 0.0, 2000.0, 1200.0), 80.0, 60.0);
        assert!(larger.approx_eq(&Rect::new(1900.0, 1100.0, 80.0, 60.0), 1e-9));
    }

    #[test]
    fn a_dragged_item_snaps_to_the_grid_and_to_a_free_place() {
        let room = room();
        let other = Rect::new(300.0, 200.0, room.width, 140.0);
        let wanted = Rect::new(103.0, 499.0, room.width, 140.0);
        let snapped = room.nearest_free(wanted, &[other]).unwrap();
        assert!(on_grid(&room, &snapped), "{snapped:?}");
        assert!((snapped.x - 103.0).abs() <= CELL / 2.0 && (snapped.y - 499.0).abs() <= CELL / 2.0);
        // Onto the other item: the nearest free place instead.
        let onto = room.nearest_free(Rect::new(300.0, 210.0, room.width, 140.0), &[other]).unwrap();
        assert!(room.free(&onto, &[other]));
        // Above the clock is free, and below the panel.
        let above = room.nearest_free(Rect::new(700.0, 50.0, room.width, span(2)), &[]).unwrap();
        assert!(above.bottom() <= 136.0 + 1e-9 && (above.x - 700.0).abs() <= CELL, "{above:?}");
        let below = room.nearest_free(Rect::new(700.0, 800.0, room.width, 120.0), &[]).unwrap();
        assert!(below.y >= 720.0 - 1e-9 && (below.x - 700.0).abs() <= CELL, "{below:?}");
        // High over the panel: beside it, on the nearer side.
        let left = room.nearest_free(Rect::new(650.0, 330.0, room.width, 120.0), &[]).unwrap();
        assert!(left.right() <= PANEL.x - GAP + 1e-9, "{left:?}");
        let right = room.nearest_free(Rect::new(1000.0, 330.0, room.width, 120.0), &[]).unwrap();
        assert!(right.x >= PANEL.right() + GAP - 1e-9, "{right:?}");
    }

    #[test]
    fn no_room_on_a_narrow_area() {
        assert!(
            Room::beside(Rect::new(0.0, 0.0, 800.0, 600.0), Rect::new(100.0, 100.0, 600.0, 400.0), 100.0).is_none()
        );
    }

    #[test]
    fn items_parse_by_type() {
        let items: Items = serde_json::from_str(
            r#"{"items":[{"type":"card","id":"t","title":"Tea"},
                {"type":"image","id":"lamp","size":"medium","src":"/tmp/lamp.png"},
                {"type":"surface","id":"lava","title":"Lava lamp","size":"large"}]}"#,
        )
        .unwrap();
        assert!(matches!(&items.items[0], Item::Card(card) if card.title == "Tea"));
        assert!(
            matches!(&items.items[1], Item::Image(picture) if picture.size == Size::Medium && picture.key == "lamp")
        );
        assert!(matches!(&items.items[2], Item::Surface(surface) if surface.size == Size::Large));
    }

    #[test]
    fn an_item_that_does_not_parse_leaves_the_others() {
        let value = serde_json::json!({"items": [
            {"type": "image", "id": "lamp", "size": "huge", "src": "/tmp/lamp.png"},
            {"type": "card", "id": "t", "title": "Tea"},
            {"type": "dial", "id": "d"},
        ]});
        let (items, skipped) = Items::read(value).unwrap();
        assert!(matches!(items.items.as_slice(), [Item::Card(card)] if card.title == "Tea"));
        assert_eq!(skipped.len(), 2);
        assert!(skipped[0].starts_with("item 1:") && skipped[1].starts_with("item 3:"), "{skipped:?}");
        // Not a list of items at all: nothing.
        assert!(Items::read(serde_json::json!({"items": 5})).is_err());
        assert!(Items::read(serde_json::json!({})).unwrap().0.items.is_empty());
    }

    #[test]
    fn base64_decodes_and_rejects_other_text() {
        assert_eq!(base64("aGVsbG8=").unwrap(), b"hello");
        assert_eq!(base64("aGVs\nbG8").unwrap(), b"hello");
        assert!(base64("not*base64").is_none());
    }

    #[test]
    fn items_belong_to_the_bar_s_chip_owners() {
        assert_eq!(owner_of("media"), "media");
        assert_eq!(owner_of("notifications"), "notifications");
        assert_eq!(owner_of("home/lamp"), "plugin:home");
        assert_eq!(owner_of("home/lamp+"), "plugin:home");
        // The bar's saved order puts a plugin's items before what is playing.
        let saved = vec!["plugin:home".to_string(), "media".to_string()];
        assert_eq!(
            crate::panel::order::arrange(&["media", "plugin:home", "plugin:odoo"], &saved),
            ["plugin:home", "media", "plugin:odoo"]
        );
    }

    #[test]
    fn card_pictures_are_kept_small() {
        let big = (vec![255u8; 400 * 200 * 4], 400, 200);
        let (pixels, width, height) = shrunk(big, CARD_PICTURE_SIDE);
        assert_eq!((width, height), (CARD_PICTURE_SIDE, CARD_PICTURE_SIDE / 2));
        assert_eq!(pixels.len(), (width * height * 4) as usize);
        let small = (vec![9u8; 10 * 20 * 4], 10, 20);
        assert_eq!(shrunk(small.clone(), CARD_PICTURE_SIDE), small);
        let card: crate::panel::block::Card =
            serde_json::from_str(r#"{"id":"song","title":"Song","image":"/tmp/cover.png"}"#).unwrap();
        assert_eq!(card.image.as_deref(), Some("/tmp/cover.png"));
    }

    #[test]
    fn pictures_come_only_from_regular_files_and_data() {
        assert!(picture_bytes("relative.png").is_none());
        assert!(picture_bytes("/dev/zero").is_none());
        assert!(picture_bytes("data:image/png;base64,aGVsbG8=").is_some());
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="20"><rect width="10" height="20" fill="red"/></svg>"#;
        let (_, width, height) = render_svg(svg).unwrap();
        assert_eq!((width, height), (256, 512));
    }

    #[test]
    fn fitting_keeps_the_aspect() {
        let fitted = fit((200.0, 100.0), Rect::new(0.0, 0.0, 100.0, 100.0));
        assert!(fitted.approx_eq(&Rect::new(0.0, 25.0, 100.0, 50.0), 1e-9));
    }
}
