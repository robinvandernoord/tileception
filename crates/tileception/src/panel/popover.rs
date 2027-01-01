//! Bar chip popovers for both built-in and plugin chips. Content uses the
//! panel block format ([`super::block::BarChip::popover`]) and shares panel
//! layout, rendering and interaction code; only the outer frame differs,
//! animating out from the chip. Press Tab, Shift+Tab or the arrow keys to
//! move between controls, Enter to activate the selected (or primary)
//! control, Space to activate the selected control, and Escape to close.

use std::collections::BTreeMap;

use smithay::input::keyboard::keysyms;
use tileception_core::{Point, Rect};

use super::{
    BlockKey, BlockLayout, Builtin, PanelLayout, Spot,
    block::{Block, Item},
};
use crate::{
    Tileception,
    bar::Zoom,
    config::Mods,
    plugins::ActionKind,
    ui::{Painter, PointerTarget},
};

/// A popover's width and inset unless its block says otherwise.
const WIDTH: f64 = 360.0;
const INSET: f64 = 14.0;
/// The header, without and with a line under it, and the footer.
const HEADER: f64 = 46.0;
const LIST_HEADER: f64 = 52.0;
const FOOTER: f64 = 38.0;

/// Which popover is open, kept while it zooms closed, and the control
/// chosen with the keyboard.
#[derive(Default)]
pub(crate) struct ChipPopover {
    pub(crate) zoom: Zoom,
    pub(super) key: Option<BlockKey>,
    focus: Focus,
    /// The list chosen from last; its chosen row stays lit while Tab is on
    /// a button.
    list: Option<String>,
    /// Each list's chosen row.
    selected: BTreeMap<String, ChosenRow>,
    /// Dead keys typed into a field, as every field composes them.
    compose: Option<smithay::input::keyboard::xkb::compose::State>,
    /// The field pressed, where a drag selects until the button comes up.
    field_drag: Option<(BlockKey, String)>,
}

#[derive(Default, Clone, PartialEq)]
enum Focus {
    /// Nothing chosen: Enter runs the main control.
    #[default]
    Default,
    /// A control, by what it is: the ones around it come and go as the
    /// block changes.
    Control(Identity),
    /// The chosen row of the list chosen from last.
    List,
    /// The chosen control went away; the next key chooses again.
    Unselected,
}

/// A list's chosen row. One with an `id` is followed by it when the list is
/// sorted anew, and nothing is chosen once it is gone.
#[derive(Debug)]
struct ChosenRow {
    /// Its place in the whole list, when it was chosen.
    row: usize,
    key: String,
}

impl ChosenRow {
    /// Where it is in a list whose rows have these `id`s now.
    fn find(&self, keys: &[String]) -> Option<usize> {
        match keys.get(self.row) {
            _ if self.key.is_empty() => Some(self.nearest(keys.len())),
            Some(key) if *key == self.key => Some(self.row),
            _ => keys.iter().position(|key| *key == self.key),
        }
    }

    /// The place closest to where it was, in a list of `total` rows.
    fn nearest(&self, total: usize) -> usize {
        self.row.min(total.saturating_sub(1))
    }
}

/// One of the popover's lists as laid out: whose, which group, where its window
/// is in the whole list, and the rows shown with their places.
struct ListAt {
    key: BlockKey,
    group: String,
    first: usize,
    visible: usize,
    total: usize,
    keys: Vec<String>,
    rows: Vec<(super::block::Row, Rect)>,
}

/// What tells a control from the others of its popover.
#[derive(Debug, Clone, PartialEq)]
struct Identity {
    /// Its part of the block, with the `id` (or title) it has there.
    place: String,
    /// How many controls before it have the same place.
    nth: usize,
    action: ActionKind,
    /// Its place alone says which it is, whatever it does now: a month's
    /// arrow, whose action follows the month, or the switch of a row with an
    /// `id`. Other controls in the same place can be different ones.
    lasting: bool,
}

impl Identity {
    /// Where this control is among `now`, the popover's controls after a
    /// change: the same one, else a lasting one in its place, else one that
    /// does the same. Never one that does something else.
    fn find(&self, now: &[&Identity]) -> Option<usize> {
        let alone = || {
            let mut there = now.iter().enumerate().filter(|(_, other)| other.place == self.place);
            there.next().filter(|_| self.nth == 0 && there.next().is_none()).map(|(index, _)| index)
        };
        now.iter()
            .position(|other| *other == self)
            .or_else(|| now.iter().position(|other| other.place == self.place && other.action == self.action))
            .or_else(|| self.lasting.then(alone).flatten())
            .or_else(|| now.iter().position(|other| other.action == self.action))
    }
}

/// A control the keyboard can reach: where it is, what it is and whether
/// it is the block's main one.
struct Control {
    rect: Rect,
    identity: Identity,
    primary: bool,
    /// One of a row of buttons sharing the width.
    in_row: bool,
}

impl Tileception {
    /// The popover block of a plugin's chip, by the chip's place among the
    /// bar's plugin chips.
    pub(crate) fn chip_popover_block(&self, plugin: &str, chip: usize) -> Option<&Block> {
        self.plugin_chips()
            .get(chip)
            .filter(|(owner, _)| *owner == plugin)
            .and_then(|(_, chip)| chip.popover.as_deref())
    }

    /// Tileception's own popover blocks, described afresh from its state.
    pub(crate) fn builtin_block(&self, builtin: Builtin) -> Option<Block> {
        match builtin {
            Builtin::Updates => self.updates_available().then(|| self.updates_block()),
            Builtin::Calendar => self.calendar_block(),
            Builtin::Network => self.network_block(),
            Builtin::Agents => self.computer_agents_block(),
        }
    }

    /// A tool of one of Tileception's own blocks.
    pub(crate) fn builtin_tool(&mut self, builtin: Builtin, name: &str, arguments: &serde_json::Value) {
        match builtin {
            Builtin::Updates => self.updates_tool(name),
            Builtin::Calendar => self.calendar_tool(name, arguments),
            Builtin::Network => self.network_tool(name, arguments),
            Builtin::Agents => self.computer_agents_tool(name, arguments),
        }
        self.schedule_render();
    }

    pub(crate) fn chip_popover_open(&self) -> bool {
        self.panel.popover.zoom.open
    }

    /// The block the open popover shows.
    pub(crate) fn open_popover_key(&self) -> Option<&BlockKey> {
        self.panel.popover.key.as_ref().filter(|_| self.chip_popover_open())
    }

    /// Whether this block's popover is the one open.
    pub(crate) fn popover_shows(&self, key: &BlockKey) -> bool {
        self.chip_popover_open() && self.panel.popover.key.as_ref() == Some(key)
    }

    /// Whether the popover of this plugin chip is the one open.
    pub(crate) fn chip_popover_shows(&self, chip: usize) -> bool {
        self.chip_popover_open() && self.panel.popover.key.as_ref().is_some_and(|key| key.spot == Spot::Chip(chip))
    }

