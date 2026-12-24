//! Plugin blocks in the notification panel, between the sound controls and
//! Do not disturb: one per plugin that offers a `tileception://panel`
//! resource ([`block`]), in plugin priority order. Tileception lays them out
//! and draws them in its own style; folding, the view, the selected row and
//! a held level bar are kept here, so they survive the plugin's updates.
//! Dragging a block by its header puts it elsewhere; that order ([`order`])
//! is saved and used for the bar's chips and the launcher's cards too.
//!
//! The cards under the launcher are laid out and drawn here too, and so is
//! the popover a bar chip opens: it is a block in the same format, laid out,
//! drawn and handled by the same code ([`BlockKey`] says where a block is).

pub mod block;
pub mod order;
mod popover;

use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

use block::{Banner, Block, Buttons, Card, Field, Item, Level, LevelLook, Meter, Month, Row, Text, TextLook, Tint};
use serde_json::Value;
use tileception_core::{Point, Rect};

use crate::{
    Tileception,
    controls::level_bar,
    plugins::{ActionKind, Place},
    shapes::Shape,
    theme::Colour,
    ui::{Align, Button, Look, Painter, Style, glyph},
};

const ROW: f64 = 40.0;
/// A card's image, in place of its icon.
const CARD_IMAGE: f64 = 32.0;
const SLIDER: f64 = 28.0;
const HEADING: f64 = 24.0;
const HEADER: f64 = 32.0;
const CARD: f64 = 64.0;
/// The width of a card's big reading.
const VALUE: f64 = 84.0;
/// A card's icon buttons, and its buttons with a title instead.
const BUTTON: f64 = 30.0;
const TEXT_BUTTON: f64 = 64.0;
const CHOICES: f64 = 28.0;
const FOOTER: f64 = 28.0;
const TREND: f64 = 30.0;
/// A month's rows of days, and its name and weekdays above them.
const DAY: f64 = 34.0;
const MONTH_HEAD: f64 = 40.0;
const WEEKDAYS: f64 = 24.0;
const BANNER: f64 = 76.0;
/// A field's label, its box and its buttons.
const FIELD_LABEL: f64 = 28.0;
const FIELD_BOX: f64 = 36.0;
const FIELD_BUTTONS: f64 = 50.0;
/// A popover's group heading, under a line.
const POPOVER_HEADING: f64 = 34.0;
/// A popover's banner: the time, the date and room before the month.
const POPOVER_BANNER: f64 = 84.0;
/// The width of a row's small trend line.
const ROW_TREND: f64 = 72.0;
/// Least time between values sent while a level bar is dragged.
const SEND_INTERVAL: f64 = 1.0 / 8.0;
/// Below the blocks, before Do not disturb.
const GAP: f64 = 10.0;

/// Actions on any plugin's panel block through `tileception msg plugin <id> panel ...`, whether run
/// directly, in a script or from a key binding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PanelCommand {
    /// `fold` (true) or `unfold`.
    Fold(bool),
    /// `view <title>`: one of the block's views.
    View(String),
    /// `select <row>`: a row by its id or title, showing its level bars.
    Select(String),
}

pub const PANEL_USAGE: &str = "Use panel fold, panel unfold, panel view <title> or panel select <row>";

impl PanelCommand {
    /// Parses the subcommand and arguments after `panel`.
    pub fn parse(rest: &str) -> Result<Self, String> {
        let rest = rest.trim();
        let (verb, tail) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
        let tail = tail.trim();
        match (verb, tail.is_empty()) {
            ("fold", true) => Ok(PanelCommand::Fold(true)),
            ("unfold", true) => Ok(PanelCommand::Fold(false)),
            ("view", false) => Ok(PanelCommand::View(tail.into())),
            ("select", false) => Ok(PanelCommand::Select(tail.into())),
            _ => Err(PANEL_USAGE.into()),
        }
    }
}

/// A button above the notification history that Tab can reach: one of the
/// media card's, or one on a plugin's card.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum PanelButton {
    Media(tileception_media::PlayerCommand),
    Card {
        plugin: String,
        /// The card's `id`.
        card: String,
        /// Which of its buttons, left to right.
        button: usize,
    },
}

/// Which block: a plugin's block in the notification panel, or the popover
/// of a bar chip, a plugin's or Tileception's own. All are drawn and
/// handled the same way.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct BlockKey {
    /// The plugin it belongs to; empty for Tileception's own.
    pub plugin: String,
    pub spot: Spot,
}

/// Where a block shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Spot {
    /// The plugin's block in the notification panel.
    Panel,
    /// The popover of a plugin's chip, by its place among the bar's plugin
    /// chips.
    Chip(usize),
    /// The popover of one of Tileception's own chips.
    Builtin(Builtin),
}

/// Tileception's own chips whose popover is a block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Builtin {
    Updates,
    /// The clock's calendar.
    Calendar,
    Network,
}

impl BlockKey {
    pub(crate) fn panel(plugin: &str) -> Self {
        BlockKey { plugin: plugin.into(), spot: Spot::Panel }
    }

    pub(crate) fn builtin(builtin: Builtin) -> Self {
        BlockKey { plugin: String::new(), spot: Spot::Builtin(builtin) }
    }

    fn popover(&self) -> bool {
        self.spot != Spot::Panel
    }
}

/// What the panel keeps about each block between updates.
#[derive(Default)]
pub struct Panel {
    blocks: HashMap<BlockKey, BlockState>,
    /// The text of the blocks' fields, by block and field `id`.
    fields: HashMap<(BlockKey, String), FieldState>,
    pub drag: Option<Drag>,
    /// A block's header pressed, perhaps being dragged elsewhere.
    pub reorder: Option<Reorder>,
    /// The popover of a bar chip, which shows a block too.
    pub(crate) popover: popover::ChipPopover,
    /// The bar's chips' order, as the user dragged them; empty keeps the
    /// built-in order. Loaded when first needed.
    pub(crate) chip_order: Option<Vec<String>>,
    /// A chip held down, perhaps being dragged elsewhere in the bar.
    pub(crate) chip_drag: Option<ChipDrag>,
    /// Accumulated scroll input on level bars that has yet to reach a full step.
    wheel: f64,
    /// Latest level set by the wheel while waiting for the plugin to update its block.
    wheeled: Option<Wheeled>,
}

/// Uses the latest wheel-adjusted value for display and further scrolling until the plugin updates
/// the block.
#[derive(Clone)]
struct Wheeled {
    key: BlockKey,
    row: String,
    level: usize,
    value: u32,
    sent: Instant,
}

/// Time before a wheel-adjusted level falls back to the block's value.
const WHEELED_FOR: f64 = 1.0;
/// Change per wheel step on a numeric level bar.
const LEVEL_STEP: u32 = 5;

/// Returns the level after `steps` wheel steps, positive downwards. Each step moves by
/// [`LEVEL_STEP`] or to the next label on a level with `steps` labels.
fn level_stepped(level: &Level, from: u32, steps: i32) -> u32 {
    let words = level.steps.len() as i64;
    if words == 0 {
        let moved = i64::from(from) - i64::from(steps) * i64::from(LEVEL_STEP);
        return moved.clamp(0, 100) as u32;
    }
    // Find the first value that maps to the target label.
    let word = (i64::from(from.min(100)) * words / 100).min(words - 1);
    let chosen = (word - i64::from(steps)).clamp(0, words - 1);
    ((chosen * 100 + words - 1) / words) as u32
}

/// A bar chip held: a click when let go where it was, else a drag that
/// moves it, and every chip of the same owner, once past the threshold.
#[derive(Debug, Clone)]
pub(crate) struct ChipDrag {
    /// `network`, `updates`, `event`, `media` or `plugin:<id>`.
    pub owner: String,
    /// The chip's place in the bar's list when it was pressed.
    pub index: usize,
    pub origin: Point,
    /// Where in the chip it was held, from its left.
    pub grab: f64,
    pub dragging: bool,
}

/// A block's header held: a click when let go where it was, else a drag
/// that moves the block once the pointer goes further than the threshold.
#[derive(Clone)]
pub struct Reorder {
    plugin: String,
    origin: Point,
    /// Where in the header it was held, from the block's top.
    grab: f64,
    dragging: bool,
}

#[derive(Default)]
struct BlockState {
    /// Folded or unfolded by hand, and the block's `active` count then.
    fold: Option<(bool, u32)>,
    view: usize,
    selected: Option<String>,
    /// Manually folded or unfolded groups, keyed by the names from
    /// [`BlockLayout::group`].
    groups: HashMap<String, block::Fold>,
    /// The first row a scrolling group shows, by the same name.
    scrolled: HashMap<String, usize>,
}

/// A field's text, kept while it is shown, and whether a secret shows.
pub(crate) struct FieldState {
    pub input: crate::text_input::TextInput,
    pub reveal: bool,
    /// Tells it from every other field, and from this one shown anew, so a
    /// late paste never lands anywhere else.
    serial: u64,
}

impl Default for FieldState {
    fn default() -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let serial = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        FieldState { input: Default::default(), reveal: false, serial }
    }
}

impl FieldState {
    /// Initializes the field with its `value` or leaves a secret field empty.
    pub(crate) fn starting(field: &Field) -> Self {
        let mut state = FieldState::default();
        state.input = crate::text_input::TextInput::new(field.initial());
        state
    }
}

impl Drop for FieldState {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.input.text);
    }
}

/// A level bar held: whose, when its value was last sent and where it is.
#[derive(Clone)]
pub struct Drag {
    key: BlockKey,
    row: String,
    level: usize,
    sent: Instant,
    value: u32,
}

/// The blocks' layout, worked out afresh each frame.
#[derive(Default)]
pub struct PanelLayout {
    /// Zero height without blocks.
    pub rect: Rect,
    blocks: Vec<BlockLayout>,
}

struct BlockLayout {
    key: BlockKey,
    rect: Rect,
    header: Rect,
    folded: bool,
    /// The view switch, one tab per view, when there are several.
    tabs: Vec<Rect>,
    /// The header's buttons, left to right.
    header_buttons: Vec<Rect>,
    notice: Option<Rect>,
    cards: Vec<(Card, CardLayout)>,
    headings: Vec<Heading>,
    /// The groups laid out so far, by name.
    groups: Vec<String>,
    rows: Vec<(Row, RowLayout)>,
    levels: Vec<LevelLayout>,
    banners: Vec<(Banner, Rect)>,
    months: Vec<(Month, MonthLayout)>,
    fields: Vec<(Field, FieldLayout)>,
    /// Lines across, and the popover's line under its header.
    rules: Vec<Rect>,
    texts: Vec<(Text, Rect)>,
    meters: Vec<(Meter, Rect)>,
    /// Rows of buttons sharing the width, and each button's place.
    button_rows: Vec<(Buttons, Vec<Rect>)>,
    /// The scrolling groups: their name, where their rows are, the first
    /// shown, how many show and how many there are.
    lists: Vec<ListLayout>,
    /// The header's switch.
    switch: Option<Rect>,
    /// The footer and a rectangle per action.
    footer: Option<(Rect, Vec<Rect>)>,
}

impl BlockLayout {
    /// A name for the next group laid out, which tells it from the others of
    /// its block: its title, numbered when a group before it has the same.
    fn group(&mut self, title: &str) -> String {
        let name = group_name(title, self.groups.iter().map(String::as_str));
        self.groups.push(name.clone());
        name
    }
}

/// See [`BlockLayout::group`]; `before` has the groups already named.
fn group_name<'a>(title: &str, before: impl Iterator<Item = &'a str> + Clone) -> String {
    let numbered = |nth: usize| if nth == 0 { title.to_string() } else { format!("{title}\0{nth}") };
    (0..).map(numbered).find(|name| !before.clone().any(|other| other == name)).unwrap_or_default()
}

/// A group's heading, which folds it.
struct Heading {
    rect: Rect,
    group: String,
    title: String,
    detail: Option<String>,
    folded: bool,
    /// Whether the plugin starts this group folded.
    started: bool,
}

/// Where a field's parts go.
struct FieldLayout {
    label: Rect,
    field: Rect,
    /// Show or Hide, for a secret.
    reveal: Option<Rect>,
    cancel: Option<Rect>,
    submit: Option<Rect>,
}

/// A group that shows some of its rows at a time.
struct ListLayout {
    group: String,
    rect: Rect,
    first: usize,
    visible: usize,
    total: usize,
    /// The `id` of each row of the whole group, empty for one without.
    keys: Vec<String>,
    /// Its rows shown, as places in the block's rows.
    rows: std::ops::Range<usize>,
}

/// Where a month's parts go.
struct MonthLayout {
    rect: Rect,
    title: Rect,
    previous: Rect,
    next: Rect,
    /// The weekdays' names.
    names: Rect,
    /// Each day's cell, with the day in days since 1970.
    days: Vec<(Rect, i64)>,
}

struct RowLayout {
    rect: Rect,
    switch: Option<Rect>,
    /// The row's buttons, left to right.
    buttons: Vec<Rect>,
    /// The small trend line, for a row without a switch.
    trend: Option<Rect>,
    selected: bool,
}

struct LevelLayout {
    row: String,
    index: usize,
    level: Level,
    track: Rect,
    label: Rect,
    value: u32,
}

