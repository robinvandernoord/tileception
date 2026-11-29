//! Where the panels go: columns of rows, like tiles on the desktop, with the
//! desktop's gaps. On a portrait screen the columns become rows.

use tileception_core::{Dir, Rect};

use super::settings::{Panel, Panels};

/// How tall a panel is against the others in its column.
fn weight(panel: Panel) -> f64 {
    match panel {
        Panel::Login => 1.0,
        Panel::Clock => 0.8,
        Panel::Session => 1.0,
        Panel::Motd => 0.6,
        Panel::Accessibility => 0.5,
    }
}

/// Each panel's rectangle inside `area`, `gap` pixels apart and from the edges.
pub fn place(panels: &Panels, area: Rect, gap: f64) -> Vec<(Panel, Rect)> {
    let columns: Vec<&Vec<Panel>> = panels.columns.iter().filter(|column| !column.is_empty()).collect();
    if columns.is_empty() {
        return Vec::new();
    }
    let inner = area.inset(gap);
    // Columns run along the longer side.
    let across = inner.w >= inner.h;
    let ratio = |index: usize| {
        panels.ratios.get(index).copied().filter(|value| *value > 0.0 && value.is_finite()).unwrap_or(1.0)
    };
    let total: f64 = (0..columns.len()).map(ratio).sum();
    let length = if across { inner.w } else { inner.h };
    let free = (length - gap * (columns.len() - 1) as f64).max(0.0);
    let mut out = Vec::new();
    let mut offset = 0.0;
    for (index, column) in columns.iter().enumerate() {
        let size = free * ratio(index) / total;
        let strip = if across {
            Rect::new(inner.x + offset, inner.y, size, inner.h)
        } else {
            Rect::new(inner.x, inner.y + offset, inner.w, size)
        };
        offset += size + gap;
        let weights: f64 = column.iter().map(|panel| weight(*panel)).sum();
        let room = ((if across { strip.h } else { strip.w }) - gap * (column.len() - 1) as f64).max(0.0);
        let mut along = 0.0;
        for panel in column.iter() {
            let size = room * weight(*panel) / weights;
            let rect = if across {
                Rect::new(strip.x, strip.y + along, strip.w, size)
            } else {
                Rect::new(strip.x + along, strip.y, size, strip.h)
            };
            along += size + gap;
            out.push((*panel, rect));
        }
    }
    out
}

/// The panel next to `from` in a direction: the nearest one whose centre
/// lies that way and that overlaps it across the direction.
pub fn neighbour(placed: &[(Panel, Rect)], from: Panel, dir: Dir) -> Option<Panel> {
    let (_, start) = placed.iter().find(|(panel, _)| *panel == from)?;
    let centre = start.center();
    let ahead = |rect: &Rect| {
        let point = rect.center();
        match dir {
            Dir::Left => point.x < centre.x - 1.0,
            Dir::Right => point.x > centre.x + 1.0,
            Dir::Up => point.y < centre.y - 1.0,
            Dir::Down => point.y > centre.y + 1.0,
        }
    };
    let overlaps = |rect: &Rect| match dir {
        Dir::Left | Dir::Right => rect.y < start.bottom() && rect.bottom() > start.y,
        Dir::Up | Dir::Down => rect.x < start.right() && rect.right() > start.x,
    };
    let distance = |rect: &Rect| (rect.center().x - centre.x).hypot(rect.center().y - centre.y);
    placed
        .iter()
        .filter(|(panel, rect)| *panel != from && ahead(rect) && overlaps(rect))
        .min_by(|first, second| distance(&first.1).total_cmp(&distance(&second.1)))
        .map(|(panel, _)| *panel)
}

/// Where things go on a lock screen with rain.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RainLock {
    /// The area the clock is drawn in the rain in, centred in it.
    pub clock: Rect,
    /// The login card under the clock.
    pub login: Rect,
    /// What happened while away, in a strip under the card, when there is
    /// anything to show.
    pub away: Option<Rect>,
}