    /// Opens a plugin chip's popover, or closes it when it is the one open.
    pub(crate) fn toggle_chip_popover(&mut self, plugin: &str, chip: usize) {
        self.toggle_popover(BlockKey { plugin: plugin.into(), spot: Spot::Chip(chip) });
    }

    /// Opens a block's popover, closing the bar's other cards, or closes it
    /// when it is the one open.
    pub(crate) fn toggle_popover(&mut self, key: BlockKey) {
        if self.popover_shows(&key) {
            self.close_chip_popover();
            return;
        }
        if self.is_locked() || self.block(&key).is_none() {
            return;
        }
        self.close_calendar();
        self.close_tray();
        self.close_minimap();
        self.close_network();
        // Another popover in its place forgets what its fields held, too.
        self.close_chip_popover();
        let duration = self.card_zoom();
        let popover = &mut self.panel.popover;
        popover.key = Some(key);
        popover.focus = Focus::Default;
        popover.zoom.set(true, duration);
        popover.list = None;
        popover.selected.clear();
        // Lists start with their first row chosen, from their top; the
        // first list has the keyboard.
        for list in self.popover_lists().iter().rev() {
            self.choose_row(list, 0);
        }
        // A field in it takes the keyboard from the window.
        self.force_keyboard_focus_sync();
        self.schedule_render();
    }

    /// Zooms the popover back into its chip, forgetting what its fields
    /// held. Returns whether it was open.
    pub(crate) fn close_chip_popover(&mut self) -> bool {
        let closed = self.panel.popover.zoom.set(false, self.card_zoom());
        if closed {
            if let Some(key) = self.panel.popover.key.clone() {
                self.panel.fields.retain(|(owner, _), _| *owner != key);
            }
            self.panel.popover.focus = Focus::Default;
            self.panel.popover.field_drag = None;
            self.force_keyboard_focus_sync();
            self.schedule_render();
        }
        closed
    }

    /// Closes the popover if it is this block's. Returns whether it was.
    pub(crate) fn close_popover_of(&mut self, key: &BlockKey) -> bool {
        self.popover_shows(key) && self.close_chip_popover()
    }

    /// What the popover shows changed: one whose chip or block is gone
    /// closes, and a chosen control that went away is let go.
    pub(crate) fn chip_popover_changed(&mut self) {
        let gone = self.panel.popover.key.as_ref().is_some_and(|key| self.block(key).is_none());
        if gone && self.close_chip_popover() {
            tracing::debug!("closed a popover: its chip or block went away");
        }
        match self.panel.popover.focus {
            // A field that appears takes the keyboard.
            Focus::Control(_) if self.popover_field().is_some() => self.rest_popover_focus(),
            Focus::Control(_) => {
                // What it is now, or nothing: never what took its place.
                let mut controls = self.popover_controls();
                self.panel.popover.focus = match self.chosen_control(&controls) {
                    Some(index) => Focus::Control(controls.swap_remove(index).identity),
                    None => Focus::Unselected,
                };
            }
            // A list that made way for a field comes back after it.
            Focus::List if self.popover_field().is_none() => {
                let lists = self.popover_lists();
                let popover = &self.panel.popover;
                let held = lists.iter().find(|list| popover.list.as_ref() == Some(&list.group));
                let chosen = held.and_then(|list| popover.selected.get(&list.group));
                match (held, chosen.map(|chosen| (chosen.row, held.and_then(|list| chosen.find(&list.keys))))) {
                    // Sorted elsewhere: it stays chosen, and in view.
                    (Some(list), Some((before, Some(row)))) if row != before => self.choose_row(list, row),
                    (Some(_), _) => {}
                    // Never another list's row in its place.
                    (None, _) => self.panel.popover.focus = Focus::Unselected,
                }
            }
            _ => {}
        }
    }

    /// Where the keyboard goes once a field that has it is gone: back to
    /// the row chosen in the list, if there was one.
    fn rest_popover_focus(&mut self) {
        let popover = &mut self.panel.popover;
        popover.focus = if popover.list.is_some() { Focus::List } else { Focus::Default };
    }

    /// Which of `controls` is the one chosen with the keyboard.
    fn chosen_control(&self, controls: &[Control]) -> Option<usize> {
        let Focus::Control(chosen) = &self.panel.popover.focus else { return None };
        chosen.find(&controls.iter().map(|control| &control.identity).collect::<Vec<_>>())
    }

    /// Where the open popover's chip is.
    fn popover_anchor(&self, key: &BlockKey) -> Option<Rect> {
        match key.spot {
            Spot::Panel => None,
            Spot::Chip(chip) => self.plugin_chip_rect(chip),
            Spot::Builtin(Builtin::Updates) => Some(self.updates_chip_rect()),
            Spot::Builtin(Builtin::Calendar) => Some(self.clock_rect()),
            Spot::Builtin(Builtin::Network) => Some(self.network_anchor()),
            Spot::Builtin(Builtin::Agents) => Some(self.computer_chip_rect()),
        }
    }

    /// The card at its full size and the block laid out in it; none while
    /// the chip is not in the bar.
    pub(crate) fn chip_popover_layout(&self) -> Option<(Rect, PanelLayout)> {
        let key = self.panel.popover.key.as_ref()?;
        let block = self.block(key)?;
        let anchor = self.popover_anchor(key)?;
        let width = block.width.unwrap_or(WIDTH).clamp(200.0, 640.0);
        let measured = self.popover_block_layout(key, &block, Rect::new(0.0, 0.0, width, 0.0));
        let card = self.bar_card(anchor, width, measured.rect.h);
        let mut laid = self.popover_block_layout(key, &block, card);
        let bottom = card.bottom() - laid.footer.as_ref().map_or(8.0, |_| 0.0);
        let shown: Vec<usize> = laid.lists.iter().map(|list| list.visible).collect();
        clip(&mut laid, bottom);
        let fewer: Vec<(String, usize)> = laid
            .lists
            .iter()
            .zip(shown)
            .filter(|(list, shown)| list.visible < *shown)
            .map(|(list, _)| (list.group.clone(), list.visible.max(1)))
            .collect();
        if !fewer.is_empty() {
            // Laid out again showing the rows that fit, so the list scrolls
            // as far as its last row.
            let mut block = Block::clone(&block);
            for view in &mut block.views {
                show_fewer(&mut view.items, &fewer, &mut Vec::new());
            }
            laid = self.popover_block_layout(key, &block, card);
            clip(&mut laid, bottom);
        }
        Some((card, PanelLayout { rect: laid.rect, blocks: vec![laid] }))
    }