/// Where a card's parts go; the launcher lays its cards out the same way.
pub(crate) struct CardLayout {
    pub rect: Rect,
    title: Rect,
    /// One per button, left to right.
    buttons: Vec<Rect>,
    minus: Rect,
    plus: Rect,
    switch: Rect,
    choices: Vec<Vec<Rect>>,
    trend: Option<Rect>,
    progress: Option<Rect>,
}

#[derive(Clone, PartialEq)]
enum PointerAction {
    /// A block's header: folds it when clicked, moves it when dragged.
    Hold(String),
    View(BlockKey, usize),
    /// Folds or unfolds a group.
    Group(BlockKey, String, block::Fold),
    Select(BlockKey, String),
    Act(BlockKey, ActionKind),
    /// A field's text: a press places the caret.
    Field(BlockKey, String),
    /// A secret field's Show or Hide.
    Reveal(BlockKey, String),
    /// A field's submit button.
    Submit(BlockKey, String),
    Level {
        key: BlockKey,
        row: String,
        level: usize,
        track: Rect,
    },
}

impl crate::ui::PointerAction for PointerAction {
    fn middle_click(&self, state: &mut Tileception, rect: Rect, point: Point) -> bool {
        let Self::Field(key, field_id) = self else { return false };
        state.field_press(key, field_id, rect, point, false);
        if let Some(target) = state.field_paste(key, field_id) {
            state.paste_primary(target);
        }
        true
    }

    fn activate(&self, state: &mut Tileception, rect: Rect, point: Point) {
        match self {
            Self::Field(key, field_id) => {
                let extend = state.seat.get_keyboard().is_some_and(|keyboard| keyboard.modifier_state().shift);
                state.field_press(key, field_id, rect, point, extend);
                state.popover_field_hold(key, field_id);
            }
            Self::Reveal(key, field_id) => {
                let field = state.panel.fields.entry((key.clone(), field_id.clone())).or_default();
                field.reveal = !field.reveal;
            }
            Self::Submit(key, field_id) => state.field_submit(key, field_id),
            Self::Hold(plugin) => {
                // The header starts 4 below the block's top.
                let grab = point.y - (rect.y - 4.0);
                state.panel.reorder = Some(Reorder { plugin: plugin.clone(), origin: point, grab, dragging: false });
            }
            Self::View(key, view) => state.panel.blocks.entry(key.clone()).or_default().view = *view,
            Self::Group(key, group, fold) => {
                state.panel.blocks.entry(key.clone()).or_default().groups.insert(group.clone(), *fold);
            }
            Self::Select(key, row) => {
                let selected = &mut state.panel.blocks.entry(key.clone()).or_default().selected;
                *selected = (selected.as_ref() != Some(row)).then(|| row.clone());
            }
            Self::Act(key, action) => {
                // Leaving for something else closes a popover, as it does the launcher.
                if key.popover() {
                    state.popover_choose_at(point);
                }
                if key.popover() && !matches!(action, ActionKind::Tool { .. } | ActionKind::Copy { .. }) {
                    state.close_chip_popover();
                }
                state.block_action(key, action.clone());
            }
            Self::Level { key, row, level, track } => {
                let value = (((point.x - track.x) / track.w).clamp(0., 1.) * 100.).round() as u32;
                state.panel.drag =
                    Some(Drag { key: key.clone(), row: row.clone(), level: *level, sent: Instant::now(), value });
                state.panel_send_level(key, row, *level, value);
            }
        }
        state.schedule_render();
    }
}

/// The keyboard's ring around a switch.
fn focus_ring(painter: &mut Painter, theme: &crate::theme::Theme, rect: Rect) {
    painter.shape(
        rect.inset(-3.0),
        Shape { border_width: 2.0, border: theme.accent, radius: (rect.h / 2.0 + 3.0) as f32, ..Default::default() },
    );
}

/// A field's text as shown, with the caret and the selection's anchor in
/// it: a hidden secret is one dot per character.
fn masked(input: &crate::text_input::TextInput, reveal: bool) -> (String, usize, Option<usize>) {
    if reveal {
        return (input.text.clone(), input.cursor, input.anchor);
    }
    let dot = "\u{2022}";
    let dots = |end: usize| input.text[..end.min(input.text.len())].chars().count() * dot.len();
    (dot.repeat(input.text.chars().count()), dots(input.cursor), input.anchor.map(dots))
}

/// How a button of a block looks: the main one, a warning, or `plain`.
fn button_look(primary: bool, warning: bool, plain: Look) -> Look {
    match (primary, warning) {
        (true, _) => Look::Primary,
        (false, true) => Look::Warning,
        (false, false) => plain,
    }
}

/// A tint's badge fill and its icon colour; the bar's chips use these too.
pub(crate) fn tint(theme: &crate::theme::Theme, tint: Tint) -> (Colour, Colour) {
    let warm = Colour([0.95, 0.71, 0.36, 1.0]);
    match tint {
        Tint::Accent => (theme.accent.alpha(0.14), theme.accent),
        Tint::Cool => (theme.accent_end.alpha(0.14), theme.accent_end),
        Tint::Warm => (warm.alpha(0.14), warm),
        Tint::Danger => (theme.danger.alpha(0.14), theme.danger),
        Tint::Muted => (theme.surface_raised.alpha(0.6), theme.muted),
        Tint::Faded => (theme.surface_raised.alpha(0.4), theme.muted.alpha(0.6)),
        Tint::Warning => (theme.warning.alpha(0.1), theme.warning),
    }
}

fn icon(name: Option<&str>) -> &'static str {
    name.and_then(glyph::named).unwrap_or(glyph::PLUG)
}

/// A rectangle grown by `x` and `y` on each side.
fn grown(rect: Rect, across: f64, down: f64) -> Rect {
    Rect::new(rect.x - across, rect.y - down, rect.w + across * 2.0, rect.h + down * 2.0)
}

impl Tileception {
    /// Returns when the panel next updates on its own, when a scroll-adjusted
    /// level reverts to the plugin's value.
    pub(crate) fn panel_due(&self, now: Instant) -> crate::redraw::Due {
        self.panel.wheeled.as_ref().map_or(crate::redraw::Due::Never, |wheeled| {
            crate::redraw::Due::ahead(wheeled.sent + Duration::from_secs_f64(WHEELED_FOR), now)
        })
    }

    /// The blocks plugins offer, highest priority first.
    fn panel_blocks(&self) -> Vec<(&str, &Block)> {
        self.plugins.as_ref().map(crate::plugins::Host::panels).unwrap_or_default()
    }

    fn panel_block(&self, plugin: &str) -> Option<&Block> {
        self.panel_blocks().into_iter().find(|(plugin_id, _)| *plugin_id == plugin).map(|(_, block)| block)
    }

