//! The file shelf: files put aside from a drag, to drag out again later.
//!
//! "Keep on a shelf" in the drag reel puts what is dragged on the shelf as
//! one item: a file, or a stack of several. The shelf keeps their paths, not
//! copies. It is a strip at the right edge of the screen, folded to a small
//! tab with the count until the pointer is over it, and only there while it
//! holds something. Dragging an item out offers its files to any program,
//! as a drag the compositor starts itself (`shelf_strip.rs`); the item stays
//! until it is removed. Files that are gone are left out when the shelf is
//! opened, dragged from or listed.
//!
//! This file has what does not need the compositor: the list, the file it
//! is kept in under `$XDG_STATE_HOME/tileception/`, and where the strip's
//! parts are on screen.

use std::path::{Path, PathBuf};

use tileception_core::{Point, Rect};

/// The most items kept: adding another lets the oldest go.
pub const MOST: usize = 12;

/// Files put on the shelf together.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    /// Stays the same while the item is on the shelf, as its place does not.
    pub key: u64,
    pub paths: Vec<PathBuf>,
}

impl Item {
    /// The file's name, or how many there are.
    pub fn label(&self) -> String {
        match self.paths.as_slice() {
            [one] => one.file_name().map_or_else(|| one.display().to_string(), |name| name.to_string_lossy().into()),
            several => format!("{} files", several.len()),
        }
    }
}

/// What is on the shelf, the newest first.
#[derive(Debug, Default)]
pub struct Items {
    list: Vec<Item>,
    next: u64,
}

impl Items {
    pub fn from_lists(lists: Vec<Vec<PathBuf>>) -> Items {
        let mut items = Items::default();
        // Saved newest first: added oldest first, so the order comes back.
        for paths in lists.into_iter().rev() {
            items.add(paths);
        }
        items
    }

    /// Puts files on the shelf as one item, on top. The same files again
    /// move their item to the top instead. Returns the item's key, or None
    /// for no files.
    pub fn add(&mut self, paths: Vec<PathBuf>) -> Option<u64> {
        let mut unique: Vec<PathBuf> = Vec::with_capacity(paths.len());
        for path in paths {
            if !unique.contains(&path) {
                unique.push(path);
            }
        }
        if unique.is_empty() {
            return None;
        }
        let same =
            |item: &Item| item.paths.len() == unique.len() && unique.iter().all(|path| item.paths.contains(path));
        if let Some(place) = self.list.iter().position(same) {
            let item = self.list.remove(place);
            let key = item.key;
            self.list.insert(0, item);
            return Some(key);
        }
        self.next += 1;
        self.list.insert(0, Item { key: self.next, paths: unique });
        self.list.truncate(MOST);
        Some(self.next)
    }

    /// Takes the item at a place, counted from 0 at the top.
    pub fn remove(&mut self, place: usize) -> Option<Item> {
        (place < self.list.len()).then(|| self.list.remove(place))
    }

    pub fn clear(&mut self) {
        self.list.clear();
    }

    pub fn get(&self, place: usize) -> Option<&Item> {
        self.list.get(place)
    }

    pub fn by_key(&self, key: u64) -> Option<&Item> {
        self.list.iter().find(|item| item.key == key)
    }

    pub fn iter(&self) -> impl Iterator<Item = &Item> {
        self.list.iter()
    }

    pub fn len(&self) -> usize {
        self.list.len()
    }

    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    /// Leaves out the files that are gone, and items with none left.
    /// Returns whether anything changed.
    pub fn prune(&mut self, exists: impl Fn(&Path) -> bool) -> bool {
        let before: usize = self.list.iter().map(|item| item.paths.len()).sum();
        for item in &mut self.list {
            item.paths.retain(|path| exists(path));
        }
        self.list.retain(|item| !item.paths.is_empty());
        before != self.list.iter().map(|item| item.paths.len()).sum::<usize>()
    }

    /// The shelf as it is saved: an item's files as `file://` URIs, one per
    /// line, and an empty line between items. URIs keep any file name,
    /// newlines and all.
    pub fn encode(&self) -> String {
        let items: Vec<String> = self
            .list
            .iter()
            .map(|item| item.paths.iter().map(|path| crate::drag::file_uri(path) + "\n").collect())
            .collect();
        items.join("\n")
    }
}