    /// A block laid out as a popover in `card`: its header (a list's, with a
    /// line under it, when the block has `rule`), its items with the shared
    /// item layout, and the footer at the card's bottom. The rect's height
    /// is how tall the card wants to be.
    fn popover_block_layout(&self, key: &BlockKey, block: &Block, card: Rect) -> BlockLayout {
        let inset = block.inset.unwrap_or(INSET).clamp(0.0, card.w / 4.0);
        let inner = Rect::new(card.x + inset, card.y, card.w - 2.0 * inset, 0.0);
        let headless = block.title.is_empty() && block.icon.is_none() && block.buttons.is_empty();
        let (header, mut cursor) = match () {
            _ if headless => (Rect::new(inner.x, card.y, inner.w, 0.0), card.y + 8.0),
            _ if block.rule => (Rect::new(inner.x, card.y, inner.w, LIST_HEADER), card.y + LIST_HEADER),
            _ => (Rect::new(inner.x, card.y + 8.0, inner.w, HEADER), card.y + 8.0 + HEADER),
        };
        let mut laid = self.panel_block_layout(key, &Block::default(), card.x, card.y, card.w);
        laid.header = header;
        laid.folded = false;
        laid.rect = card;
        if block.rule && !headless {
            laid.rules.push(Rect::new(inner.x, card.y + LIST_HEADER - 1.0, inner.w, 1.0));
        }
        let mut right = header.right();
        if block.switch.is_some() {
            laid.switch = Some(Rect::new(right - 40.0, header.y + (header.h - 20.0) / 2.0, 36.0, 20.0));
            right -= 48.0;
        }
        let label = crate::ui::Style::new(self.theme.font_size * 0.86, self.theme.text);
        for button in block.buttons.iter().rev() {
            let width = match button.icon.as_deref().and_then(crate::ui::glyph::named) {
                Some(_) => 28.0,
                None => (self.bar_measure(&button.title, label, 200.0) + 28.0).max(64.0),
            };
            right -= width;
            laid.header_buttons.insert(0, Rect::new(right, header.y + 8.0, width, 28.0));
            right -= 6.0;
        }
        if block.views.len() > 1 {
            let tab_w = 52.0;
            let start = right - tab_w * block.views.len() as f64;
            laid.tabs = (0..block.views.len())
                .map(|index| Rect::new(start + tab_w * index as f64, header.y + 8.0, tab_w, 28.0))
                .collect();
        }
        if block.notice.is_some() {
            laid.notice = Some(Rect::new(inner.x, cursor, inner.w, 24.0));
            cursor += 30.0;
        } else {
            let state = self.panel.blocks.get(key);
            let view = state.map_or(0, |state| state.view).min(block.views.len().saturating_sub(1));
            if let Some(view) = block.views.get(view) {
                for item in &view.items {
                    self.panel_item_layout(key, item, inner, &mut cursor, &mut laid);
                }
            }
        }
        let mut height = cursor - card.y + 8.0;
        if let Some(footer) = &block.footer {
            height = cursor - card.y + FOOTER;
            let wanted = height.max(block.min_height.unwrap_or(0.0));
            let top = (card.y + wanted.max(card.h) - FOOTER).max(cursor);
            let rect = Rect::new(inner.x, top, inner.w, FOOTER);
            let mut right = rect.right();
            let mut actions: Vec<Rect> = footer
                .actions
                .iter()
                .rev()
                .map(|action| {
                    let width = (self.bar_measure(&action.title, label, 200.0) + 28.0).max(84.0);
                    right -= width;
                    let placed = Rect::new(right, rect.y + 5.0, width, 28.0);
                    right -= 6.0;
                    placed
                })
                .collect();
            actions.reverse();
            laid.footer = Some((rect, actions));
        }
        laid.rect.h = height.max(block.min_height.unwrap_or(0.0));
        laid
    }

    /// A popover's header: its title (smaller for a list's), the summary
    /// after it, its buttons and its switch.
    pub(super) fn popover_draw_header(
        &self,
        painter: &mut Painter,
        block: &Block,
        laid: &BlockLayout,
        pointer: Point,
        focus: Option<Rect>,
    ) {
        use crate::ui::{Button, Look, Style, glyph};
        let theme = &self.theme;
        let header = laid.header;
        if header.h <= 0.0 {
            return;
        }
        let mut left = header.x + if block.rule { 6.0 } else { 0.0 };
        if let Some(name) = block.icon.as_deref().and_then(glyph::named) {
            painter.glyph(name, Rect::new(left, header.y, 20.0, header.h), 16, theme.accent);
            left += 28.0;
        }
        let controls = laid.tabs.first().or(laid.header_buttons.first()).or(laid.switch.as_ref());
        let right = controls.map_or(header.right(), |control| control.x) - 8.0;
        let (size, summary_size, lift) = if block.rule { (1.05, 0.88, 0.0) } else { (1.2, 0.84, 2.0) };
        let title = Style::new(theme.font_size * size, theme.text).bold();
        let (title_w, _) =
            painter.text(&block.title, Rect::new(left, header.y, (right - left).max(1.0), header.h), title);
        let summary_x = left + title_w + 10.0;
        painter.text(
            &block.summary,
            Rect::new(summary_x, header.y + lift, (right - summary_x).max(1.0), header.h),
            Style::new(theme.font_size * summary_size, theme.muted),
        );
        for (button, rect) in block.buttons.iter().zip(&laid.header_buttons) {
            let usable = button.enabled && button.action.is_some();
            let drawn = match button.icon.as_deref().and_then(glyph::named) {
                Some(name) => Button::glyph(name, Look::Quiet),
                None => Button::new(&button.title, Look::Quiet),
            };
            painter.button(
                *rect,
                drawn.enabled(usable).focused(focus == Some(*rect)),
                usable && rect.contains(pointer),
            );
        }
        if let (Some(rect), Some(switch)) = (laid.switch, &block.switch) {
            super::draw_switch(painter, rect, switch.checked, switch.pending, switch.action.is_some());
        }
        for (index, (rect, view)) in laid.tabs.iter().zip(&block.views).enumerate() {
            let chosen = self.panel.blocks.get(&laid.key).map_or(0, |state| state.view) == index;
            let colour = if chosen { theme.text } else { theme.muted };
            painter.text(
                &view.title,
                *rect,
                Style::new(theme.font_size * 0.82, colour).align(crate::ui::Align::Centre),
            );
        }
    }

    /// A popover's footer at its bottom: a line, what is happening (in the
    /// danger colour when not `good`) and its buttons.
    pub(super) fn popover_draw_footer(
        &self,
        painter: &mut Painter,
        block: &Block,
        laid: &BlockLayout,
        pointer: Point,
        focus: Option<Rect>,
    ) {
        use crate::ui::{Button, Style};
        let theme = &self.theme;
        let (Some((rect, actions)), Some(footer)) = (&laid.footer, &block.footer) else { return };
        painter.fill(Rect::new(rect.x, rect.y, rect.w, 1.0), theme.border, 0.0);
        let text_right = actions.first().map_or(rect.right(), |first| first.x - 8.0);
        let colour = if footer.good { theme.muted } else { theme.danger };
        painter.text(
            &footer.text,
            Rect::new(rect.x + 4.0, rect.y, (text_right - rect.x - 4.0).max(1.0), rect.h),
            Style::new(theme.font_size * 0.8, colour),
        );
        for (action, place) in footer.actions.iter().zip(actions) {
            let usable = action.enabled && action.action.is_some();
            let look = super::button_look(action.primary, action.warning, crate::ui::Look::Plain);
            let drawn = Button::new(&action.title, look).enabled(usable).focused(focus == Some(*place));
            painter.button(*place, drawn, usable && place.contains(pointer));
        }
    }