    /// A block wherever it is: in the panel, or a chip's popover. A plugin's
    /// is the one it sent; Tileception's own are described afresh.
    fn block(&self, key: &BlockKey) -> Option<Cow<'_, Block>> {
        match key.spot {
            Spot::Panel => self.panel_block(&key.plugin).map(Cow::Borrowed),
            Spot::Chip(chip) => self.chip_popover_block(&key.plugin, chip).map(Cow::Borrowed),
            Spot::Builtin(builtin) => self.builtin_block(builtin).map(Cow::Owned),
        }
    }

    /// Does what a block's control asks: Tileception's own blocks handle
    /// their tools themselves, plugins' go to the plugin.
    fn block_action(&mut self, key: &BlockKey, action: ActionKind) {
        if let (Spot::Builtin(builtin), ActionKind::Tool { name, arguments }) = (key.spot, &action) {
            self.builtin_tool(builtin, name, arguments);
            return;
        }
        self.panel_action(&key.plugin, action);
    }

    /// A popover is never folded; it opens to show its items.
    fn panel_folded(&self, key: &BlockKey, block: &Block) -> bool {
        if key.popover() {
            return false;
        }
        match self.panel.blocks.get(key).and_then(|state| state.fold) {
            Some((folded, active)) if active == block.active => folded,
            _ => block.active == 0,
        }
    }

    /// A plugin's block changed: forget a selection that is gone.
    pub(crate) fn panel_changed(&mut self) {
        let present: Vec<BlockKey> = self
            .panel
            .blocks
            .keys()
            .chain(self.panel.drag.as_ref().map(|drag| &drag.key))
            .filter(|key| self.block(key).is_some())
            .cloned()
            .collect();
        self.panel.blocks.retain(|key, _| present.contains(key));
        if self.panel.drag.as_ref().is_some_and(|drag| !present.contains(&drag.key)) {
            self.panel.drag = None;
        }
        let present: Vec<String> = self.panel_blocks().iter().map(|(plugin, _)| (*plugin).to_string()).collect();
        if self.panel.reorder.as_ref().is_some_and(|reorder| !present.contains(&reorder.plugin)) {
            self.panel.reorder = None;
        }
        if self.notifications.open {
            self.schedule_render();
        }
    }

    /// Handles `tileception msg plugin <id> panel ...`. Folding always affects the panel block.
    /// View changes and row selections target the open chip popover or fall back to the panel
    /// block.
    pub(crate) fn panel_command(&mut self, plugin: &str, command: PanelCommand) -> Result<String, String> {
        let key = self.command_block(plugin);
        match command {
            PanelCommand::Fold(folded) => self.panel_fold(plugin, folded),
            PanelCommand::View(title) => self.block_view(&key?, &title),
            PanelCommand::Select(row) => self.block_select(&key?, &row),
        }
        .map(|()| String::new())
    }

    /// Returns the open chip popover or falls back to the plugin's panel block.
    fn command_block(&self, plugin: &str) -> Result<BlockKey, String> {
        if let Some(key) = self
            .panel
            .popover
            .key
            .as_ref()
            .filter(|key| self.chip_popover_open() && key.plugin == plugin && matches!(key.spot, Spot::Chip(_)))
        {
            return Ok(key.clone());
        }
        self.panel_block(plugin).ok_or_else(|| format!("plugin {plugin} has no panel block"))?;
        Ok(BlockKey::panel(plugin))
    }

    /// Folds or unfolds a plugin's block.
    pub(crate) fn panel_fold(&mut self, plugin: &str, folded: bool) -> Result<(), String> {
        let active = self.panel_block(plugin).ok_or_else(|| format!("plugin {plugin} has no panel block"))?.active;
        self.panel.blocks.entry(BlockKey::panel(plugin)).or_default().fold = Some((folded, active));
        self.schedule_render();
        Ok(())
    }

    /// Chooses a block's view by title, case aside.
    fn block_view(&mut self, key: &BlockKey, title: &str) -> Result<(), String> {
        let block = self.block(key).ok_or("plugin block is no longer available")?;
        let view = block
            .views
            .iter()
            .position(|view| view.title.eq_ignore_ascii_case(title))
            .ok_or_else(|| format!("no view called {title:?}"))?;
        self.panel.blocks.entry(key.clone()).or_default().view = view;
        self.schedule_render();
        Ok(())
    }

    /// Selects a row by id or title, showing its level bars.
    fn block_select(&mut self, key: &BlockKey, name: &str) -> Result<(), String> {
        let block = self.block(key).ok_or("plugin block is no longer available")?;
        let mut rows = Vec::new();
        for view in &block.views {
            collect_rows(&view.items, &mut rows);
        }
        let row = rows
            .iter()
            .find(|row| row.key == name || row.title.eq_ignore_ascii_case(name.trim()))
            .ok_or_else(|| format!("no row called {name:?}"))?;
        let selected = row.key.clone();
        self.panel.blocks.entry(key.clone()).or_default().selected = Some(selected);
        self.schedule_render();
        Ok(())
    }

    /// Does what a bar chip asks, as the panel does.
    pub(crate) fn panel_chip_action(&mut self, plugin: &str, action: ActionKind) {
        self.panel_action(plugin, action);
    }

    /// Does what a block asks: tools go to its plugin.
    fn panel_action(&mut self, plugin: &str, action: ActionKind) {
        match action {
            ActionKind::Tool { name, arguments } => {
                if let Some(plugins) = &self.plugins {
                    plugins.tool(Place::Panel, plugin.into(), name, arguments);
                }
            }
            ActionKind::Settings { page } => self.open_settings_named(&page),
            ActionKind::Copy { text, sensitive } => self.copy_text_with(text, sensitive),
            ActionKind::Open { target } => self.spawn("xdg-open", &[target]),
            ActionKind::Run { command, args } => self.spawn(&command, &args),
            ActionKind::Terminal { directory } => self.open_terminal_in(&directory),
            // Prompts belong to the launcher.
            ActionKind::Prompt { .. } => tracing::warn!("Plugin {plugin}: prompts only work in the launcher"),
        }
    }

    fn panel_send_level(&mut self, key: &BlockKey, row: &str, level: usize, value: u32) {
        let Some(action) = self.panel_level(key, row, level).and_then(|level| level.action.clone()) else { return };
        let action = match action {
            ActionKind::Tool { name, mut arguments } => {
                if let Value::Object(map) = &mut arguments {
                    map.insert("value".into(), Value::from(value));
                }
                ActionKind::Tool { name, arguments }
            }
            other => other,
        };
        self.block_action(key, action);
    }

    fn panel_level(&self, key: &BlockKey, row: &str, level: usize) -> Option<Level> {
        let block = self.block(key)?;
        let mut rows = Vec::new();
        for view in &block.views {
            collect_rows(&view.items, &mut rows);
        }
        rows.into_iter().find(|candidate| candidate.key == row)?.levels.get(level).cloned()
    }

    /// The pointer moved while a level bar is held.
    pub fn panel_drag(&mut self, pointer_x: f64) {
        let Some(drag) = self.panel.drag.clone() else { return };
        let layout = self.blocks_laid(&drag.key);
        let Some(level) = layout
            .blocks
            .iter()
            .filter(|block| block.key == drag.key)
            .flat_map(|block| &block.levels)
            .find(|level| level.row == drag.row && level.index == drag.level)
        else {
            return;
        };
        let value = (((pointer_x - level.track.x) / level.track.w).clamp(0.0, 1.0) * 100.0).round() as u32;
        let mut held = drag.clone();
        held.value = value;
        if drag.sent.elapsed().as_secs_f64() >= SEND_INTERVAL && value != drag.value {
            held.sent = Instant::now();
            self.panel_send_level(&drag.key, &drag.row, drag.level, value);
        }
        self.panel.drag = Some(held);
        self.schedule_render();
    }

    /// Lets go of a level bar, sending where it ended, or of a block's
    /// header: a click folds it, a drag puts the block where it was dropped.
    pub fn panel_release(&mut self) -> bool {
        if let Some(reorder) = self.panel.reorder.take() {
            self.panel_reorder_release(&reorder);
            self.schedule_render();
            return true;
        }
        let Some(drag) = self.panel.drag.take() else { return false };
        self.panel_send_level(&drag.key, &drag.row, drag.level, drag.value);
        true
    }

    /// Adjusts a plugin level bar in `layout` with the same scroll steps as sound sliders. Returns
    /// whether the pointer was over a level bar.
    pub(crate) fn panel_level_scroll(
        &mut self,
        layout: &PanelLayout,
        point: Point,
        amount: f64,
        discrete: bool,
    ) -> bool {
        let Some((key, level)) = layout.blocks.iter().find_map(|laid| {
            let level = laid.levels.iter().find(|level| {
                let left = level.track.x - 112.0;
                Rect::new(left, level.track.y, level.label.right() - left, level.track.h).contains(point)
            })?;
            Some((laid.key.clone(), level))
        }) else {
            return false;
        };
        let steps = crate::controls::wheel_steps(&mut self.panel.wheel, amount, discrete);
        if steps == 0 {
            return true;
        }
        let value = level_stepped(&level.level, level.value, steps);
        if value != level.value {
            self.panel.wheeled = Some(Wheeled {
                key: key.clone(),
                row: level.row.clone(),
                level: level.index,
                value,
                sent: Instant::now(),
            });
            self.panel_send_level(&key, &level.row, level.index, value);
            self.schedule_render();
        }
        true
    }

    /// The layout holding a block: the panel's, or its chip's popover.
    fn blocks_laid(&self, key: &BlockKey) -> PanelLayout {
        if key.popover() {
            return self.chip_popover_layout().map(|(_, layout)| layout).unwrap_or_default();
        }
        self.panel_controls().plugins
    }

    /// Whether a block is being dragged elsewhere.
    pub fn panel_reordering(&self) -> bool {
        self.panel.reorder.as_ref().is_some_and(|reorder| reorder.dragging)
    }

    /// The pointer moved while a block's header is held.
    pub fn panel_reorder_motion(&mut self, point: Point) {
        let Some(reorder) = &mut self.panel.reorder else { return };
        if !reorder.dragging
            && (point.x - reorder.origin.x).hypot(point.y - reorder.origin.y) <= crate::input::DRAG_THRESHOLD
        {
            return;
        }
        reorder.dragging = true;
        self.schedule_render();
    }

    fn panel_reorder_release(&mut self, reorder: &Reorder) {
        if !self.notifications.open {
            return;
        }
        let layout = self.panel_controls().plugins;
        let point = Point::new(self.pointer.x, self.pointer.y);
        if !reorder.dragging {
            // A click, if it ends on the same header.
            if layout.blocks.iter().any(|block| block.key.plugin == reorder.plugin && block.header.contains(point)) {
                self.panel_header_clicked(&reorder.plugin);
            }
            return;
        }
        let shown: Vec<&str> = layout.blocks.iter().map(|block| block.key.plugin.as_str()).collect();
        let Some((from, slot)) = drop_slot(&layout, &reorder.plugin, point.y) else { return };
        let arranged = order::moved(&shown, from, slot);
        if arranged != shown
            && let Some(plugins) = &mut self.plugins
        {
            plugins.arrange_panels(&arranged);
        }
    }

    /// A header clicked: runs a notice's action, else folds or unfolds.
    fn panel_header_clicked(&mut self, plugin: &str) {
        let Some(block) = self.panel_block(plugin) else { return };
        if let Some(notice) = &block.notice {
            if let Some(action) = notice.action.clone() {
                self.panel_action(plugin, action);
            }
            return;
        }
        let key = BlockKey::panel(plugin);
        let (folded, active) = (self.panel_folded(&key, block), block.active);
        self.panel.blocks.entry(key).or_default().fold = Some((!folded, active));
    }

    /// The blocks with their top left at (left, top).
    pub fn panel_layout(&self, left: f64, top: f64, width: f64) -> PanelLayout {
        let mut layout = PanelLayout { rect: Rect::new(left, top, width, 0.0), blocks: Vec::new() };
        let mut cursor = top;
        for (plugin, block) in self.panel_blocks() {
            let laid = self.panel_block_layout(&BlockKey::panel(plugin), block, left, cursor, width);
            cursor = laid.rect.bottom() + GAP;
            layout.blocks.push(laid);
        }
        if !layout.blocks.is_empty() {
            layout.rect.h = cursor - GAP - top;
        }
        layout
    }

    /// A block with its top left at (left, top). A popover's block is not
    /// framed or folded: the popover is its frame.
    fn panel_block_layout(&self, key: &BlockKey, block: &Block, left: f64, top: f64, width: f64) -> BlockLayout {
        let state = self.panel.blocks.get(key);
        let inner = Rect::new(left + 10.0, top, width - 20.0, 0.0);
        let mut cursor = top + 4.0;
        // Without a title, icon or buttons there is no header to show.
        let headless = block.title.is_empty() && block.icon.is_none() && block.buttons.is_empty();
        let header = Rect::new(left, cursor, width, if headless { 0.0 } else { HEADER });
        cursor += header.h;
        let mut laid = BlockLayout {
            key: key.clone(),
            rect: Rect::new(left, top, width, 0.0),
            header,
            folded: true,
            tabs: Vec::new(),
            header_buttons: Vec::new(),
            notice: None,
            cards: Vec::new(),
            headings: Vec::new(),
            groups: Vec::new(),
            rows: Vec::new(),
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
            footer: None,
        };
        // Right to left from the chevron, which a popover has not.
        let mut right = header.right() - if key.popover() { 8.0 } else { 40.0 };
        if block.switch.is_some() {
            laid.switch = Some(Rect::new(right - 38.0, header.y + (HEADER - 22.0) / 2.0, 38.0, 22.0));
            right -= 46.0;
        }
        let label = Style::new(self.theme.font_size * 0.82, self.theme.text);
        for button in block.buttons.iter().rev() {
            let width = match button.icon.as_deref().and_then(glyph::named) {
                Some(_) => BUTTON - 4.0,
                None => (self.bar_measure(&button.title, label, 160.0) + 20.0).max(48.0),
            };
            right -= width;
            laid.header_buttons.insert(0, Rect::new(right, header.y + 4.0, width, HEADER - 8.0));
            right -= 4.0;
        }
        if block.notice.is_some() {
            laid.notice = Some(Rect::new(inner.x, cursor, inner.w, 24.0));
            cursor += 30.0;
            laid.rect.h = cursor - top;
            return laid;
        }
        laid.folded = self.panel_folded(key, block);
        if laid.folded {
            laid.rect.h = cursor + 4.0 - top;
            return laid;
        }
        if block.views.len() > 1 {
            let tab_w = 52.0;
            let tabs_w = tab_w * block.views.len() as f64;
            let start = right - tabs_w;
            laid.tabs = (0..block.views.len())
                .map(|index| Rect::new(start + tab_w * index as f64, header.y + 4.0, tab_w, HEADER - 8.0))
                .collect();
        }
        let view = state.map_or(0, |state| state.view).min(block.views.len().saturating_sub(1));
        if let Some(view) = block.views.get(view) {
            for item in &view.items {
                self.panel_item_layout(key, item, inner, &mut cursor, &mut laid);
            }
        }
        if let Some(footer) = &block.footer {
            let rect = Rect::new(inner.x, cursor, inner.w, FOOTER);
            let mut right = rect.right();
            // Each as wide as its title, as any button is.
            let mut actions: Vec<Rect> = footer
                .actions
                .iter()
                .rev()
                .map(|action| {
                    let width = (self.bar_measure(&action.title, label, 160.0) + 20.0).max(48.0);
                    right -= width;
                    let placed = Rect::new(right, rect.y + 2.0, width, rect.h - 4.0);
                    right -= 4.0;
                    placed
                })
                .collect();
            actions.reverse();
            laid.footer = Some((rect, actions));
            cursor = rect.bottom() + 6.0;
        }
        laid.rect.h = cursor - top;
        laid
    }

    fn panel_item_layout(&self, key: &BlockKey, item: &Item, inner: Rect, cursor: &mut f64, laid: &mut BlockLayout) {
        let state = self.panel.blocks.get(key);
        match item {
            Item::Group(group) => {
                let name = laid.group(&group.title);
                let folded = group.is_folded(state.and_then(|state| state.groups.get(&name).copied()));
                let heading = |rect| Heading {
                    rect,
                    group: name.clone(),
                    title: group.title.clone(),
                    detail: group.detail.clone(),
                    folded,
                    started: group.folded,
                };
                if !key.popover() {
                    laid.headings.push(heading(Rect::new(inner.x + 2.0, *cursor, inner.w - 4.0, HEADING)));
                    *cursor += HEADING;
                } else if !group.title.is_empty() {
                    // A line, then the heading under it, as the calendar's events have.
                    laid.rules.push(Rect::new(inner.x, *cursor, inner.w, 1.0));
                    laid.headings.push(heading(Rect::new(inner.x, *cursor + 8.0, inner.w, 20.0)));
                    *cursor += POPOVER_HEADING;
                }
                if !folded {
                    let total = group.items.len();
                    // A popover's are kept when they all fit, too: clipped
                    // at the screen's edge, they scroll after all.
                    let scrolls = |visible: &usize| *visible > 0 && (*visible < total || key.popover() && total > 0);
                    match group.visible.filter(scrolls) {
                        Some(visible) => {
                            let visible = visible.min(total);
                            let first = state
                                .and_then(|state| state.scrolled.get(&name).copied())
                                .unwrap_or(0)
                                .min(total - visible);
                            let top = *cursor;
                            for item in group.items.iter().skip(first).take(visible) {
                                self.panel_item_layout(key, item, inner, cursor, laid);
                            }
                            let rect = Rect::new(inner.x, top, inner.w, *cursor - top);
                            let rows = laid.rows.len().saturating_sub(visible.min(total - first))..laid.rows.len();
                            laid.lists.push(ListLayout {
                                group: name,
                                rect,
                                first,
                                visible,
                                total,
                                keys: group.items.iter().map(Item::row_key).collect(),
                                rows,
                            });
                            if key.popover() && visible < total {
                                *cursor += 8.0;
                            }
                        }
                        None => {
                            for item in &group.items {
                                self.panel_item_layout(key, item, inner, cursor, laid);
                            }
                        }
                    }
                }
                if !key.popover() {
                    *cursor += 4.0;
                }
            }
            Item::Row(row) => {
                let height = row_height(row, key.popover());
                let rect = Rect::new(inner.x, *cursor, inner.w, height);
                let switch = row
                    .switch
                    .is_some()
                    .then(|| Rect::new(rect.right() - 46.0, rect.y + (ROW - 22.0) / 2.0, 38.0, 22.0));
                let selected = row.enabled
                    && !row.levels.is_empty()
                    && state.and_then(|state| state.selected.as_ref()) == Some(&row.key);
                let trend = row
                    .trend
                    .as_ref()
                    .filter(|trend| switch.is_none() && trend.lines.iter().any(|line| line.points.len() >= 2))
                    .map(|_| Rect::new(rect.right() - ROW_TREND - 8.0, rect.y + 9.0, ROW_TREND, ROW - 18.0));
                // Buttons right to left, before the switch.
                let popover_button = key.popover().then(|| if row.icon.is_some() { (92.0, 4.0) } else { (84.0, 0.0) });
                let margin = popover_button.map_or(6.0, |(_, margin)| margin);
                let mut right = switch.map_or(rect.right() - margin, |switch| switch.x - 8.0);
                let label = Style::new(self.theme.font_size * 0.82, self.theme.text);
                let mut buttons: Vec<Rect> = row
                    .buttons
                    .iter()
                    .rev()
                    .map(|button| {
                        let width = match (button.icon.as_deref().and_then(glyph::named), popover_button) {
                            (Some(_), _) => BUTTON - 2.0,
                            (None, Some((width, _))) => width,
                            (None, None) => (self.bar_measure(&button.title, label, 160.0) + 20.0).max(48.0),
                        };
                        right -= width;
                        let top = if row.icon.is_some() || !key.popover() { (height - 28.0) / 2.0 } else { 8.0 };
                        let placed = Rect::new(right, rect.y + top, width, 28.0);
                        right -= 4.0;
                        placed
                    })
                    .collect();
                buttons.reverse();
                laid.rows.push((row.clone(), RowLayout { rect, switch, buttons, trend, selected }));
                *cursor += height;
                if selected {
                    for (index, level) in row.levels.iter().enumerate() {
                        let value = match (&self.panel.drag, &self.panel.wheeled) {
                            (Some(drag), _) if drag.key == *key && drag.row == row.key && drag.level == index => {
                                drag.value
                            }
                            (_, Some(wheeled))
                                if wheeled.key == *key
                                    && wheeled.row == row.key
                                    && wheeled.level == index
                                    && wheeled.sent.elapsed().as_secs_f64() < WHEELED_FOR =>
                            {
                                wheeled.value
                            }
                            _ => level.value,
                        };
                        laid.levels.push(LevelLayout {
                            row: row.key.clone(),
                            index,
                            level: level.clone(),
                            track: Rect::new(inner.x + 118.0, *cursor, inner.w - 118.0 - 58.0, SLIDER),
                            label: Rect::new(inner.right() - 54.0, *cursor, 48.0, SLIDER),
                            value,
                        });
                        *cursor += SLIDER;
                    }
                    *cursor += 4.0;
                }
            }
            Item::Card(card) => {
                let card_layout = card_layout(card, inner.x, *cursor + 2.0, inner.w);
                *cursor = card_layout.rect.bottom() + 6.0;
                laid.cards.push(((**card).clone(), card_layout));
            }
            Item::Banner(banner) => {
                let height = if key.popover() { POPOVER_BANNER } else { BANNER };
                laid.banners.push((banner.clone(), Rect::new(inner.x, *cursor, inner.w, height)));
                *cursor += height;
            }
            Item::Month(month) => {
                let month_layout = month_layout(month, inner.x, *cursor, inner.w);
                *cursor = month_layout.rect.bottom() + if key.popover() { 12.0 } else { 6.0 };
                laid.months.push(((**month).clone(), month_layout));
            }
            Item::Rule => {
                laid.rules.push(Rect::new(inner.x, *cursor + 6.0, inner.w, 1.0));
                *cursor += 13.0;
            }
            Item::Space(space) => *cursor += space.height.clamp(0.0, 200.0),
            Item::Text(text) => {
                let height = match text.look {
                    TextLook::Note => 26.0,
                    TextLook::Message => 56.0,
                    TextLook::Caption => 22.0,
                };
                laid.texts.push((text.clone(), Rect::new(inner.x, *cursor, inner.w, height)));
                *cursor += height;
            }
            Item::Progress(meter) => {
                laid.meters.push((meter.clone(), Rect::new(inner.x, *cursor, inner.w, 50.0)));
                *cursor += 50.0;
            }
            Item::Buttons(buttons) => {
                let count = buttons.buttons.len().max(1);
                let gap = 8.0;
                let width = (inner.w - gap * (count - 1) as f64) / count as f64;
                let rects = (0..buttons.buttons.len())
                    .map(|index| Rect::new(inner.x + index as f64 * (width + gap), *cursor + 6.0, width, 30.0))
                    .collect();
                laid.button_rows.push((buttons.clone(), rects));
                *cursor += 42.0;
            }
            Item::Field(field) => {
                let label = Rect::new(inner.x + 4.0, *cursor + 6.0, inner.w - 8.0, 24.0);
                let field_rect = Rect::new(inner.x, *cursor + FIELD_LABEL + 6.0, inner.w, FIELD_BOX);
                let reveal = field
                    .secret
                    .then(|| Rect::new(field_rect.right() - 58.0, field_rect.y + 4.0, 54.0, FIELD_BOX - 8.0));
                let buttons = field_rect.bottom() + 14.0;
                let submit = field.submit.as_ref().map(|_| Rect::new(inner.right() - 96.0, buttons, 96.0, 32.0));
                let cancel = field.cancel.as_ref().map(|_| {
                    let right = submit.map_or(inner.right(), |submit| submit.x - 8.0);
                    Rect::new(right - 96.0, buttons, 96.0, 32.0)
                });
                *cursor = field_rect.bottom() + if submit.is_some() || cancel.is_some() { FIELD_BUTTONS } else { 8.0 };
                laid.fields.push((field.clone(), FieldLayout { label, field: field_rect, reveal, cancel, submit }));
            }
        }
    }

    /// The usable buttons on the open blocks' cards, top to bottom and left
    /// to right, in the order Tab reaches them.
    pub(crate) fn panel_card_buttons(&self, layout: &PanelLayout) -> Vec<PanelButton> {
        let mut found = Vec::new();
        for laid in &layout.blocks {
            if laid.notice.is_some() {
                continue;
            }
            for (card, _) in &laid.cards {
                for (index, button) in card.buttons.iter().enumerate() {
                    if card.enabled && button.enabled && button.action.is_some() {
                        found.push(PanelButton::Card {
                            plugin: laid.key.plugin.clone(),
                            card: card.key.clone(),
                            button: index,
                        });
                    }
                }
            }
        }
        found
    }

    /// Does what a click on a plugin card's button does.
    pub(crate) fn panel_press_card_button(&mut self, layout: &PanelLayout, plugin: &str, key: &str, index: usize) {
        let action = layout
            .blocks
            .iter()
            .filter(|laid| laid.key.plugin == plugin)
            .flat_map(|laid| &laid.cards)
            .find(|(card, _)| card.key == key && card.enabled)
            .and_then(|(card, _)| card.buttons.get(index))
            .filter(|button| button.enabled)
            .and_then(|button| button.action.clone());
        if let Some(action) = action {
            self.panel_action(plugin, action);
            self.schedule_render();
        }
    }

    pub(crate) fn panel_pointer_target(&self, layout: &PanelLayout, point: Point) -> Option<crate::ui::PointerTarget> {
        use crate::ui::PointerTarget;
        let laid = layout.blocks.iter().find(|block| block.rect.contains(point))?;
        let block = self.block(&laid.key)?;
        let key = laid.key.clone();
        let act = |rect: Rect, action: &Option<ActionKind>| {
            action.clone().map(|action| PointerTarget::button(rect, PointerAction::Act(key.clone(), action)))
        };
        for (index, tab) in laid.tabs.iter().enumerate() {
            if tab.contains(point) {
                return Some(PointerTarget::button(*tab, PointerAction::View(key, index)));
            }
        }
        for (button, rect) in block.buttons.iter().zip(&laid.header_buttons) {
            if rect.contains(point) {
                return if button.enabled { act(*rect, &button.action) } else { None };
            }
        }
        if let (Some(rect), Some(switch)) = (laid.switch, &block.switch)
            && rect.contains(point)
        {
            return act(rect, &switch.action);
        }
        for (field, field_layout) in &laid.fields {
            let field_id = field.key.clone();
            if let Some(reveal) = field_layout.reveal.filter(|reveal| reveal.contains(point)) {
                return Some(PointerTarget::button(reveal, PointerAction::Reveal(key, field_id)));
            }
            if field_layout.field.contains(point) {
                return Some(PointerTarget::new(
                    field_layout.field,
                    PointerAction::Field(key, field_id),
                    smithay::input::pointer::CursorIcon::Text,
                ));
            }
            if let Some(submit) = field_layout.submit.filter(|submit| submit.contains(point)) {
                return Some(PointerTarget::button(submit, PointerAction::Submit(key, field_id)));
            }
            if let Some(cancel) = field_layout.cancel.filter(|cancel| cancel.contains(point)) {
                return field.cancel.as_ref().and_then(|cancel_action| act(cancel, &cancel_action.action));
            }
        }
        if key.popover() && laid.header.contains(point) {
            // Neither folded nor moved; its notice still acts.
            return block.notice.as_ref().and_then(|notice| act(laid.header, &notice.action));
        }
        let plugin = key.plugin.clone();
        if laid.header.contains(point) {
            // Held on press so it can be dragged; a click acts on release.
            return Some(PointerTarget::new(
                laid.header,
                PointerAction::Hold(plugin),
                smithay::input::pointer::CursorIcon::Pointer,
            ));
        }
        if let Some(notice) = &block.notice {
            let below = laid.header.bottom();
            return act(Rect::new(laid.rect.x, below, laid.rect.w, laid.rect.bottom() - below), &notice.action);
        }
        if let (Some((_, rects)), Some(footer)) = (&laid.footer, &block.footer) {
            for (rect, action) in rects.iter().zip(&footer.actions) {
                if rect.contains(point) {
                    return if action.enabled { act(*rect, &action.action) } else { None };
                }
            }
        }
        for (card, card_layout) in &laid.cards {
            if card_layout.rect.contains(point) {
                return self.panel_card_pointer_target(&key, card, card_layout, point);
            }
        }
        for (buttons, rects) in &laid.button_rows {
            for (action, rect) in buttons.buttons.iter().zip(rects) {
                if rect.contains(point) {
                    return if action.enabled { act(*rect, &action.action) } else { None };
                }
            }
        }
        for (month, month_layout) in &laid.months {
            if let Some((rect, action)) = month_action_at(month, month_layout, point) {
                return Some(PointerTarget::button(rect, PointerAction::Act(key, action)));
            }
        }
        for Heading { rect, group, folded, started, .. } in &laid.headings {
            if rect.contains(point) {
                return Some(PointerTarget::button(
                    *rect,
                    PointerAction::Group(key, group.clone(), block::Fold { folded: !folded, started: *started }),
                ));
            }
        }
        for level in &laid.levels {
            let rect = grown(level.track, 8.0, 0.0);
            if rect.contains(point) {
                return Some(PointerTarget::new(
                    rect,
                    PointerAction::Level { key, row: level.row.clone(), level: level.index, track: level.track },
                    smithay::input::pointer::CursorIcon::EwResize,
                ));
            }
        }
        for (row, row_layout) in &laid.rows {
            if !row.enabled || !row_layout.rect.contains(point) {
                continue;
            }
            if let (Some(switch), Some(action)) =
                (row_layout.switch, row.switch.as_ref().and_then(|switch| switch.action.as_ref()))
            {
                let area = Rect::new(switch.x - 8., row_layout.rect.y, switch.w + 16., row_layout.rect.h);
                if area.contains(point) {
                    return Some(PointerTarget::button(area, PointerAction::Act(key, action.clone())));
                }
            }
            for (button, rect) in row.buttons.iter().zip(&row_layout.buttons) {
                if rect.contains(point) {
                    return if button.enabled { act(*rect, &button.action) } else { None };
                }
            }
            if !row.levels.is_empty() {
                return Some(PointerTarget::button(row_layout.rect, PointerAction::Select(key, row.key.clone())));
            }
            if row.action.is_some() {
                return act(row_layout.rect, &row.action);
            }
        }
        None
    }

    fn panel_card_pointer_target(
        &self,
        key: &BlockKey,
        card: &Card,
        laid: &CardLayout,
        point: Point,
    ) -> Option<crate::ui::PointerTarget> {
        let (rect, action) = card_action_at(card, laid, point)?;
        Some(crate::ui::PointerTarget::button(rect, PointerAction::Act(key.clone(), action)))
    }

    pub fn draw_panel_blocks(&self, painter: &mut Painter, layout: &PanelLayout, pointer: Point) {
        let reorder = self.panel.reorder.as_ref().filter(|reorder| reorder.dragging);
        // While a block is dragged, nothing under the pointer lights up.
        let hover = if reorder.is_some() { Point::new(f64::NEG_INFINITY, f64::NEG_INFINITY) } else { pointer };
        for laid in &layout.blocks {
            if let Some(block) = self.block(&laid.key) {
                self.panel_draw_block(painter, &block, laid, hover, None);
            }
        }
        if let Some(reorder) = reorder {
            self.panel_draw_reorder(painter, layout, reorder, pointer);
        }
    }

    /// A dragged block stays faded where it was, a line shows where it
    /// would go and its header follows the pointer.
    fn panel_draw_reorder(&self, painter: &mut Painter, layout: &PanelLayout, reorder: &Reorder, pointer: Point) {
        let Some(dragged) = layout.blocks.iter().find(|laid| laid.key.plugin == reorder.plugin) else { return };
        let Some(block) = self.panel_block(&reorder.plugin) else { return };
        let theme = &self.theme;
        painter.fill(dragged.rect, theme.background.alpha(0.55), theme.radius);
        let top = pointer.y - reorder.grab;
        let header = Rect::new(dragged.header.x, top + 4.0, dragged.header.w, HEADER);
        painter.shape(
            header,
            Shape {
                border_width: 1.0,
                border: theme.accent.alpha(0.6),
                glow_radius: 12.0,
                glow: theme.background.alpha(0.5),
                ..Shape::filled(theme.surface_raised, theme.radius)
            },
        );
        painter.glyph(
            icon(block.icon.as_deref()),
            Rect::new(header.x + 8.0, header.y, 24.0, header.h),
            16,
            theme.accent,
        );
        painter.text(
            &block.title,
            Rect::new(header.x + 38.0, header.y, header.w - 46.0, header.h),
            Style::new(theme.font_size, theme.text).bold(),
        );
        // Over the header, which would hide it when dropping close by.
        if let Some((from, slot)) = drop_slot(layout, &reorder.plugin, pointer.y)
            && slot != from
            && slot != from + 1
        {
            let line_y = match slot.checked_sub(1).and_then(|above| layout.blocks.get(above)) {
                Some(above) => above.rect.bottom() + GAP / 2.0,
                None => layout.rect.y - GAP / 2.0,
            };
            painter.fill(Rect::new(layout.rect.x + 4.0, line_y - 1.5, layout.rect.w - 8.0, 3.0), theme.accent, 1.5);
        }
    }

    /// One block. `focus` is the control chosen with the keyboard in a
    /// popover; the panel's own choice comes from the notification panel.
    fn panel_draw_block(
        &self,
        painter: &mut Painter,
        block: &Block,
        laid: &BlockLayout,
        pointer: Point,
        focus: Option<Rect>,
    ) {
        let theme = &self.theme;
        let popover = laid.key.popover();
        if !popover {
            painter.shape(
                laid.rect,
                Shape { border_width: 1.0, border: theme.border, ..Shape::filled(theme.surface, theme.radius) },
            );
        }
        let header = laid.header;
        if popover {
            self.popover_draw_header(painter, block, laid, pointer, focus);
        } else {
            if !popover
                && block.notice.is_none()
                && header.contains(pointer)
                && !laid.tabs.iter().chain(&laid.header_buttons).any(|control| control.contains(pointer))
            {
                painter.fill(header, theme.surface_raised, theme.radius);
            }
            if header.h > 0.0 {
                painter.glyph(
                    icon(block.icon.as_deref()),
                    Rect::new(header.x + 8.0, header.y, 24.0, header.h),
                    16,
                    theme.accent,
                );
            }
            let title = Style::new(theme.font_size, theme.text).bold();
            let (title_w, _) = painter.text(&block.title, Rect::new(header.x + 38.0, header.y, 160.0, header.h), title);
            let summary =
                if laid.folded { &block.summary } else { block.summary_open.as_ref().unwrap_or(&block.summary) };
            let controls = laid.tabs.first().or(laid.header_buttons.first()).map(|control| control.x);
            let right = controls.unwrap_or(header.right() - if popover { 8.0 } else { 40.0 }) - 6.0;
            let summary_x = header.x + 46.0 + title_w;
            painter.text(
                summary,
                Rect::new(summary_x, header.y, (right - summary_x).max(10.0), header.h),
                Style::new(theme.font_size * 0.88, theme.muted),
            );
            for (button, rect) in block.buttons.iter().zip(&laid.header_buttons) {
                let look = button_look(button.primary, button.warning, Look::Quiet);
                let usable = button.enabled && button.action.is_some();
                let drawn = match button.icon.as_deref().and_then(glyph::named) {
                    Some(name) => Button::glyph(name, look),
                    None => Button::new(&button.title, look),
                };
                painter.button(
                    *rect,
                    drawn.enabled(usable).focused(focus == Some(*rect)),
                    usable && rect.contains(pointer),
                );
            }
            if let (Some(rect), Some(switch)) = (laid.switch, &block.switch) {
                draw_switch(painter, rect, switch.checked, switch.pending, switch.action.is_some());
                if focus == Some(rect) {
                    focus_ring(painter, theme, rect);
                }
            }
            if block.notice.is_none() && !popover {
                let chevron = if laid.folded { glyph::CHEVRON_RIGHT } else { glyph::CHEVRON_DOWN };
                painter.glyph(chevron, Rect::new(header.right() - 34.0, header.y, 28.0, header.h), 13, theme.muted);
            }
            if let (Some(first), Some(last)) = (laid.tabs.first(), laid.tabs.last()) {
                painter.shape(
                    Rect::new(first.x, first.y, last.right() - first.x, first.h),
                    Shape {
                        border_width: 1.0,
                        border: theme.border,
                        ..Shape::filled(theme.background.alpha(0.4), 6.0)
                    },
                );
                let chosen = self.panel.blocks.get(&laid.key).map_or(0, |state| state.view).min(laid.tabs.len() - 1);
                for (index, (rect, view)) in laid.tabs.iter().zip(&block.views).enumerate() {
                    if index == chosen {
                        painter.fill(
                            Rect::new(rect.x + 2.0, rect.y + 2.0, rect.w - 4.0, rect.h - 4.0),
                            theme.surface_raised,
                            4.0,
                        );
                        painter.fill(
                            Rect::new(rect.x + 8.0, rect.bottom() - 4.0, rect.w - 16.0, 2.0),
                            theme.accent,
                            1.0,
                        );
                    }
                    let colour = if index == chosen { theme.text } else { theme.muted };
                    painter.text(&view.title, *rect, Style::new(theme.font_size * 0.82, colour).align(Align::Centre));
                }
            }
        }
        if let (Some(rect), Some(notice)) = (laid.notice, &block.notice) {
            painter.text(&notice.text, rect, Style::new(theme.font_size * 0.9, theme.muted));
            return;
        }
        let chosen = self.chosen_panel_button();
        for (card, card_layout) in &laid.cards {
            // The button chosen with Tab has the focus ring.
            let focused = match chosen {
                Some(PanelButton::Card { plugin, card: key, button })
                    if !popover && *plugin == laid.key.plugin && *key == card.key =>
                {
                    Some(*button)
                }
                _ => card_layout.buttons.iter().position(|rect| Some(*rect) == focus),
            };
            self.panel_draw_card(painter, card, card_layout, pointer, focused);
        }
        for rule in &laid.rules {
            painter.fill(*rule, theme.border, 0.0);
        }
        for Heading { rect, title, detail, folded, .. } in &laid.headings {
            let size = if popover { 0.7 } else { 0.78 };
            let style = Style::new(theme.font_size * size, theme.muted).bold();
            let (width, _) = painter.text(&title.to_uppercase(), *rect, style);
            if *folded {
                painter.glyph(
                    glyph::CHEVRON_RIGHT,
                    Rect::new(rect.x + width + 4.0, rect.y, 14.0, rect.h),
                    10,
                    theme.muted,
                );
            }
            if let Some(detail) = detail {
                let style = Style::new(theme.font_size * 0.78, theme.muted);
                let (width, _) = painter.measure(detail, 120.0, style);
                painter.text(detail, Rect::new(rect.right() - width - 4.0, rect.y, width + 4.0, rect.h), style);
            }
        }
        for (banner, rect) in &laid.banners {
            let (title, detail) = if popover { ((4.0, 6.0), (6.0, 50.0)) } else { ((6.0, 4.0), (8.0, 48.0)) };
            painter.text(
                &banner.title,
                Rect::new(rect.x + title.0, rect.y + title.1, rect.w - 12.0, 46.0),
                Style::new(theme.font_size * 2.6, theme.text).weight(300),
            );
            painter.text(
                &banner.detail,
                Rect::new(rect.x + detail.0, rect.y + detail.1, rect.w - 12.0, 24.0),
                Style::new(theme.font_size, theme.muted),
            );
        }
        for (text, rect) in &laid.texts {
            let colour = if text.alert { theme.danger } else { theme.muted };
            let style = match text.look {
                TextLook::Note => Style::new(theme.font_size * 0.84, colour),
                TextLook::Message => Style::new(theme.font_size * 0.9, colour).align(Align::Centre),
                TextLook::Caption => Style::new(theme.font_size * 0.84, colour.alpha(0.8)).align(Align::Centre),
            };
            painter.text(&text.text, *rect, style);
        }
        for (meter, rect) in &laid.meters {
            painter.text(
                &meter.title,
                Rect::new(rect.x, rect.y, rect.w, 20.0),
                Style::new(theme.font_size * 0.92, theme.text).bold(),
            );
            painter.text(
                &meter.detail,
                Rect::new(rect.x, rect.y + 18.0, rect.w, 18.0),
                Style::new(theme.font_size * 0.84, theme.muted),
            );
            let track = Rect::new(rect.x, rect.y + 40.0, rect.w, 4.0);
            painter.fill(track, theme.border, 2.0);
            let share = (meter.value / 100.0).clamp(0.04, 1.0);
            let filled = Rect::new(track.x, track.y, track.w * share, track.h);
            painter.shape(filled, Shape { fill: theme.accent_fill(), ..Shape::filled(theme.accent, 2.0) });
        }
        for (buttons, rects) in &laid.button_rows {
            for (action, rect) in buttons.buttons.iter().zip(rects) {
                let usable = action.enabled && action.action.is_some();
                let look = button_look(action.primary, action.warning, Look::Plain);
                let drawn = Button::new(&action.title, look).enabled(usable).focused(focus == Some(*rect));
                painter.button(*rect, drawn, usable && rect.contains(pointer));
            }
        }
        for (month, month_layout) in &laid.months {
            self.panel_draw_month(painter, month, month_layout, pointer, focus);
        }
        for (row, row_layout) in &laid.rows {
            self.panel_draw_row(painter, row, row_layout, pointer, focus, popover);
        }
        for list in laid.lists.iter().filter(|list| list.visible < list.total) {
            // Where the rows shown are in the whole group.
            let track = Rect::new(list.rect.right() + 4.0, list.rect.y + 4.0, 3.0, (list.rect.h - 8.0).max(8.0));
            let share = list.visible as f64 / list.total as f64;
            let thumb_h = (track.h * share).max(16.0).min(track.h);
            let travel = (list.total - list.visible) as f64;
            let thumb_y = track.y + (track.h - thumb_h) * list.first as f64 / travel.max(1.0);
            painter.fill(Rect::new(track.x, thumb_y, track.w, thumb_h), theme.muted.alpha(0.4), 1.5);
        }
        for (field, field_layout) in &laid.fields {
            self.panel_draw_field(painter, &laid.key, field, field_layout, pointer, focus);
        }
        for level in &laid.levels {
            self.panel_draw_level(painter, &laid.key, level, pointer);
        }
        if popover {
            self.popover_draw_footer(painter, block, laid, pointer, focus);
            return;
        }
        if let (Some((rect, actions)), Some(footer)) = (&laid.footer, &block.footer) {
            let dot = Rect::new(rect.x + 6.0, rect.y + rect.h / 2.0 - 3.0, 6.0, 6.0);
            painter.fill(dot, if footer.good { theme.accent } else { theme.muted }, 3.0);
            let text_right = actions.first().map_or(rect.right(), |first| first.x - 6.0);
            painter.text(
                &footer.text,
                Rect::new(rect.x + 18.0, rect.y, (text_right - rect.x - 18.0).max(10.0), rect.h),
                Style::new(theme.font_size * 0.8, theme.muted),
            );
            for (button, action) in actions.iter().zip(&footer.actions) {
                let usable = action.enabled && action.action.is_some();
                let look = button_look(action.primary, action.warning, Look::Quiet);
                let drawn = Button::new(&action.title, look).enabled(usable).focused(focus == Some(*button));
                painter.button(*button, drawn, usable && button.contains(pointer));
            }
        }
    }

    /// A month: its name and arrows, the weekdays, the week numbers and the
    /// days, today in the accent, the selected day ringed and marked days
    /// dotted.
    fn panel_draw_month(
        &self,
        painter: &mut Painter,
        month: &Month,
        laid: &MonthLayout,
        pointer: Point,
        focus: Option<Rect>,
    ) {
        let theme = &self.theme;
        let name = crate::bar::MONTHS.get(month.month.saturating_sub(1) as usize).copied().unwrap_or_default();
        let title_style = Style::new(theme.font_size * 1.05, theme.text).bold();
        painter.text(&format!("{name} {}", month.year), laid.title, title_style);
        for (rect, sign, action) in
            [(laid.previous, glyph::CHEVRON_LEFT, &month.previous), (laid.next, glyph::CHEVRON_RIGHT, &month.next)]
        {
            let usable = action.is_some();
            let drawn = Button::glyph(sign, Look::Quiet).enabled(usable).focused(focus == Some(rect));
            painter.button(rect, drawn, usable && rect.contains(pointer));
        }
        let small = Style::new(theme.font_size * 0.74, theme.muted).align(Align::Centre);
        let cell_w = laid.names.w / 8.0;
        for (index, weekday) in ["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su"].iter().enumerate() {
            let cell = Rect::new(laid.names.x + (index + 1) as f64 * cell_w, laid.names.y, cell_w, laid.names.h);
            painter.text(weekday, cell, small.bold());
        }
        let today = month.today.as_deref().and_then(parse_date);
        let selected = month.selected.as_deref().and_then(parse_date);
        let marked: HashSet<i64> = month.marked.iter().filter_map(|date| parse_date(date)).collect();
        for (index, (cell, day)) in laid.days.iter().enumerate() {
            let weekday = index % 7;
            if weekday == 0 {
                let number = Rect::new(laid.names.x, cell.y, cell_w, cell.h);
                painter.text(&crate::bar::iso_week(*day).to_string(), number, small.colour(theme.muted.alpha(0.6)));
            }
            let (_, cell_month, dom) = crate::bar::civil_from_days(*day);
            let inside = cell_month as u32 == month.month;
            let style = Style::new(theme.font_size * 0.92, if inside { theme.text } else { theme.muted.alpha(0.5) })
                .align(Align::Centre);
            let mark = Rect::new(cell.x + (cell.w - 30.0) / 2.0, cell.y + 2.0, 30.0, 30.0);
            if selected == Some(*day) {
                let ring = Rect::new(mark.x - 2.0, mark.y - 2.0, mark.w + 4.0, mark.h + 4.0);
                painter.shape(
                    ring,
                    Shape {
                        border_width: 1.5,
                        border: theme.accent.alpha(0.9),
                        ..Shape::filled(Colour::TRANSPARENT, 17.0)
                    },
                );
            }
            if today == Some(*day) {
                painter.shape(
                    mark,
                    Shape {
                        radius: 15.0,
                        fill: theme.accent_fill(),
                        glow_radius: theme.glow * 0.5,
                        glow: theme.accent.alpha(0.3),
                        ..Default::default()
                    },
                );
                painter.text(&dom.to_string(), *cell, style.colour(theme.on_accent).bold());
            } else {
                let style = if weekday >= 5 && inside { style.colour(theme.text.alpha(0.7)) } else { style };
                painter.text(&dom.to_string(), *cell, style);
            }
            if marked.contains(day) {
                let colour = if today == Some(*day) {
                    theme.on_accent
                } else {
                    theme.accent.alpha(if inside { 0.9 } else { 0.4 })
                };
                painter.fill(Rect::new(cell.center().x - 2.0, cell.y + 25.0, 4.0, 4.0), colour, 2.0);
            }
        }
    }

    /// A compact line: an outlined tag in the row's tint, the detail after
    /// it and the value at the right, as the updates by kind are.
    fn draw_tag_row(&self, painter: &mut Painter, row: &Row, tag: &str, rect: Rect) {
        let theme = &self.theme;
        let (_, colour) = tint(theme, row.tint);
        let badge = Rect::new(rect.x, rect.y + 5.0, 66.0, 18.0);
        painter.shape(
            badge,
            Shape { border_width: 1.0, border: colour.alpha(0.7), ..Shape::filled(colour.alpha(0.1), 4.0) },
        );
        painter.text(
            &tag.to_uppercase(),
            badge,
            Style::new(theme.font_size * 0.66, colour).bold().align(Align::Centre),
        );
        let small = Style::new(theme.font_size * 0.84, theme.muted);
        painter.text(&row.detail, Rect::new(rect.x + 76.0, rect.y, rect.w - 110.0, rect.h), small);
        if let Some(value) = &row.value {
            let body = Style::new(theme.font_size * 0.92, theme.text).bold();
            painter.text(value, Rect::new(rect.right() - 30.0, rect.y, 30.0, rect.h), body);
        }
    }

    /// An event: a thin bar in the tint, faint unless the row is lit, the
    /// title and the detail under it.
    fn draw_stripe_row(&self, painter: &mut Painter, row: &Row, rect: Rect) {
        let theme = &self.theme;
        let lit = row.tint == Tint::Accent;
        let (_, colour) = tint(theme, row.tint);
        painter.fill(
            Rect::new(rect.x, rect.y + 3.0, 3.0, rect.h - 12.0),
            colour.alpha(if lit { 0.9 } else { 0.35 }),
            1.5,
        );
        let left = rect.x + 12.0;
        let title_colour = if row.alert { theme.danger } else { theme.text };
        painter.text(
            &row.title,
            Rect::new(left, rect.y, rect.w - 12.0, 20.0),
            Style::new(theme.font_size * 0.9, title_colour),
        );
        let detail_colour = if row.alert { theme.danger } else { theme.muted };
        painter.text(
            &row.detail,
            Rect::new(left, rect.y + 18.0, rect.w - 12.0, 18.0),
            Style::new(theme.font_size * 0.74, detail_colour),
        );
    }

    /// A popover's row: its icon in a badge over a title and a detail, lit
    /// in the accent (a bold title, the detail in the accent) when its tint
    /// is; without an icon, a line of text over a smaller one.
    fn draw_popover_row(
        &self,
        painter: &mut Painter,
        row: &Row,
        laid: &RowLayout,
        pointer: Point,
        focus: Option<Rect>,
    ) {
        let theme = &self.theme;
        let rect = laid.rect;
        let lit = row.tint == Tint::Accent;
        let right = laid.buttons.first().or(laid.switch.as_ref()).map_or(rect.right(), |control| control.x);
        let mut text_right = right - 4.0;
        if let Some(mark) = row.mark.as_deref().and_then(glyph::named) {
            let place = Rect::new(rect.right() - 30.0, rect.y, 24.0, rect.h);
            painter.glyph(mark, place, 13, theme.muted.alpha(0.8));
            text_right = text_right.min(place.x);
        }
        if row.icon.is_none() {
            let body = Style::new(theme.font_size * 0.92, if row.dim { theme.muted } else { theme.text });
            painter.text(&row.title, Rect::new(rect.x, rect.y + 4.0, text_right - rect.x, 20.0), body);
            let small = Style::new(theme.font_size * 0.84, if row.alert { theme.danger } else { theme.muted });
            painter.text(&row.detail, Rect::new(rect.x, rect.y + 22.0, text_right - rect.x, 18.0), small);
        } else {
            let badge = Rect::new(rect.x + 6.0, rect.y + 8.0, 28.0, 28.0);
            let (fill, colour) = tint(theme, row.tint);
            painter.fill(badge, fill, 6.0);
            if row.icon.as_deref().is_some_and(|name| name.starts_with("glyph:wifi-")) {
                painter.glyph(glyph::WIFI, badge, 15, colour.alpha(0.3));
            }
            painter.glyph(icon(row.icon.as_deref()), badge, 15, colour);
            let text_x = badge.right() + 10.0;
            let width = (text_right - text_x).max(1.0);
            let title = Style::new(theme.font_size * 0.92, if row.dim { theme.muted } else { theme.text });
            painter.text(
                &row.title,
                Rect::new(text_x, rect.y + 5.0, width, 18.0),
                if lit { title.bold() } else { title },
            );
            let detail_colour = match () {
                _ if row.alert => theme.danger.alpha(0.85),
                _ if lit => theme.accent,
                _ => theme.muted,
            };
            painter.text(
                &row.detail,
                Rect::new(text_x, rect.y + 22.0, width, 16.0),
                Style::new(theme.font_size * 0.78, detail_colour),
            );
        }
        if let Some(value) = &row.value {
            let body = Style::new(theme.font_size * 0.92, theme.text).bold();
            painter.text(value, Rect::new(right - 34.0, rect.y, 30.0, rect.h), body);
        }
        if let (Some(place), Some(switch)) = (laid.switch, &row.switch) {
            draw_switch(painter, place, switch.checked, switch.pending, row.enabled);
            if focus == Some(place) {
                focus_ring(painter, theme, place);
            }
        }
        for (button, place) in row.buttons.iter().zip(&laid.buttons) {
            let usable = row.enabled && button.enabled && button.action.is_some();
            let look = button_look(button.primary, button.warning, Look::Plain);
            let drawn = match button.icon.as_deref().and_then(glyph::named) {
                Some(name) => Button::glyph(name, look),
                None => Button::new(&button.title, look),
            };
            painter.button(
                *place,
                drawn.enabled(usable).focused(focus == Some(*place)),
                usable && place.contains(pointer),
            );
        }
    }

    /// A field: its label, the box with the text (dots for a hidden
    /// secret), Show or Hide, and its buttons.
    fn panel_draw_field(
        &self,
        painter: &mut Painter,
        key: &BlockKey,
        field: &Field,
        laid: &FieldLayout,
        pointer: Point,
        focus: Option<Rect>,
    ) {
        let theme = &self.theme;
        painter.text(&field.label, laid.label, Style::new(theme.font_size * 0.9, theme.text));
        painter.shape(
            laid.field,
            Shape {
                border_width: 1.0,
                border: theme.accent.alpha(0.8),
                ..Shape::filled(theme.background, theme.radius)
            },
        );
        let state = self.panel.fields.get(&(key.clone(), field.key.clone()));
        let reveal = state.is_some_and(|state| state.reveal) || !field.secret;
        let size = theme.font_size * 0.92;
        let text_w = (laid.field.w - if field.secret { 70.0 } else { 20.0 }) as f32;
        let empty = crate::text_input::TextInput::new(field.initial());
        let input = state.map_or(&empty, |state| &state.input);
        if input.text.is_empty() {
            painter.text(
                if field.secret && field.saved == Some(true) { "Saved" } else { &field.placeholder },
                Rect::new(laid.field.x + 10.0, laid.field.y, f64::from(text_w), laid.field.h),
                Style::new(size, theme.muted.alpha(0.7)),
            );
        }
        let (shown, cursor, anchor) = masked(input, reveal);
        let look = crate::text::Field { cursor, anchor, visible: true, accent: theme.accent.straight_rgba8() };
        if let Some(image) = self.text.borrow_mut().field(&shown, &theme.font, size, theme.text, text_w, look) {
            painter.image(&image.buffer, (laid.field.x + 10.0, laid.field.y + (laid.field.h - image.height) / 2.0));
        }
        if let Some(rect) = laid.reveal {
            let label = if reveal { "Hide" } else { "Show" };
            if key.popover() {
                // Small and quiet in a popover, matching the network card.
                let colour = if rect.contains(pointer) { theme.text } else { theme.muted };
                painter.text(label, rect, Style::new(theme.font_size * 0.8, colour).align(Align::Centre));
            } else {
                let drawn = Button::new(label, Look::Quiet).focused(focus == Some(rect));
                painter.button(rect, drawn, rect.contains(pointer));
            }
        }
        for (rect, action) in [(laid.cancel, &field.cancel), (laid.submit, &field.submit)] {
            if let (Some(rect), Some(action)) = (rect, action) {
                let usable = action.enabled && action.action.is_some();
                let look = button_look(action.primary, action.warning, Look::Plain);
                let drawn = Button::new(&action.title, look).enabled(usable).focused(focus == Some(rect));
                painter.button(rect, drawn, usable && rect.contains(pointer));
            }
        }
    }

    fn panel_draw_row(
        &self,
        painter: &mut Painter,
        row: &Row,
        laid: &RowLayout,
        pointer: Point,
        focus: Option<Rect>,
        popover: bool,
    ) {
        let theme = &self.theme;
        let acts = row.switch.is_some() || !row.levels.is_empty() || row.action.is_some();
        if laid.selected || focus == Some(laid.rect) {
            painter.fill(laid.rect, theme.accent.alpha(0.12), theme.radius);
        } else if row.enabled && laid.rect.contains(pointer) && acts {
            painter.fill(laid.rect, theme.surface_raised, theme.radius);
        }
        if let Some(tag) = &row.tag {
            self.draw_tag_row(painter, row, tag, laid.rect);
            return;
        }
        if row.stripe {
            self.draw_stripe_row(painter, row, laid.rect);
            return;
        }
        if popover {
            self.draw_popover_row(painter, row, laid, pointer, focus);
            return;
        }
        let badge = Rect::new(laid.rect.x + 6.0, laid.rect.y + 6.0, 28.0, 28.0);
        let (fill, colour) = tint(theme, row.tint);
        painter.fill(badge, fill, 6.0);
        // A signal's strength shows over the whole signal, dimmed.
        if row.icon.as_deref().is_some_and(|name| name.starts_with("glyph:wifi-")) {
            painter.glyph(glyph::WIFI, badge, 15, colour.alpha(0.3));
        }
        painter.glyph(icon(row.icon.as_deref()), badge, 15, colour);
        let text_x = badge.right() + 10.0;
        let mut right = laid
            .buttons
            .first()
            .or(laid.switch.as_ref())
            .or(laid.trend.as_ref())
            .map_or(laid.rect.right(), |control| control.x);
        if let Some(mark) = row.mark.as_deref().and_then(glyph::named) {
            right -= 26.0;
            painter.glyph(mark, Rect::new(right, laid.rect.y, 24.0, laid.rect.h), 13, theme.muted.alpha(0.8));
        }
        if let Some(value) = row.value.as_ref().filter(|_| laid.switch.is_none() && laid.trend.is_none()) {
            let style = Style::new(theme.font_size * 0.92, theme.text).bold();
            let (width, _) = painter.measure(value, 120.0, style);
            right -= width + 10.0;
            painter.text(value, Rect::new(right, laid.rect.y, width + 4.0, laid.rect.h), style);
        }
        let text_w = right - text_x - 8.0;
        let name_colour = if row.dim { theme.text.alpha(0.72) } else { theme.text };
        painter.text(
            &row.title,
            Rect::new(text_x, laid.rect.y + 3.0, text_w, 18.0),
            Style::new(theme.font_size * 0.92, name_colour),
        );
        let detail_colour = if row.alert { theme.danger.alpha(0.85) } else { theme.muted };
        painter.text(
            &row.detail,
            Rect::new(text_x, laid.rect.y + 20.0, text_w, 16.0),
            Style::new(theme.font_size * 0.78, detail_colour),
        );
        if let (Some(rect), Some(switch)) = (laid.switch, &row.switch) {
            draw_switch(painter, rect, switch.checked, switch.pending, row.enabled);
            if focus == Some(rect) {
                focus_ring(painter, theme, rect);
            }
        }
        for (button, rect) in row.buttons.iter().zip(&laid.buttons) {
            let usable = row.enabled && button.enabled && button.action.is_some();
            let look = button_look(button.primary, button.warning, Look::Plain);
            let drawn = match button.icon.as_deref().and_then(glyph::named) {
                Some(name) => Button::glyph(name, look),
                None => Button::new(&button.title, look),
            };
            painter.button(
                *rect,
                drawn.enabled(usable).focused(focus == Some(*rect)),
                usable && rect.contains(pointer),
            );
        }
        if let (Some(rect), Some(trend)) = (laid.trend, &row.trend) {
            draw_trend(painter, rect, trend);
        }
    }

    fn panel_draw_level(&self, painter: &mut Painter, key: &BlockKey, level: &LevelLayout, pointer: Point) {
        let theme = &self.theme;
        let track = level.track;
        painter.text(
            &level.level.title,
            Rect::new(track.x - 74.0, track.y, 72.0, track.h),
            Style::new(theme.font_size * 0.82, theme.muted),
        );
        let held = self
            .panel
            .drag
            .as_ref()
            .is_some_and(|drag| drag.key == *key && drag.row == level.row && drag.level == level.index);
        let active = held || grown(track, 8.0, 0.0).contains(pointer);
        match level.level.look {
            LevelLook::Warmth => {
                let bar = Rect::new(track.x, track.y + track.h / 2.0 - 2.0, track.w, 4.0);
                painter.shape(
                    bar,
                    Shape {
                        radius: 2.0,
                        fill: (Colour([1.0, 0.70, 0.42, 1.0]), Colour([0.81, 0.89, 1.0, 1.0])),
                        ..Default::default()
                    },
                );
                let centre = bar.x + bar.w * f64::from(level.value.min(100)) / 100.0;
                let radius = if active { 8.0 } else { 6.0 };
                painter.fill(
                    Rect::new(centre - radius, bar.y + 2.0 - radius, radius * 2.0, radius * 2.0),
                    theme.text,
                    radius as f32,
                );
            }
            LevelLook::Plain => level_bar(painter, track, level.value, 100, false, Some(active)),
        }
        painter.text(
            &level.level.label(level.value),
            level.label,
            Style::new(theme.font_size * 0.82, theme.text).align(Align::Centre),
        );
    }

    fn panel_draw_card(
        &self,
        painter: &mut Painter,
        card: &Card,
        laid: &CardLayout,
        pointer: Point,
        focused: Option<usize>,
    ) {
        self.draw_plugin_card_focused(painter, card, laid, pointer, self.theme.surface_raised.alpha(0.5), focused);
    }

    /// A card on a surface of its own colour: the panel's lie on their
    /// block, the launcher's on the desktop.
    pub(crate) fn draw_plugin_card(
        &self,
        painter: &mut Painter,
        card: &Card,
        laid: &CardLayout,
        pointer: Point,
        fill: Colour,
    ) {
        self.draw_plugin_card_focused(painter, card, laid, pointer, fill, None);
    }

    /// A card, with a focus ring on the button at `focused`.
    fn draw_plugin_card_focused(
        &self,
        painter: &mut Painter,
        card: &Card,
        laid: &CardLayout,
        pointer: Point,
        fill: Colour,
        focused: Option<usize>,
    ) {
        let theme = &self.theme;
        painter
            .shape(laid.rect, Shape { border_width: 1.0, border: theme.border, ..Shape::filled(fill, theme.radius) });
        let main = Rect::new(laid.rect.x, laid.title.y - 4.0, laid.rect.w, CARD - 16.0);
        let (_, colour) = tint(theme, card.tint);
        let picture = card.image.as_deref().and_then(|src| self.card_picture(src));
        if let Some((buffer, size)) = picture {
            let room = Rect::new(main.x + 2.0, main.y + (main.h - CARD_IMAGE) / 2.0, CARD_IMAGE, CARD_IMAGE);
            painter.image_scaled(&buffer, size, crate::dashboard::fit(size, room));
        } else {
            painter.glyph(icon(card.icon.as_deref()), Rect::new(main.x + 6.0, main.y, 28.0, main.h), 20, colour);
        }
        if !card.value.is_empty() {
            painter.text(
                &card.value,
                Rect::new(main.x + 38.0, main.y + 2.0, VALUE, 30.0),
                Style::new(theme.font_size * 1.8, theme.text).weight(300),
            );
        }
        let hover_title = card.title_action.is_some() && laid.title.contains(pointer);
        let title_colour = if hover_title { theme.text } else { theme.text.alpha(0.85) };
        painter.text(
            &card.title,
            Rect::new(laid.title.x, main.y + 4.0, laid.title.w, 18.0),
            Style::new(theme.font_size * 0.88, title_colour),
        );
        if let Some(detail) = &card.detail {
            painter.text(
                detail,
                Rect::new(laid.title.x, main.y + 22.0, laid.title.w, 20.0),
                Style::new(theme.font_size * 0.8, theme.muted),
            );
        }
        for (index, (button, rect)) in card.buttons.iter().zip(&laid.buttons).enumerate() {
            if button.hover && !laid.rect.contains(pointer) && focused != Some(index) {
                continue;
            }
            let usable = card.enabled && button.enabled && button.action.is_some();
            let look = button_look(button.primary, button.warning, Look::Quiet);
            let drawn = match button.icon.as_deref().and_then(glyph::named) {
                Some(glyph) => Button::glyph(glyph, look).round(),
                None => Button::new(&button.title, look),
            };
            let drawn = drawn.enabled(usable).focused(focused == Some(index));
            painter.button(*rect, drawn, rect.contains(pointer));
        }
        if let Some(stepper) = &card.stepper {
            for (rect, sign, action) in
                [(laid.minus, glyph::MINUS, &stepper.minus), (laid.plus, glyph::PLUS, &stepper.plus)]
            {
                let usable = card.enabled && action.is_some();
                let hover = usable && rect.contains(pointer);
                painter.shape(
                    rect,
                    Shape {
                        border_width: 1.0,
                        border: theme.border,
                        ..Shape::filled(if hover { theme.surface_raised } else { theme.surface }, 6.0)
                    },
                );
                painter.glyph(sign, rect, 13, if usable { theme.text } else { theme.muted });
            }
            let between = Rect::new(laid.minus.right(), laid.minus.y, laid.plus.x - laid.minus.right(), laid.minus.h);
            painter.text(
                &stepper.value,
                between,
                Style::new(theme.font_size, if card.lit { theme.accent } else { theme.muted })
                    .bold()
                    .align(Align::Centre),
            );
        }
        if let Some(switch) = &card.switch {
            draw_switch(painter, laid.switch, switch.checked, switch.pending, card.enabled);
        }
        for (row, rects) in card.choices.iter().zip(&laid.choices) {
            let (Some(first), Some(last)) = (rects.first(), rects.last()) else { continue };
            painter.text(
                &row.title,
                Rect::new(first.x - 44.0, first.y, 42.0, first.h),
                Style::new(theme.font_size * 0.78, theme.muted),
            );
            painter.shape(
                Rect::new(first.x, first.y, last.right() - first.x, first.h),
                Shape { border_width: 1.0, border: theme.border, ..Shape::filled(theme.background.alpha(0.4), 6.0) },
            );
            for (choice, rect) in row.options.iter().zip(rects) {
                let inset = Rect::new(rect.x + 2.0, rect.y + 2.0, rect.w - 4.0, rect.h - 4.0);
                if choice.selected {
                    painter.fill(inset, theme.surface_raised, 4.0);
                    painter.fill(Rect::new(rect.x + 6.0, rect.bottom() - 4.0, rect.w - 12.0, 2.0), theme.accent, 1.0);
                } else if card.enabled && rect.contains(pointer) {
                    painter.fill(inset, theme.surface_raised.alpha(0.5), 4.0);
                }
                let colour = if choice.selected && card.lit { theme.text } else { theme.muted };
                painter.text(&choice.title, *rect, Style::new(theme.font_size * 0.76, colour).align(Align::Centre));
            }
        }
        if let (Some(rect), Some(trend)) = (laid.trend, &card.trend) {
            draw_trend(painter, rect, trend);
        }
        if let (Some(rect), Some(progress)) = (laid.progress, card.progress) {
            painter.fill(rect, theme.border, 1.5);
            let done = Rect::new(rect.x, rect.y, (rect.w * progress.share()).max(3.0), rect.h);
            painter.shape(done, Shape { radius: 1.5, fill: (theme.accent, theme.accent_end), ..Default::default() });
        }
    }
}