/// A lock screen with rain in `area`: the clock, the login card of `login`
/// size and the away strip `away` high, one above the other, centred
/// together with as much room above the clock as between it and the card
/// and below everything. The card and the strip lie on the rain's grid of
/// `cell` from `origin`, so their edges follow its cells; `clock_height`
/// says how tall the clock is in an area.
pub fn rain_lock(
    area: Rect,
    origin: (f64, f64),
    cell: f64,
    login: (f64, f64),
    away: Option<f64>,
    clock_height: impl Fn(Rect) -> f64,
) -> RainLock {
    let cell = cell.max(1.0);
    let cells = |length: f64| (length / cell).ceil() * cell;
    let on_grid = |position: f64, start: f64| start + ((position - start) / cell).round() * cell;
    let width = cells(login.0).min(((area.w - 2.0 * cell) / cell).floor().max(1.0) * cell);
    let login_h = cells(login.1);
    let away_h = away.map(cells);
    let below = login_h + away_h.map_or(0.0, |height| cell + height);
    // Three equal spaces: above the clock, between it and the card, and
    // below. The clock's area keeps the room the clock needs to stay as
    // large as it is with everything above the card: in an area only a
    // little taller than the clock, it would be drawn smaller.
    let room = (area.h - below).max(0.0);
    let height = |tall: f64| clock_height(Rect::new(area.x, area.y, area.w, tall));
    let first = height(room);
    let mut need = first;
    while need < room && height(need) < first {
        need += cell;
    }
    let space = ((room - first) / 3.0).min(room - need.min(room)).max(0.0);
    let clock = Rect::new(area.x, area.y, area.w, room - space);
    let left = on_grid(area.x + (area.w - width) / 2.0, origin.0);
    // On the grid, but never up under the bar, nor rounded down past the
    // bottom when there is room above.
    let mut top = on_grid(area.bottom() - space - below, origin.1);
    while top + below > area.bottom() && top - cell >= area.y {
        top -= cell;
    }
    while top < area.y {
        top += cell;
    }
    let login = Rect::new(left, top, width, login_h);
    let away = away_h.map(|height| Rect::new(left, login.bottom() + cell, width, height));
    RainLock { clock, login, away }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(placed: &[(Panel, Rect)], panel: Panel) -> Rect {
        placed.iter().find(|(candidate, _)| *candidate == panel).map(|(_, area)| *area).expect("placed")
    }

    #[test]
    fn landscape_has_columns() {
        let placed = place(&Panels::default(), Rect::new(0.0, 0.0, 1100.0, 600.0), 12.0);
        let (login, clock, session) =
            (rect(&placed, Panel::Login), rect(&placed, Panel::Clock), rect(&placed, Panel::Session));
        assert_eq!((login.x, login.y), (12.0, 12.0));
        assert!((login.w / clock.w - 1.75).abs() < 1e-9);
        assert_eq!(login.h, 600.0 - 24.0);
        assert_eq!(clock.x, session.x);
        assert!((session.y - clock.bottom() - 12.0).abs() < 1e-9);
        assert!((session.bottom() - 588.0).abs() < 1e-9);
        assert!((clock.right() - 1088.0).abs() < 1e-9);
    }

    #[test]
    fn portrait_stacks() {
        let placed = place(&Panels::default(), Rect::new(0.0, 0.0, 600.0, 1100.0), 12.0);
        let (login, clock) = (rect(&placed, Panel::Login), rect(&placed, Panel::Clock));
        assert_eq!(login.w, 600.0 - 24.0);
        assert!(clock.y > login.bottom());
    }

    #[test]
    fn rain_centres_the_clock_and_card_together() {
        let area = Rect::new(0.0, 34.0, 1920.0, 1046.0);
        let clock = |area: Rect| (area.h * 0.6).min(308.0);
        let placed = rain_lock(area, (0.0, 0.0), 22.0, (520.0, 230.0), Some(44.0), clock);
        // On the grid, and as wide and tall as asked in whole cells.
        for edge in [placed.login.x, placed.login.y, placed.login.w, placed.login.h] {
            assert_eq!(edge % 22.0, 0.0, "{placed:?}");
        }
        assert_eq!((placed.login.w, placed.login.h), (528.0, 242.0));
        let away = placed.away.expect("a strip");
        assert_eq!((away.x, away.y, away.w, away.h), (placed.login.x, placed.login.bottom() + 22.0, 528.0, 44.0));
        // Centred across, and the room above the clock, between and below
        // is about the same, give or take a cell.
        assert!((placed.login.x + placed.login.w / 2.0 - 960.0).abs() <= 11.0);
        let above = (placed.clock.h - 308.0) / 2.0;
        let between = placed.login.y - (placed.clock.y + above + 308.0);
        let below = area.bottom() - away.bottom();
        assert!((above - below).abs() <= 22.0 && (between - below).abs() <= 22.0, "{above} {between} {below}");
        // Nothing away: the card alone, still on the grid.
        let alone = rain_lock(area, (0.0, 0.0), 22.0, (520.0, 230.0), None, clock);
        assert!(alone.away.is_none() && alone.login.y > placed.login.y);
        // A clock as large as the room above the card allows stays that
        // large, also where the equal spaces would leave it too little room.
        let stepped = |area: Rect| ((area.h / 22.0).floor() * 0.75 / 7.0).floor() * 7.0 * 22.0;
        let short = Rect::new(0.0, 34.0, 1280.0, 702.0);
        let placed = rain_lock(short, (0.0, 0.0), 22.0, (520.0, 230.0), Some(184.0), stepped);
        let above_card = Rect::new(0.0, 34.0, 1280.0, 702.0 - 242.0 - 22.0 - 198.0);
        assert!(stepped(above_card) > 0.0);
        assert_eq!(stepped(placed.clock), stepped(above_card));
        assert!(placed.clock.bottom() <= placed.login.y + 11.0);
        // Not up under the bar, even with no room to spare.
        let tight = rain_lock(Rect::new(0.0, 34.0, 800.0, 300.0), (0.0, 0.0), 15.0, (480.0, 300.0), None, stepped);
        assert!(tight.login.y >= 34.0, "{tight:?}");
        // Rounded to the grid, it still ends on the screen.
        let snug = rain_lock(Rect::new(0.0, 34.0, 1920.0, 1166.0), (0.0, 0.0), 22.0, (520.0, 900.0), None, stepped);
        assert!(snug.login.bottom() <= 1200.0 && snug.login.y >= 34.0, "{snug:?}");
        // A narrow screen keeps a cell either side.
        let narrow = rain_lock(Rect::new(0.0, 0.0, 400.0, 800.0), (0.0, 0.0), 12.0, (520.0, 230.0), None, clock);
        assert!(narrow.login.x >= 0.0 && narrow.login.right() <= 400.0);
    }

    #[test]
    fn arrows_find_neighbours() {
        let placed = place(&Panels::default(), Rect::new(0.0, 0.0, 1100.0, 600.0), 12.0);
        assert_eq!(neighbour(&placed, Panel::Login, Dir::Right), Some(Panel::Session));
        assert_eq!(neighbour(&placed, Panel::Clock, Dir::Down), Some(Panel::Session));
        assert_eq!(neighbour(&placed, Panel::Session, Dir::Up), Some(Panel::Clock));
        assert_eq!(neighbour(&placed, Panel::Session, Dir::Left), Some(Panel::Login));
        assert_eq!(neighbour(&placed, Panel::Login, Dir::Left), None);
        assert_eq!(neighbour(&placed, Panel::Login, Dir::Up), None);
    }
}