/// The saved shelf's items, from [`Items::encode`]. Lines that are not a
/// local file are skipped.
pub fn decode(text: &str) -> Vec<Vec<PathBuf>> {
    let mut lists = Vec::new();
    let mut current = Vec::new();
    for line in text.lines().map(str::trim) {
        if line.is_empty() {
            if !current.is_empty() {
                lists.push(std::mem::take(&mut current));
            }
        } else if let Some(path) = crate::drag::file_path(line) {
            current.push(path);
        }
    }
    if !current.is_empty() {
        lists.push(current);
    }
    lists
}

/// Where the shelf is kept between sessions.
pub fn saved_path() -> PathBuf {
    let root = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/state"));
    root.join("tileception/shelf")
}

/// What `tileception msg shelf` asks for.
#[derive(Debug, Clone, PartialEq)]
pub enum ShelfCommand {
    List,
    Add(Vec<PathBuf>),
    /// An item's number as listed, from 1.
    Remove(usize),
    Clear,
    /// Drops an item's files at a point on the screen, as dragging it there
    /// would.
    Drop(usize, f64, f64),
}

pub const USAGE: &str = "shelf takes list, add <file>..., remove <n>, clear or drop <n> <x> <y>";

/// The words after `shelf`.
pub fn parse(args: &[&str]) -> Result<ShelfCommand, String> {
    let number = |word: Option<&&str>| -> Result<usize, String> {
        word.and_then(|word| word.parse::<usize>().ok())
            .filter(|number| *number > 0)
            .ok_or_else(|| "shelf: items are numbered from 1, as `shelf` lists them".to_string())
    };
    match args {
        [] | ["list"] => Ok(ShelfCommand::List),
        ["add"] => Err("shelf add needs files (full paths, no spaces)".into()),
        ["add", files @ ..] => Ok(ShelfCommand::Add(files.iter().map(PathBuf::from).collect())),
        ["remove", rest @ ..] if rest.len() == 1 => Ok(ShelfCommand::Remove(number(rest.first())?)),
        ["clear"] => Ok(ShelfCommand::Clear),
        ["drop", item, x_pos, y_pos] => {
            let coordinate = |word: &str| word.parse::<f64>().map_err(|_| format!("shelf drop: {word:?} is no number"));
            Ok(ShelfCommand::Drop(number(Some(item))?, coordinate(x_pos)?, coordinate(y_pos)?))
        }
        _ => Err(USAGE.into()),
    }
}

/// The folded tab's size.
pub const TAB: (f64, f64) = (30.0, 60.0);
const TILE: (f64, f64) = (96.0, 84.0);
const GAP: f64 = 6.0;
const PAD: f64 = 8.0;
/// Room under the tiles for the button that clears the shelf.
const FOOT: f64 = 30.0;
/// From the screen's edge, and from its top and bottom.
const MARGIN: f64 = 8.0;
pub const REMOVE: f64 = 20.0;

/// One item on the strip.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tile {
    pub rect: Rect,
    /// Its round button that takes it off the shelf.
    pub remove: Rect,
}

/// Where the shelf's parts are on a screen.
#[derive(Debug, Clone, PartialEq)]
pub struct Layout {
    /// The tab while folded, or the open strip.
    pub panel: Rect,
    pub open: bool,
    /// The items that fit, from the top.
    pub tiles: Vec<Tile>,
    /// The button that clears the shelf, for two items or more.
    pub clear: Option<Rect>,
}

/// What a point on the shelf is over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hit {
    /// The folded tab.
    Tab,
    /// An item, by its place from the top.
    Item(usize),
    Remove(usize),
    Clear,
    /// The strip between its items.
    Panel,
}