/// A card with its top left at (left, top).
pub(crate) fn card_layout(card: &Card, left: f64, top: f64, width: f64) -> CardLayout {
    let mut inside = top + 8.0;
    let main = Rect::new(left, inside, width, CARD - 16.0);
    let switch = Rect::new(main.right() - 46.0, main.y + (main.h - 22.0) / 2.0, 38.0, 22.0);
    let plus = Rect::new(switch.x - 40.0, main.y + (main.h - 28.0) / 2.0, 28.0, 28.0);
    let minus = Rect::new(plus.x - 78.0, plus.y, 28.0, 28.0);
    let mut right = if card.stepper.is_some() {
        minus.x
    } else if card.switch.is_some() {
        switch.x
    } else {
        main.right()
    };
    // Buttons end where the stepper or the switch starts.
    let mut buttons = Vec::new();
    let mut edge = right - 10.0;
    for button in card.buttons.iter().rev() {
        let button_w = if button.icon.as_deref().and_then(glyph::named).is_some() { BUTTON } else { TEXT_BUTTON };
        edge -= button_w;
        buttons.push(Rect::new(edge, main.y + (main.h - BUTTON) / 2.0, button_w, BUTTON));
        edge -= 4.0;
    }
    buttons.reverse();
    if let Some(first) = buttons.first() {
        right = first.x;
    }
    // Without a reading, the title takes its place.
    let title_x = main.x + if card.value.is_empty() { 40.0 } else { 40.0 + VALUE };
    let title = Rect::new(title_x, main.y + 4.0, (right - title_x - 4.0).max(20.0), 38.0);
    inside = main.bottom() + 4.0;
    let mut choices = Vec::new();
    for row in &card.choices {
        if row.options.is_empty() {
            choices.push(Vec::new());
            continue;
        }
        let strip = Rect::new(left + 8.0, inside, width - 16.0, CHOICES - 4.0);
        let label_w = 44.0;
        let each = (strip.w - label_w) / row.options.len() as f64;
        choices.push(
            (0..row.options.len())
                .map(|index| Rect::new(strip.x + label_w + each * index as f64, strip.y, each, strip.h))
                .collect(),
        );
        inside += CHOICES;
    }
    let trend = card.trend.as_ref().filter(|trend| trend.lines.iter().any(|line| line.points.len() >= 2)).map(|_| {
        let rect = Rect::new(left + 8.0, inside, width - 16.0, TREND);
        inside += TREND + 2.0;
        rect
    });
    let progress = card.progress.map(|_| {
        let rect = Rect::new(left + 12.0, inside + 2.0, width - 24.0, 3.0);
        inside += 10.0;
        rect
    });
    let rect = Rect::new(left, top, width, inside + 4.0 - top);
    CardLayout { rect, title, buttons, minus, plus, switch, choices, trend, progress }
}