    /// The popover's lists, as laid out now. They are chosen from the same
    /// way when all their rows show and there is nothing to scroll.
    fn popover_lists(&self) -> Vec<ListAt> {
        let Some((_, layout)) = self.chip_popover_layout() else { return Vec::new() };
        let Some(laid) = layout.blocks.first() else { return Vec::new() };
        let lists = laid.lists.iter().map(|list| ListAt {
            key: laid.key.clone(),
            group: list.group.clone(),
            first: list.first,
            visible: list.visible,
            total: list.total,
            keys: list.keys.clone(),
            rows: laid.rows[list.rows.clone()].iter().map(|(row, row_layout)| (row.clone(), row_layout.rect)).collect(),
        });
        lists.collect()
    }

    /// Gives the keyboard to a row of a list, scrolling it into view.
    fn choose_row(&mut self, list: &ListAt, row: usize) {
        let first = if row < list.first {
            row
        } else if row >= list.first + list.visible {
            row + 1 - list.visible
        } else {
            list.first
        };
        self.panel.blocks.entry(list.key.clone()).or_default().scrolled.insert(list.group.clone(), first);
        let popover = &mut self.panel.popover;
        let key = list.keys.get(row).cloned().unwrap_or_default();
        popover.selected.insert(list.group.clone(), ChosenRow { row, key });
        popover.list = Some(list.group.clone());
        popover.focus = Focus::List;
    }

    /// Chooses the row of a list that was clicked, so the keyboard goes on
    /// from there.
    pub(super) fn popover_choose_at(&mut self, point: Point) {
        let lists = self.popover_lists();
        let clicked = lists.iter().find_map(|list| {
            let shown = list.rows.iter().position(|(_, rect)| rect.contains(point))?;
            Some((list, list.first + shown))
        });
        if let Some((list, row)) = clicked {
            self.choose_row(list, row);
        }
    }

    pub(crate) fn chip_popover_contains(&self, point: Point) -> bool {
        self.chip_popover_layout().is_some_and(|(card, _)| card.contains(point))
    }

    pub(crate) fn chip_popover_target(&self, point: Point) -> Option<PointerTarget> {
        let (_, layout) = self.chip_popover_layout()?;
        self.panel_pointer_target(&layout, point)
    }

    /// Controls the keyboard reaches, top to bottom and left to right: header
    /// buttons, card buttons, month arrows, button rows, row actions, buttons
    /// and switches, and footer actions.
    fn popover_controls(&self) -> Vec<Control> {
        fn name<'a>(key: &'a str, title: &'a str) -> &'a str {
            if key.is_empty() { title } else { key }
        }
        let Some((_, layout)) = self.chip_popover_layout() else { return Vec::new() };
        let mut controls = Vec::new();
        for laid in &layout.blocks {
            let Some(block) = self.block(&laid.key) else { continue };
            let in_rows: Vec<Rect> = laid.button_rows.iter().flat_map(|(_, rects)| rects.iter().copied()).collect();
            let mut add = |place: String,
                           rect: Rect,
                           enabled: bool,
                           action: &Option<ActionKind>,
                           primary: bool,
                           lasting: bool| {
                if let (true, Some(action)) = (enabled, action) {
                    let nth = controls.iter().filter(|control: &&Control| control.identity.place == place).count();
                    let identity = Identity { place, nth, action: action.clone(), lasting };
                    controls.push(Control { rect, identity, primary, in_row: in_rows.contains(&rect) });
                }
            };
            for (button, rect) in block.buttons.iter().zip(&laid.header_buttons) {
                add(format!("header {}", button.title), *rect, button.enabled, &button.action, button.primary, false);
            }
            if block.notice.is_some() {
                continue;
            }
            for (card, card_layout) in &laid.cards {
                for (button, rect) in card.buttons.iter().zip(&card_layout.buttons) {
                    let place = format!("card {} {}", name(&card.key, &card.title), button.title);
                    add(place, *rect, card.enabled && button.enabled, &button.action, button.primary, false);
                }
            }
            for (month, month_layout) in &laid.months {
                add(format!("previous {}", month.key), month_layout.previous, true, &month.previous, false, true);
                add(format!("next {}", month.key), month_layout.next, true, &month.next, false, true);
            }
            let listed: Vec<usize> = laid.lists.iter().flat_map(|list| list.rows.clone()).collect();
            for (buttons, rects) in &laid.button_rows {
                for (action, rect) in buttons.buttons.iter().zip(rects) {
                    add(
                        format!("button {}", action.title),
                        *rect,
                        action.enabled,
                        &action.action,
                        action.primary,
                        false,
                    );
                }
            }
            for (index, (row, row_layout)) in laid.rows.iter().enumerate() {
                let row_name = name(&row.key, &row.title);
                // A list's rows are chosen with the arrows, as one stop.
                if !listed.contains(&index) {
                    add(
                        format!("row {row_name}"),
                        row_layout.rect,
                        row.enabled,
                        &row.action,
                        false,
                        !row.key.is_empty(),
                    );
                }
                for (button, rect) in row.buttons.iter().zip(&row_layout.buttons) {
                    let place = format!("row {row_name} button {}", button.title);
                    add(place, *rect, row.enabled && button.enabled, &button.action, button.primary, false);
                }
                if let (Some(rect), Some(switch)) = (row_layout.switch, &row.switch) {
                    add(
                        format!("row {row_name} switch"),
                        rect,
                        row.enabled,
                        &switch.action,
                        false,
                        !row.key.is_empty(),
                    );
                }
            }
            if let (Some((_, rects)), Some(footer)) = (&laid.footer, &block.footer) {
                for (action, rect) in footer.actions.iter().zip(rects) {
                    add(
                        format!("footer {}", action.title),
                        *rect,
                        action.enabled,
                        &action.action,
                        action.primary,
                        false,
                    );
                }
            }
        }
        controls
    }