impl Layout {
    /// None for an empty shelf, which is not shown.
    pub fn new(screen: Rect, count: usize, open: bool) -> Option<Layout> {
        if count == 0 {
            return None;
        }
        let centre = screen.y + screen.h / 2.0;
        if !open {
            let panel = Rect::new(screen.right() - TAB.0, centre - TAB.1 / 2.0, TAB.0, TAB.1);
            return Some(Layout { panel, open, tiles: Vec::new(), clear: None });
        }
        let foot = if count > 1 { FOOT + GAP } else { 0.0 };
        let room = (screen.h - 2.0 * MARGIN - 2.0 * PAD - foot + GAP).max(TILE.1 + GAP);
        let shown = count.min(((room / (TILE.1 + GAP)).floor() as usize).max(1));
        let height = 2.0 * PAD + shown as f64 * (TILE.1 + GAP) - GAP + foot;
        let width = TILE.0 + 2.0 * PAD;
        let top = (centre - height / 2.0).max(screen.y + MARGIN);
        let panel = Rect::new(screen.right() - width - MARGIN, top, width, height);
        let tiles = (0..shown)
            .map(|place| {
                let rect = Rect::new(panel.x + PAD, panel.y + PAD + place as f64 * (TILE.1 + GAP), TILE.0, TILE.1);
                let remove = Rect::new(rect.right() - REMOVE - 3.0, rect.y + 3.0, REMOVE, REMOVE);
                Tile { rect, remove }
            })
            .collect();
        let clear = (count > 1).then(|| Rect::new(panel.x + PAD, panel.bottom() - PAD - FOOT, TILE.0, FOOT));
        Some(Layout { panel, open, tiles, clear })
    }

    pub fn hit(&self, point: Point) -> Option<Hit> {
        if !self.panel.contains(point) {
            return None;
        }
        if !self.open {
            return Some(Hit::Tab);
        }
        if self.clear.is_some_and(|clear| clear.contains(point)) {
            return Some(Hit::Clear);
        }
        for (place, tile) in self.tiles.iter().enumerate() {
            if tile.remove.contains(point) {
                return Some(Hit::Remove(place));
            }
            if tile.rect.contains(point) {
                return Some(Hit::Item(place));
            }
        }
        Some(Hit::Panel)
    }

    /// Whether the pointer has left the open strip, with a little room
    /// around it so it does not fold at the slightest slip.
    pub fn left(&self, point: Point) -> bool {
        let slack = Rect::new(self.panel.x - 12.0, self.panel.y - 12.0, self.panel.w + 24.0, self.panel.h + 24.0);
        !slack.contains(point)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "tests unwrap their setup")]
mod tests {
    use super::*;

    fn paths(names: &[&str]) -> Vec<PathBuf> {
        names.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn adding_puts_the_newest_on_top_once() {
        let mut items = Items::default();
        let photo = items.add(paths(&["/p/photo.png"])).unwrap();
        let stack = items.add(paths(&["/d/a.pdf", "/d/b.pdf", "/d/a.pdf"])).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items.get(0).unwrap().paths, paths(&["/d/a.pdf", "/d/b.pdf"]));
        assert_eq!(items.get(0).unwrap().label(), "2 files");
        assert_eq!(items.get(1).unwrap().label(), "photo.png");
        // The same files again move their item up, in any order.
        assert_eq!(items.add(paths(&["/p/photo.png"])), Some(photo));
        assert_eq!(items.get(0).unwrap().key, photo);
        assert_eq!(items.add(paths(&["/d/b.pdf", "/d/a.pdf"])), Some(stack));
        assert_eq!(items.len(), 2);
        assert_eq!(items.add(Vec::new()), None);
    }

    #[test]
    fn the_oldest_goes_when_the_shelf_is_full() {
        let mut items = Items::default();
        for number in 0..=MOST {
            items.add(vec![PathBuf::from(format!("/f/{number}"))]);
        }
        assert_eq!(items.len(), MOST);
        assert!(items.iter().all(|item| item.paths != paths(&["/f/0"])));
        assert_eq!(items.get(0).unwrap().paths, vec![PathBuf::from(format!("/f/{MOST}"))]);
    }

    #[test]
    fn removing_and_clearing() {
        let mut items = Items::default();
        let first = items.add(paths(&["/a"])).unwrap();
        items.add(paths(&["/b"]));
        assert_eq!(items.remove(1).map(|item| item.key), Some(first));
        assert_eq!(items.remove(1), None);
        assert!(items.by_key(first).is_none());
        items.clear();
        assert!(items.is_empty());
    }

    #[test]
    fn files_that_are_gone_are_left_out() {
        let mut items = Items::default();
        items.add(paths(&["/gone"]));
        items.add(paths(&["/here/a", "/gone/b"]));
        let exists = |path: &Path| path.starts_with("/here");
        assert!(items.prune(exists));
        assert_eq!(items.len(), 1);
        assert_eq!(items.get(0).unwrap().paths, paths(&["/here/a"]));
        assert!(!items.prune(exists));
    }