/// What a click on a card does, and the control's rectangle.
pub(crate) fn card_action_at(card: &Card, laid: &CardLayout, point: Point) -> Option<(Rect, ActionKind)> {
    let found = |rect: Rect, action: Option<&ActionKind>| action.map(|action| (rect, action.clone()));
    if laid.title.contains(point) {
        return found(laid.title, card.title_action.as_ref());
    }
    if !card.enabled {
        return None;
    }
    for (button, rect) in card.buttons.iter().zip(&laid.buttons) {
        if rect.contains(point) {
            return if button.enabled { found(*rect, button.action.as_ref()) } else { None };
        }
    }
    if let Some(switch) = &card.switch {
        let area = grown(laid.switch, 6.0, 8.0);
        if area.contains(point) {
            return found(area, switch.action.as_ref());
        }
    }
    if let Some(stepper) = &card.stepper {
        for (rect, action) in [(laid.minus, &stepper.minus), (laid.plus, &stepper.plus)] {
            if rect.contains(point) {
                return found(rect, action.as_ref());
            }
        }
    }
    for (row, rects) in card.choices.iter().zip(&laid.choices) {
        for (choice, rect) in row.options.iter().zip(rects) {
            if rect.contains(point) {
                return found(*rect, choice.action.as_ref());
            }
        }
    }
    None
}