    /// Keys while a popover is open. Returns whether the key was its.
    pub(crate) fn chip_popover_key(&mut self, sym: u32, mods: Mods) -> bool {
        if !self.chip_popover_open() || mods.logo {
            return false;
        }
        let Some(key) = self.panel.popover.key.clone() else { return false };
        // A field has the keyboard while it is shown, its shortcuts too.
        if self.popover_field_key(sym, mods) {
            self.schedule_render();
            return true;
        }
        if mods.ctrl || mods.alt {
            return false;
        }
        if self.popover_list_key(&key, sym, mods) {
            self.schedule_render();
            return true;
        }
        let controls = self.popover_controls();
        let focus = self.chosen_control(&controls);
        // Enter's control before any is chosen: the main one, else the
        // first of a row of buttons.
        let primary = controls
            .iter()
            .position(|control| control.primary)
            .or_else(|| controls.iter().position(|control| control.in_row));
        let backward = matches!(sym, keysyms::KEY_ISO_Left_Tab | keysyms::KEY_Left | keysyms::KEY_Up)
            || sym == keysyms::KEY_Tab && mods.shift;
        match sym {
            keysyms::KEY_Escape if !mods.shift => {
                self.close_chip_popover();
            }
            keysyms::KEY_Return | keysyms::KEY_KP_Enter | keysyms::KEY_space => {
                let chosen = match (sym, &self.panel.popover.focus) {
                    (keysyms::KEY_space, _) => focus,
                    (_, Focus::Default) => primary,
                    _ => focus,
                };
                if let Some(control) = chosen.and_then(|index| controls.get(index)) {
                    let action = control.identity.action.clone();
                    if !matches!(action, ActionKind::Tool { .. } | ActionKind::Copy { .. }) {
                        self.close_chip_popover();
                    }
                    self.block_action(&key, action);
                }
            }
            keysyms::KEY_Tab
            | keysyms::KEY_ISO_Left_Tab
            | keysyms::KEY_Left
            | keysyms::KEY_Right
            | keysyms::KEY_Up
            | keysyms::KEY_Down => {
                if controls.is_empty() {
                    return true;
                }
                // The first move shows where Enter goes; the next ones step.
                let count = controls.len();
                let index = match focus {
                    None => primary.unwrap_or(0),
                    Some(index) if backward => (index + count - 1) % count,
                    Some(index) => (index + 1) % count,
                };
                self.panel.popover.focus = Focus::Control(controls[index].identity.clone());
            }
            _ => return false,
        }
        self.schedule_render();
        true
    }

    /// Handles keyboard navigation for scrollable popover lists. Use arrows,
    /// Page Up/Down, Home or End to move through the list, Enter to activate
    /// the selected row (or its first button), and Tab to cycle to the next
    /// list and then other controls. Returns `true` if the key was handled.
    fn popover_list_key(&mut self, key: &BlockKey, sym: u32, mods: Mods) -> bool {
        let lists = self.popover_lists();
        if lists.is_empty() {
            return false;
        }
        let popover = &self.panel.popover;
        // None when the list chosen from last is gone.
        let current = match &popover.list {
            Some(group) => lists.iter().position(|list| list.group == *group),
            None => Some(0),
        };
        let held = popover.focus == Focus::List && current.is_some();
        // A list's chosen row, or the one to choose instead of it.
        let chosen_row = |popover: &ChipPopover, list: &ListAt| match popover.selected.get(&list.group) {
            Some(chosen) => chosen.find(&list.keys).ok_or(chosen.nearest(list.total)),
            None => Ok(0),
        };
        let moves = matches!(
            sym,
            keysyms::KEY_Up
                | keysyms::KEY_Down
                | keysyms::KEY_Page_Up
                | keysyms::KEY_Page_Down
                | keysyms::KEY_Home
                | keysyms::KEY_End
        );
        let tab = matches!(sym, keysyms::KEY_Tab | keysyms::KEY_ISO_Left_Tab);
        let back = sym == keysyms::KEY_ISO_Left_Tab || mods.shift;
        let controls = self.popover_controls();
        let chosen = self.chosen_control(&controls);
        // The arrows move in the list from a button, too.
        if !held && !moves {
            // Past the last control, or before the first, is a list.
            let leaves = match chosen {
                Some(control) if back => control == 0,
                Some(control) => control + 1 >= controls.len(),
                None => controls.is_empty(),
            };
            let next = if back { lists.last() } else { lists.first() };
            if let Some(next) = next.filter(|_| tab && leaves) {
                let (Ok(row) | Err(row)) = chosen_row(&self.panel.popover, next);
                self.choose_row(next, row);
                return true;
            }
            return false;
        }
        let Some(list) = lists.get(current.unwrap_or(0)) else { return false };
        let index = match chosen_row(&self.panel.popover, list) {
            Ok(index) if current.is_some() => index,
            // What was chosen is gone: the arrows choose again, and nothing
            // runs before that.
            Ok(row) | Err(row) if moves => {
                self.choose_row(list, row);
                return true;
            }
            Ok(_) | Err(_) if matches!(sym, keysyms::KEY_Return | keysyms::KEY_KP_Enter) => return true,
            Ok(row) | Err(row) => row,
        };
        let last = list.total.saturating_sub(1);
        let chosen = match sym {
            keysyms::KEY_Up => index.saturating_sub(1),
            keysyms::KEY_Down => (index + 1).min(last),
            keysyms::KEY_Page_Up => index.saturating_sub(list.visible),
            keysyms::KEY_Page_Down => (index + list.visible).min(last),
            keysyms::KEY_Home => 0,
            keysyms::KEY_End => last,
            keysyms::KEY_Tab | keysyms::KEY_ISO_Left_Tab => {
                // The list beside it, else the controls, else round again.
                let beside = current.and_then(|current| if back { current.checked_sub(1) } else { Some(current + 1) });
                let control = if back { controls.last() } else { controls.first() };
                let round = if back { lists.last() } else { lists.first() };
                let beside = beside.and_then(|beside| lists.get(beside));
                match (beside, control) {
                    (None, Some(control)) => self.panel.popover.focus = Focus::Control(control.identity.clone()),
                    (beside, _) => {
                        if let Some(next) = beside.or(round) {
                            let (Ok(row) | Err(row)) = chosen_row(&self.panel.popover, next);
                            self.choose_row(next, row);
                        }
                    }
                }
                return true;
            }
            keysyms::KEY_Return | keysyms::KEY_KP_Enter => {
                let row =
                    index.checked_sub(list.first).and_then(|shown| list.rows.get(shown)).map(|(row, _)| row.clone());
                if row.is_none() {
                    // Scrolled out of view: shown before it runs.
                    self.choose_row(list, index);
                }
                let action = row.filter(|row| row.enabled).and_then(|row| {
                    row.action.clone().or_else(|| {
                        row.buttons.iter().find(|button| button.enabled).and_then(|button| button.action.clone())
                    })
                });
                if let Some(action) = action {
                    self.block_action(key, action);
                }
                return true;
            }
            keysyms::KEY_Escape => {
                self.close_chip_popover();
                return true;
            }
            _ => return moves,
        };
        self.choose_row(list, chosen);
        true
    }