    #[test]
    fn the_saved_shelf_reads_back_in_order() {
        let mut items = Items::default();
        items.add(paths(&["/old/one.txt"]));
        items.add(paths(&["/p/photo #1 (é).png", "/p/line\nbreak.txt"]));
        let text = items.encode();
        assert_eq!(text.lines().filter(|line| line.is_empty()).count(), 1);
        let back = Items::from_lists(decode(&text));
        let lists: Vec<_> = back.iter().map(|item| item.paths.clone()).collect();
        assert_eq!(lists, vec![paths(&["/p/photo #1 (é).png", "/p/line\nbreak.txt"]), paths(&["/old/one.txt"])]);
        // Blank lines around and things that are not local files are skipped.
        assert_eq!(decode("\n\nhttps://example.org/\nfile:///a\n\n\n"), vec![paths(&["/a"])]);
        assert!(decode("").is_empty());
    }

    #[test]
    fn commands_parse() {
        assert_eq!(parse(&[]), Ok(ShelfCommand::List));
        assert_eq!(parse(&["list"]), Ok(ShelfCommand::List));
        assert_eq!(parse(&["add", "/a", "/b"]), Ok(ShelfCommand::Add(paths(&["/a", "/b"]))));
        assert!(parse(&["add"]).is_err());
        assert_eq!(parse(&["remove", "2"]), Ok(ShelfCommand::Remove(2)));
        assert!(parse(&["remove", "0"]).is_err());
        assert!(parse(&["remove"]).is_err());
        assert_eq!(parse(&["clear"]), Ok(ShelfCommand::Clear));
        assert_eq!(parse(&["drop", "1", "300", "200.5"]), Ok(ShelfCommand::Drop(1, 300.0, 200.5)));
        assert!(parse(&["drop", "1", "x", "2"]).is_err());
        assert_eq!(parse(&["frobnicate"]), Err(USAGE.into()));
    }

    #[test]
    fn the_strip_folds_to_a_tab_at_the_right_edge() {
        let screen = Rect::new(0.0, 0.0, 1920.0, 1080.0);
        assert_eq!(Layout::new(screen, 0, true), None);
        let folded = Layout::new(screen, 3, false).unwrap();
        assert_eq!(folded.panel.right(), screen.right());
        assert_eq!(folded.panel.center().y, 540.0);
        assert_eq!(folded.hit(folded.panel.center()), Some(Hit::Tab));
        assert_eq!(folded.hit(Point::new(10.0, 540.0)), None);

        let open = Layout::new(screen, 3, true).unwrap();
        assert_eq!(open.tiles.len(), 3);
        assert!(open.panel.right() <= screen.right());
        assert!((open.panel.center().y - 540.0).abs() < 1.0);
        let tile = open.tiles[1];
        assert_eq!(open.hit(tile.rect.center()), Some(Hit::Item(1)));
        assert_eq!(open.hit(tile.remove.center()), Some(Hit::Remove(1)));
        assert_eq!(open.hit(open.clear.unwrap().center()), Some(Hit::Clear));
        assert_eq!(open.hit(Point::new(open.panel.x + 2.0, open.panel.y + 2.0)), Some(Hit::Panel));
        // Close by, the strip stays open; further away it folds.
        assert!(!open.left(Point::new(open.panel.x - 5.0, open.panel.y + 10.0)));
        assert!(open.left(Point::new(open.panel.x - 40.0, open.panel.y + 10.0)));
        // One item has nothing to clear.
        assert_eq!(Layout::new(screen, 1, true).unwrap().clear, None);
    }

    #[test]
    fn a_short_screen_shows_the_items_that_fit() {
        let screen = Rect::new(0.0, 0.0, 800.0, 300.0);
        let open = Layout::new(screen, MOST, true).unwrap();
        assert!(!open.tiles.is_empty() && open.tiles.len() < MOST);
        assert!(open.panel.bottom() <= screen.bottom());
        assert!(open.tiles.iter().all(|tile| open.panel.contains_rect(&tile.rect)));
    }
}