/// How tall a row is: in a popover, a compact tag line, an event with its
/// stripe, a line of text with a button, or a row with its icon.
fn row_height(row: &Row, popover: bool) -> f64 {
    match () {
        _ if row.tag.is_some() => 28.0,
        _ if row.stripe => 40.0,
        _ if !popover => ROW,
        _ if row.icon.is_none() => 46.0,
        _ => 44.0,
    }
}

/// A month with its top left at (left, top).
fn month_layout(month: &Month, left: f64, top: f64, width: f64) -> MonthLayout {
    let title = Rect::new(left + 4.0, top, width - 80.0, 32.0);
    let previous = Rect::new(left + width - 64.0, top + 1.0, 30.0, 30.0);
    let next = Rect::new(left + width - 30.0, top + 1.0, 30.0, 30.0);
    let names = Rect::new(left, top + MONTH_HEAD, width, 22.0);
    let cell_w = width / 8.0;
    let year_month = (month.year, i32::try_from(month.month.clamp(1, 12)).unwrap_or(1));
    let first = crate::bar::days_from_civil(year_month.0, year_month.1, 1);
    let start = first - crate::bar::monday_index(first);
    let days = (0..42)
        .map(|index| {
            let (week, weekday) = (index / 7, index % 7);
            let cell =
                Rect::new(left + (weekday + 1) as f64 * cell_w, names.y + WEEKDAYS + week as f64 * DAY, cell_w, DAY);
            (cell, start + index)
        })
        .collect();
    let rect = Rect::new(left, top, width, MONTH_HEAD + WEEKDAYS + 6.0 * DAY);
    MonthLayout { rect, title, previous, next, names, days }
}