    /// Handles the scroll wheel over a popover: turns a month or scrolls a
    /// list. Returns whether the popover took it.
    pub(crate) fn chip_popover_scroll(&mut self, down: bool) -> bool {
        let point = Point::new(self.pointer.x, self.pointer.y);
        let Some((card, layout)) = self.chip_popover_layout() else { return false };
        if !card.contains(point) {
            return false;
        }
        if self.panel_level_scroll(&layout, point, if down { 1.0 } else { -1.0 }, true) {
            return true;
        }
        let turn = layout.blocks.iter().find_map(|laid| {
            let (month, _) = laid.months.iter().find(|(_, month_layout)| month_layout.rect.contains(point))?;
            let action = if down { month.next.clone() } else { month.previous.clone() }?;
            Some((laid.key.clone(), action))
        });
        if let Some((key, action)) = turn {
            self.block_action(&key, action);
            self.schedule_render();
            return true;
        }
        let list = layout.blocks.iter().find_map(|laid| {
            let list = laid.lists.iter().find(|list| list.rect.contains(point))?;
            Some((laid.key.clone(), list.group.clone(), list.first, list.total - list.visible))
        });
        if let Some((key, group, first, last)) = list {
            let first = if down { (first + 1).min(last) } else { first.saturating_sub(1) };
            self.panel.blocks.entry(key).or_default().scrolled.insert(group, first);
            self.schedule_render();
        }
        true
    }

    /// Whether the open popover has a field, which then has the keyboard.
    pub(crate) fn popover_typing(&self) -> bool {
        self.chip_popover_open() && self.popover_field().is_some()
    }

    /// The open popover's first field: its block and `id`.
    fn popover_field(&self) -> Option<(BlockKey, super::block::Field)> {
        let (_, layout) = self.chip_popover_layout()?;
        layout.blocks.iter().find_map(|laid| laid.fields.first().map(|(field, _)| (laid.key.clone(), field.clone())))
    }

    /// Where a paste asked for in a field goes: to it, for as long as it
    /// keeps its text.
    pub(crate) fn field_paste(&self, key: &BlockKey, field_id: &str) -> Option<crate::launcher::Paste> {
        let state = self.panel.fields.get(&(key.clone(), field_id.to_string()))?;
        Some(crate::launcher::Paste::Popover(state.serial))
    }

    /// Pasted text arriving for the open popover's field, as one line. It
    /// is dropped when the field it was asked for, `serial`, went away.
    pub(crate) fn popover_insert_paste(&mut self, serial: u64, text: &str) {
        if !self.chip_popover_open() {
            return;
        }
        if let Some((key, field)) = self.popover_field()
            && let Some(state) = self.panel.fields.get_mut(&(key, field.key.clone()))
            && state.serial == serial
        {
            state.input.hidden = field.secret && !state.reveal;
            state.input.paste(text);
            self.schedule_render();
        }
    }

    /// A press in a field: places the caret there, selecting on from it
    /// with `extend`.
    pub(crate) fn field_press(&mut self, key: &BlockKey, field_id: &str, rect: Rect, point: Point, extend: bool) {
        let field = self.popover_field().map(|(_, field)| field).filter(|field| field.key == field_id);
        let secret = field.as_ref().is_some_and(|field| field.secret);
        let (font, size) = (self.theme.font.clone(), self.theme.font_size * 0.92);
        let state = self
            .panel
            .fields
            .entry((key.clone(), field_id.to_string()))
            .or_insert_with(|| field.as_ref().map(super::FieldState::starting).unwrap_or_default());
        let hidden = secret && !state.reveal;
        state.input.hidden = hidden;
        state.input.secret = secret;
        let width = (rect.w - if secret { 70.0 } else { 20.0 }) as f32;
        let offset = (point.x - rect.x - 10.0).max(0.0) as f32;
        let mask = if hidden { "\u{2022}" } else { "" };
        if hidden {
            state.input.click_masked(&mut self.text.borrow_mut(), mask, &font, size, width, offset, extend);
        } else {
            state.input.click(&mut self.text.borrow_mut(), &font, size, width, offset, extend);
        }
        self.schedule_render();
    }

    /// The left button went down in a popover's field: moving on selects.
    pub(crate) fn popover_field_hold(&mut self, key: &BlockKey, field_id: &str) {
        self.panel.popover.field_drag = Some((key.clone(), field_id.to_string()));
    }

    /// Pointer motion while selecting in a popover's field. True when it
    /// took it.
    pub(crate) fn popover_field_drag(&mut self, point: Point) -> bool {
        let Some((key, field_id)) = self.panel.popover.field_drag.clone() else { return false };
        let rect = self.chip_popover_layout().filter(|_| self.chip_popover_open()).and_then(|(_, layout)| {
            let laid = layout.blocks.iter().find(|laid| laid.key == key)?;
            laid.fields.iter().find(|(field, _)| field.key == field_id).map(|(_, placed)| placed.field)
        });
        let Some(rect) = rect else {
            self.panel.popover.field_drag = None;
            return false;
        };
        self.field_press(&key, &field_id, rect, point, true);
        true
    }

    /// The left button came up: what was selected in the field can be
    /// pasted elsewhere with a middle click.
    pub(crate) fn popover_field_release(&mut self) {
        let Some(held) = self.panel.popover.field_drag.take() else { return };
        let selected = self.panel.fields.get(&held).and_then(|state| state.input.selected_text());
        self.offer_primary(selected);
    }

    /// Runs a field's submit action with the text: a plugin's tool gets it
    /// as `text`; Tileception's own blocks read it where it is kept.
    pub(crate) fn field_submit(&mut self, key: &BlockKey, field_id: &str) {
        let Some((_, field)) = self.popover_field().filter(|(owner, field)| owner == key && field.key == field_id)
        else {
            return;
        };
        let Some(action) =
            field.submit.as_ref().filter(|submit| submit.enabled).and_then(|submit| submit.action.clone())
        else {
            return;
        };
        let action = match (key.spot, action) {
            (Spot::Builtin(_), action) => action,
            (_, ActionKind::Tool { name, mut arguments }) => {
                let text = self
                    .panel
                    .fields
                    .get(&(key.clone(), field_id.to_string()))
                    .map_or_else(|| field.initial().to_string(), |state| state.input.text.clone());
                if !arguments.is_object() {
                    arguments = serde_json::Value::Object(serde_json::Map::new());
                }
                if let Some(map) = arguments.as_object_mut() {
                    map.insert("text".into(), serde_json::Value::from(text));
                }
                ActionKind::Tool { name, arguments }
            }
            (_, other) => other,
        };
        self.block_action(key, action);
        // Submitted text is not kept; a plugin that wants it again asks.
        // Tileception's own blocks forget theirs once they took it, so a
        // refused password can be corrected.
        if !matches!(key.spot, Spot::Builtin(_)) {
            self.forget_field(key, field_id);
        }
        self.schedule_render();
    }