/// What a click on a month does, and where.
fn month_action_at(month: &Month, laid: &MonthLayout, point: Point) -> Option<(Rect, ActionKind)> {
    for (rect, action) in
        [(laid.previous, &month.previous), (laid.next, &month.next), (laid.title, &month.title_action)]
    {
        if rect.contains(point) {
            return action.clone().map(|action| (rect, action));
        }
    }
    let day_action = month.day.as_ref()?;
    let (rect, day) = laid.days.iter().find(|(cell, _)| cell.contains(point))?;
    Some((*rect, with_date(day_action, &date_string(*day))))
}

/// `YYYY-MM-DD` as days since 1970.
pub(crate) fn parse_date(date: &str) -> Option<i64> {
    let mut parts = date.trim().splitn(3, '-').map(str::parse::<i32>);
    let (year, month, day) = (parts.next()?.ok()?, parts.next()?.ok()?, parts.next()?.ok()?);
    ((1..=12).contains(&month) && (1..=31).contains(&day)).then(|| crate::bar::days_from_civil(year, month, day))
}

/// Days since 1970 as `YYYY-MM-DD`.
pub(crate) fn date_string(day: i64) -> String {
    let (year, month, dom) = crate::bar::civil_from_days(day);
    format!("{year:04}-{month:02}-{dom:02}")
}

/// A tool action with `date` added to its arguments; other actions as they are.
fn with_date(action: &ActionKind, date: &str) -> ActionKind {
    match action.clone() {
        ActionKind::Tool { name, mut arguments } => {
            if !arguments.is_object() {
                arguments = Value::Object(serde_json::Map::new());
            }
            if let Value::Object(map) = &mut arguments {
                map.insert("date".into(), Value::from(date));
            }
            ActionKind::Tool { name, arguments }
        }
        other => other,
    }
}

/// The dragged block's place among the blocks, and the gap nearest the
/// pointer, judged by the blocks' middles.
fn drop_slot(layout: &PanelLayout, plugin: &str, pointer_y: f64) -> Option<(usize, usize)> {
    let from = layout.blocks.iter().position(|block| block.key.plugin == plugin)?;
    let middles: Vec<f64> = layout.blocks.iter().map(|block| block.rect.y + block.rect.h / 2.0).collect();
    Some((from, order::slot(&middles, pointer_y)))
}

/// Every row in some items, groups opened.
fn collect_rows<'a>(items: &'a [Item], rows: &mut Vec<&'a Row>) {
    for item in items {
        match item {
            Item::Group(group) => collect_rows(&group.items, rows),
            Item::Row(row) => rows.push(row),
            _ => {}
        }
    }
}

/// The lowest and highest value of some lines, at least one apart.
fn trend_scale<'a>(lines: impl Iterator<Item = &'a block::Line> + Clone) -> Option<(f64, f64)> {
    let values = || lines.clone().flat_map(|line| line.points.iter().map(|(_, value)| *value));
    let mut min = values().fold(f64::INFINITY, f64::min);
    let mut max = values().fold(f64::NEG_INFINITY, f64::max);
    if !min.is_finite() || !max.is_finite() {
        return None;
    }
    if max - min < 1.0 {
        let middle = (min + max) / 2.0;
        min = middle - 0.5;
        max = middle + 0.5;
    }
    Some((min, max))
}

/// Lines over the trend's span, newest at the right: dashed ones thin and
/// muted, solid ones in the accent, secondary ones in the second accent on
/// a scale of their own. Each value holds until the next point.
fn draw_trend(painter: &mut Painter, rect: Rect, trend: &block::Trend) {
    let theme = painter.theme().clone();
    let primary = trend_scale(trend.lines.iter().filter(|line| !line.secondary));
    let secondary = trend_scale(trend.lines.iter().filter(|line| line.secondary));
    let span = trend.span.max(1.0);
    for line in &trend.lines {
        let Some((min, max)) = (if line.secondary { secondary } else { primary }) else { continue };
        let place = |(age, value): (f64, f64)| {
            let pos_x = rect.right() - age.clamp(0.0, span) / span * rect.w;
            let pos_y = rect.bottom() - 2.0 - (value - min) / (max - min) * (rect.h - 4.0);
            (pos_x.clamp(rect.x, rect.right()), pos_y.clamp(rect.y, rect.bottom()))
        };
        let points: Vec<(f64, f64)> = line.points.iter().copied().map(place).collect();
        let (colour, thickness) = match () {
            _ if line.secondary && line.dashed => (theme.accent_end.alpha(0.9), 1.0),
            _ if line.secondary => (theme.accent_end, 2.0),
            _ if line.dashed => (theme.muted.alpha(0.9), 1.0),
            _ => (theme.accent, 2.0),
        };
        for (index, &(left, value)) in points.iter().enumerate() {
            let next = points.get(index + 1).copied();
            let right = next.map_or(rect.right(), |(next_x, _)| next_x);
            if line.dashed {
                // Anchor the dash phase to the chart, independent of samples.
                let mut dash = rect.x + ((left - rect.x) / 8.0).floor() * 8.0;
                while dash < right {
                    let start = dash.max(left);
                    let end = (dash + 4.0).min(right);
                    if end > start {
                        painter.fill(Rect::new(start, value - thickness / 2.0, end - start, thickness), colour, 0.0);
                    }
                    dash += 8.0;
                }
            } else if right > left {
                painter.fill(Rect::new(left, value - thickness / 2.0, right - left, thickness), colour, 0.0);
            }
            if let Some((next_x, next_value)) = next {
                painter.fill(
                    Rect::new(
                        next_x - thickness / 2.0,
                        value.min(next_value) - thickness / 2.0,
                        thickness,
                        (next_value - value).abs() + thickness,
                    ),
                    colour,
                    0.0,
                );
            }
        }
    }
}

pub(crate) fn draw_switch(painter: &mut Painter, track: Rect, lit: bool, pending: bool, usable: bool) {
    let theme = painter.theme();
    let radius = (track.h / 2.0) as f32;
    let alpha = if usable { 1.0 } else { 0.4 };
    if lit {
        painter.shape(
            track,
            Shape {
                radius,
                fill: (theme.accent.alpha(alpha), theme.accent.alpha(alpha)),
                glow_radius: if pending || !usable { 0.0 } else { 8.0 },
                glow: theme.accent.alpha(0.25),
                ..Default::default()
            },
        );
    } else {
        painter.shape(
            track,
            Shape {
                border_width: 1.0,
                border: theme.border.alpha(alpha),
                ..Shape::filled(theme.background.alpha(alpha), radius)
            },
        );
    }
    let knob = track.h - 6.0;
    let knob_x = if lit { track.right() - knob - 3.0 } else { track.x + 3.0 };
    let colour = if pending || !lit { theme.muted } else { theme.on_accent };
    painter.fill(Rect::new(knob_x, track.y + 3.0, knob, knob), colour.alpha(alpha), (knob / 2.0) as f32);
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test assertions")]
mod tests {
    use super::*;

    #[test]
    fn the_wheel_steps_level_bars_as_it_steps_sliders() {
        let mut scrolled = 0.0;
        // One wheel notch is one step. Scrolling up raises the level.
        assert_eq!(crate::controls::wheel_steps(&mut scrolled, -1.0, true), -1);
        // Accumulate one step per 24 pixels of touchpad scrolling.
        assert_eq!(crate::controls::wheel_steps(&mut scrolled, 20.0, false), 0);
        assert_eq!(crate::controls::wheel_steps(&mut scrolled, 30.0, false), 2);
        assert!((scrolled - 2.0).abs() < 1e-9);

        let plain = Level { value: 40, ..Level::default() };
        assert_eq!(level_stepped(&plain, 40, -1), 45);
        assert_eq!(level_stepped(&plain, 40, 3), 25);
        assert_eq!(level_stepped(&plain, 98, -2), 100);
        assert_eq!(level_stepped(&plain, 3, 1), 0);
        let words = Level { steps: vec!["Warm".into(), "Neutral".into(), "Cool".into()], ..Level::default() };
        // One wheel notch moves to the next label.
        assert_eq!(words.label(level_stepped(&words, 0, -1)), "Neutral");
        assert_eq!(words.label(level_stepped(&words, 50, -1)), "Cool");
        assert_eq!(words.label(level_stepped(&words, 100, 1)), "Neutral");
        assert_eq!(level_stepped(&words, 100, -1), 67);
    }

    #[test]
    fn hidden_secrets_show_one_dot_per_character() {
        let mut input = crate::text_input::TextInput::default();
        input.insert("caf\u{e9}12");
        // After the é, which takes two bytes.
        input.move_to(5, false);
        let (dots, cursor, anchor) = masked(&input, false);
        assert_eq!(dots.chars().count(), 6);
        assert_eq!(cursor, 4 * "\u{2022}".len());
        assert_eq!(anchor, None);
        assert_eq!(masked(&input, true), ("caf\u{e9}12".to_string(), 5, None));
    }

    #[test]
    fn dates_go_both_ways() {
        let day = parse_date("2026-12-15").unwrap();
        assert_eq!(date_string(day), "2026-12-15");
        assert_eq!(parse_date("2026-13-01"), None);
        assert_eq!(parse_date("soon"), None);
    }

    #[test]
    fn a_day_tool_gets_its_date() {
        let tool = ActionKind::Tool { name: "day".into(), arguments: serde_json::json!({ "calendar": "work" }) };
        let ActionKind::Tool { arguments, .. } = with_date(&tool, "2026-12-15") else { panic!("a tool") };
        assert_eq!(arguments, serde_json::json!({ "calendar": "work", "date": "2026-12-15" }));
    }

    use block::{Button, Progress, Stepper, Switch};

    fn action() -> Option<ActionKind> {
        Some(ActionKind::Copy { text: "x".into(), sensitive: false })
    }

    #[test]
    fn secondary_trend_lines_keep_their_own_scale() {
        let line = |secondary: bool, values: &[f64]| block::Line {
            dashed: false,
            secondary,
            points: values.iter().enumerate().map(|(age, value)| (age as f64, *value)).collect(),
        };
        let lines = [line(false, &[20.0, 22.0]), line(true, &[40.0, 60.0])];
        assert_eq!(trend_scale(lines.iter().filter(|line| !line.secondary)), Some((20.0, 22.0)));
        assert_eq!(trend_scale(lines.iter().filter(|line| line.secondary)), Some((40.0, 60.0)));
        // A flat reading gets a degree of room; no points, no scale.
        assert_eq!(trend_scale([line(false, &[21.0, 21.0])].iter()), Some((20.5, 21.5)));
        assert_eq!(trend_scale([line(true, &[])].iter()), None);
    }

    fn button(icon: Option<&str>, enabled: bool) -> Button {
        Button { title: "Stop".into(), icon: icon.map(String::from), enabled, action: action(), ..Button::default() }
    }

    #[test]
    fn buttons_sit_between_the_title_and_the_switch() {
        let card = Card {
            value: "2:41".into(),
            enabled: true,
            buttons: vec![button(Some("glyph:pause"), true), button(None, true)],
            switch: Some(Switch::default()),
            ..Card::default()
        };
        let laid = card_layout(&card, 10.0, 20.0, 400.0);
        let [icon, text] = laid.buttons[..] else { panic!("two buttons") };
        assert!(laid.title.right() <= icon.x);
        assert!(icon.right() <= text.x);
        assert!(text.right() <= laid.switch.x);
        assert!((icon.w - BUTTON).abs() < 1e-9 && (text.w - TEXT_BUTTON).abs() < 1e-9);
        assert!(laid.rect.contains(Point::new(icon.x + 1.0, icon.y + 1.0)));
    }

    #[test]
    fn a_card_without_extras_is_as_tall_as_before() {
        let plain = card_layout(&Card { value: "21".into(), ..Card::default() }, 0.0, 0.0, 300.0);
        assert!((plain.rect.h - CARD).abs() < 1e-9);
        assert!((plain.title.x - 124.0).abs() < 1e-9);
        let stepped = Card { stepper: Some(Stepper::default()), value: "21".into(), ..Card::default() };
        let laid = card_layout(&stepped, 0.0, 0.0, 400.0);
        assert!((laid.title.right() - (laid.minus.x - 4.0)).abs() < 1e-9);
    }

    #[test]
    fn progress_adds_a_bar_and_no_reading_moves_the_title() {
        let card = Card { progress: Some(Progress { value: 50.0 }), ..Card::default() };
        let laid = card_layout(&card, 0.0, 0.0, 300.0);
        let bar = laid.progress.unwrap();
        assert!(laid.rect.h > CARD && bar.bottom() < laid.rect.bottom());
        assert!((laid.title.x - 40.0).abs() < 1e-9);
    }

    #[test]
    fn only_usable_buttons_act() {
        let mut card =
            Card { enabled: true, buttons: vec![button(None, true), button(None, false)], ..Card::default() };
        let laid = card_layout(&card, 0.0, 0.0, 300.0);
        let inside = |rect: Rect| Point::new(rect.x + 2.0, rect.y + 2.0);
        assert_eq!(card_action_at(&card, &laid, inside(laid.buttons[0])), Some((laid.buttons[0], action().unwrap())));
        assert_eq!(card_action_at(&card, &laid, inside(laid.buttons[1])), None);
        card.enabled = false;
        assert_eq!(card_action_at(&card, &laid, inside(laid.buttons[0])), None);
    }
}