    /// The text of a field of one of Tileception's own blocks.
    pub(crate) fn builtin_field_text(&self, builtin: Builtin, field_id: &str) -> Option<&str> {
        self.panel
            .fields
            .get(&(BlockKey::builtin(builtin), field_id.to_string()))
            .map(|state| state.input.text.as_str())
    }

    /// Forgets a field's text, such as when its prompt goes away.
    pub(crate) fn forget_field(&mut self, key: &BlockKey, field_id: &str) {
        self.panel.fields.remove(&(key.clone(), field_id.to_string()));
    }

    /// Handles a key for the open popover's field: Enter submits, Escape
    /// cancels, Tab is ignored (stays in the field), and other keys edit.
    /// Returns whether a field took it.
    fn popover_field_key(&mut self, sym: u32, mods: Mods) -> bool {
        let Some((key, field)) = self.popover_field() else { return false };
        self.rest_popover_focus();
        match sym {
            keysyms::KEY_Tab | keysyms::KEY_ISO_Left_Tab => true,
            keysyms::KEY_Return | keysyms::KEY_KP_Enter => {
                self.field_submit(&key, &field.key);
                true
            }
            keysyms::KEY_Escape => {
                match field.cancel.and_then(|cancel| cancel.action) {
                    Some(action) => self.block_action(&key, action),
                    None => {
                        self.close_chip_popover();
                    }
                }
                true
            }
            _ => {
                let mut compose = self.panel.popover.compose.take();
                let state = self
                    .panel
                    .fields
                    .entry((key, field.key.clone()))
                    .or_insert_with(|| super::FieldState::starting(&field));
                state.input.hidden = field.secret && !state.reveal;
                let target = crate::launcher::Paste::Popover(state.serial);
                let typed = state.input.key(&mut compose, sym, mods);
                self.panel.popover.compose = compose;
                self.field_clipboard(typed.clipboard, target);
                true
            }
        }
    }

    /// The popover zoomed `level` of the way out of its chip.
    pub(crate) fn draw_chip_popover(&self, painter: &mut Painter, level: f64) {
        let Some((card, layout)) = self.chip_popover_layout() else { return };
        let Some(anchor) = self.panel.popover.key.as_ref().and_then(|key| self.popover_anchor(key)) else { return };
        let focus = match self.panel.popover.focus {
            Focus::Control(_) if self.popover_field().is_none() => {
                let controls = self.popover_controls();
                self.chosen_control(&controls).map(|index| controls[index].rect)
            }
            _ => None,
        };
        // The chosen row of the list chosen from last stays lit, wherever
        // Tab is.
        let mut layout = layout;
        let popover = &self.panel.popover;
        for laid in &mut layout.blocks {
            let list = match &popover.list {
                Some(group) => laid.lists.iter().find(|list| list.group == *group),
                None => laid.lists.first(),
            };
            let Some(list) = list else { continue };
            let chosen = popover.selected.get(&list.group).map_or(Some(0), |chosen| chosen.find(&list.keys));
            let shown = chosen.and_then(|row| row.checked_sub(list.first)).filter(|shown| *shown < list.rows.len());
            if let Some(row) = shown.and_then(|shown| laid.rows.get_mut(list.rows.start + shown)) {
                row.1.selected = true;
            }
        }
        let rect = anchor.zoom_lerp(&card, level);
        let (alpha, offset) = (painter.alpha, painter.offset);
        painter.popup(rect);
        painter.alpha = alpha * crate::bar::card_contents(level);
        let (from, target) = (card.center(), rect.center());
        painter.offset = (offset.0 + target.x - from.x, offset.1 + target.y - from.y);
        if painter.alpha > 0.0 {
            let pointer = Point::new(self.pointer.x, self.pointer.y);
            for laid in &layout.blocks {
                if let Some(block) = self.block(&laid.key) {
                    self.panel_draw_block(painter, &block, laid, pointer, focus);
                }
            }
        }
        (painter.alpha, painter.offset) = (alpha, offset);
    }
}

/// Drops items past `bottom`, keeping the footer and shortening scrolling
/// lists so the card stops at the screen edge.
fn clip(laid: &mut BlockLayout, bottom: f64) {
    let limit = laid.footer.as_ref().map_or(bottom, |(rect, _)| rect.y.min(bottom - FOOTER));
    let content =
        laid.rows.iter().map(|(_, row)| row.rect.bottom()).chain(laid.cards.iter().map(|(_, card)| card.rect.bottom()));
    if content.fold(0.0, f64::max) <= limit && laid.footer.as_ref().is_none_or(|(rect, _)| rect.bottom() <= bottom) {
        return;
    }
    laid.cards.retain(|(_, card)| card.rect.bottom() <= limit);
    let fits: Vec<bool> = laid.rows.iter().map(|(_, row)| row.rect.bottom() <= limit).collect();
    laid.lists.retain_mut(|list| {
        // The lists say where their rows are among the rows kept.
        let kept = |end: usize| fits.iter().take(end).filter(|fit| **fit).count();
        let rows = kept(list.rows.start)..kept(list.rows.end);
        let gone = list.rows.len() - rows.len();
        let emptied = gone > 0 && rows.is_empty();
        list.visible = list.visible.saturating_sub(gone);
        list.rect.h = list.rect.h.min((limit - list.rect.y).max(0.0));
        list.rows = rows;
        !emptied
    });
    laid.rows.retain(|(_, row)| row.rect.bottom() <= limit);
    laid.levels.retain(|level| level.track.bottom() <= limit);
    laid.headings.retain(|heading| heading.rect.bottom() <= limit);
    laid.banners.retain(|(_, rect)| rect.bottom() <= limit);
    laid.months.retain(|(_, month)| month.rect.bottom() <= limit);
    laid.fields.retain(|(_, field)| field.field.bottom() <= limit);
    laid.texts.retain(|(_, rect)| rect.bottom() <= limit);
    laid.meters.retain(|(_, rect)| rect.bottom() <= limit);
    laid.button_rows.retain(|(_, rects)| rects.iter().all(|rect| rect.bottom() <= limit));
    if let Some((rect, actions)) = &mut laid.footer {
        let shift = (bottom - FOOTER) - rect.y;
        rect.y += shift;
        for action in actions {
            action.y += shift;
        }
    }
    laid.rect.h = bottom - laid.rect.y;
}

/// Makes the scrolling groups named in `fewer` show that many rows. `named`
/// has the groups passed so far, named as they are laid out.
fn show_fewer(items: &mut [Item], fewer: &[(String, usize)], named: &mut Vec<String>) {
    for item in items {
        let Item::Group(group) = item else { continue };
        let name = super::group_name(&group.title, named.iter().map(String::as_str));
        named.push(name.clone());
        if group.visible.is_some()
            && let Some((_, visible)) = fewer.iter().find(|(shorter, _)| *shorter == name)
        {
            group.visible = Some(*visible);
        }
        show_fewer(&mut group.items, fewer, named);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test assertions")]
mod tests {
    use super::*;
    use crate::panel::{ListLayout, RowLayout, block::Row};

    fn row(top: f64) -> (Row, RowLayout) {
        let rect = Rect::new(0.0, top, 300.0, 40.0);
        (Row::default(), RowLayout { rect, switch: None, buttons: Vec::new(), trend: None, selected: false })
    }

    fn laid(rows: usize) -> BlockLayout {
        let bottom = 36.0 + rows as f64 * 40.0;
        BlockLayout {
            key: BlockKey { plugin: "odoo".into(), spot: Spot::Chip(0) },
            rect: Rect::new(0.0, 0.0, 300.0, bottom + FOOTER + 6.0),
            header: Rect::new(0.0, 4.0, 300.0, 32.0),
            folded: false,
            tabs: Vec::new(),
            header_buttons: Vec::new(),
            notice: None,
            cards: Vec::new(),
            headings: Vec::new(),
            groups: Vec::new(),
            rows: (0..rows).map(|index| row(36.0 + index as f64 * 40.0)).collect(),
            levels: Vec::new(),
            banners: Vec::new(),
            months: Vec::new(),
            fields: Vec::new(),
            rules: Vec::new(),
            texts: Vec::new(),
            meters: Vec::new(),
            button_rows: Vec::new(),
            lists: Vec::new(),
            switch: None,
            footer: Some((Rect::new(10.0, bottom, 280.0, FOOTER), vec![Rect::new(210.0, bottom + 2.0, 72.0, 24.0)])),
        }
    }

    fn control(place: &str, nth: usize, tool: &str) -> Identity {
        let action = ActionKind::Tool { name: tool.into(), arguments: serde_json::json!({}) };
        Identity { place: place.into(), nth, action, lasting: false }
    }

    #[test]
    fn the_chosen_control_is_followed_when_others_come_and_go() {
        let install = control("button Install all", 0, "install");
        let security = control("button Security only", 0, "security");
        let restart = control("row restart button Restart", 0, "restart");
        assert_eq!(security.find(&[&install, &security]), Some(1));
        // "Restart to finish" appears above the buttons.
        assert_eq!(security.find(&[&restart, &install, &security]), Some(2));
        // Gone: nothing is chosen, instead of what is there now.
        assert_eq!(security.find(&[&restart, &install]), None);
    }

    #[test]
    fn a_month_arrow_stays_chosen_as_its_action_follows_the_month() {
        let arrow = |place, action| Identity { lasting: true, ..control(place, 0, action) };
        let chosen = arrow("next month", "february");
        let arrows = |previous, next| [arrow("previous month", previous), arrow("next month", next)];
        for shown in [arrows("december", "february"), arrows("january", "march"), arrows("february", "april")] {
            assert_eq!(chosen.find(&[&shown[0], &shown[1]]), Some(1));
        }
    }

    #[test]
    fn controls_alike_are_told_apart() {
        // Rows without an `id`, each with the same button.
        let first = control("row  button Open", 0, "open");
        let second = control("row  button Open", 1, "open");
        assert_eq!(second.find(&[&first, &second]), Some(1));
        // One that went away is not mistaken for another in a like place.
        let (one, two) = (control("row  button Delete", 0, "one"), control("row  button Delete", 1, "two"));
        assert_eq!(two.find(&[&one]), None);
        let three = control("row  button Delete", 1, "three");
        assert_eq!(two.find(&[&one, &three]), None);
        assert_eq!(one.find(&[&one, &three]), Some(0));
        // The first went away and the second is now alone in its place.
        assert_eq!(one.find(&[&control("row  button Delete", 0, "two")]), None);
        // The second moved up, and is still itself.
        assert_eq!(two.find(&[&control("row  button Delete", 0, "two"), &three]), Some(0));
    }

    #[test]
    fn groups_with_the_same_title_are_told_apart() {
        let mut layout = laid(0);
        let names = ["", "Rooms", "", ""].map(|title| layout.group(title));
        assert_eq!((names[0].as_str(), names[1].as_str()), ("", "Rooms"));
        assert!(names[2] != names[0] && names[3] != names[0] && names[3] != names[2]);
    }

    #[test]
    fn a_chosen_row_is_followed_by_its_id() {
        let keys = |keys: &[&str]| keys.iter().map(|key| (*key).to_string()).collect::<Vec<_>>();
        let chosen = ChosenRow { row: 1, key: "home".into() };
        assert_eq!(chosen.find(&keys(&["cafe", "home", "guest"])), Some(1));
        // Sorted anew, as Wi-Fi networks are by their strength.
        assert_eq!(chosen.find(&keys(&["guest", "cafe", "home"])), Some(2));
        // Gone: not the network now in its place.
        assert_eq!(chosen.find(&keys(&["guest", "cafe"])), None);
        assert_eq!(chosen.nearest(1), 0);
        // Rows without an `id` only have their place.
        let chosen = ChosenRow { row: 2, key: String::new() };
        assert_eq!(chosen.find(&keys(&["", ""])), Some(1));
    }

    #[test]
    fn what_fits_is_left_alone() {
        let mut layout = laid(3);
        let before = layout.rect;
        clip(&mut layout, 1000.0);
        assert_eq!(layout.rows.len(), 3);
        assert_eq!(layout.rect, before);
    }

    #[test]
    fn a_clipped_list_knows_the_rows_it_kept() {
        let list = |rows: std::ops::Range<usize>| ListLayout {
            group: String::new(),
            rect: Rect::new(0.0, 36.0 + rows.start as f64 * 40.0, 300.0, rows.len() as f64 * 40.0),
            first: 2,
            visible: rows.len(),
            total: 20,
            keys: vec![String::new(); 20],
            rows,
        };
        // One row above the first list, and the second wholly past the edge.
        let mut layout = laid(10);
        layout.lists = vec![list(1..7), list(7..10)];
        clip(&mut layout, 200.0);
        assert_eq!(layout.lists.len(), 1);
        let list = &layout.lists[0];
        assert_eq!((list.rows.clone(), list.visible, list.first), (1..3, 2, 2));
        assert_eq!(layout.rows[list.rows.clone()].len(), 2);
        assert!(list.rect.bottom() <= 162.0);
    }

    #[test]
    fn rows_past_the_edge_go_and_the_footer_stays() {
        let mut layout = laid(10);
        clip(&mut layout, 200.0);
        // 200 less the footer leaves room above it for the rows ending by 162.
        assert_eq!(layout.rows.len(), 3);
        let (footer, actions) = layout.footer.as_ref().unwrap();
        assert!(footer.bottom() <= 200.0 && footer.y >= layout.rows[2].1.rect.bottom());
        assert!((actions[0].y - footer.y - 2.0).abs() < 1e-9);
        assert!((layout.rect.bottom() - 200.0).abs() < 1e-9);
    }
}
