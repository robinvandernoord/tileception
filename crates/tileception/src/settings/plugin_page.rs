//! Renders a plugin's `tileception://settings` panel block as a Settings page. The sidebar lists
//! plugin pages after the built-in pages. Each group becomes a titled card in a single column. A
//! group that starts folded has its title inside the card, which folds and unfolds it.
//! The page supports text, secret and choice fields, switches, rows, buttons and notes. Fields use
//! `text_input` and `text::field`. Buttons use `Painter::button`.
//!
//! Field, choice and switch edits enable Apply changes and Discard, just like built-in settings.
//! Clicking Apply changes sends each changed page's values by `id` to the plugin's `settings_apply`
//! tool. The plugin validates the values and can return field `errors` and a status line
//! (`status`, `good`). Field errors preserve the draft. Discarding edits or closing Settings
//! clears the draft. The footer supplies the initial status. Only the status line updates live.
//! The format has no validation rules.
//!
//! Buttons such as Test and Connect run their actions immediately and receive the current draft
//! values. An answer with `applied` says that the plugin took them, which clears the draft.

use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value};

use super::*;
use crate::{
    panel::{
        FieldState,
        block::{Block, Field, Fold, FooterAction, Group, Item, Row, Text, TextLook},
    },
    plugins::ActionKind,
};

const PAD: f64 = 18.;
const GAP: f64 = 20.;
const HEADING: f64 = 24.;
const BOX: f64 = 36.;
const ROW: f64 = 60.;
const BUTTON_H: f64 = 32.;
const OPTION_H: f64 = 32.;
/// Height of a folding card's heading.
const FOLD_H: f64 = 44.;
/// Maximum field width.
const BOX_W: f64 = 520.;

/// Status text and whether it indicates success.
type Status = (String, bool);

/// Name of the tool that Apply calls with a page's values.
const APPLY_TOOL: &str = "settings_apply";

/// Holds the open page's focus and menu, each plugin's draft, and pending tool calls.
#[derive(Default)]
pub(super) struct Page {
    /// ID of the plugin for the open page.
    plugin: Option<String>,
    /// Field with keyboard focus.
    typing: Option<String>,
    /// Open choice menu and its highlighted option.
    menu: Option<(String, usize)>,
    /// Unapplied edits and plugin responses, by plugin ID.
    drafts: HashMap<String, Draft>,
    /// Pending tool calls.
    waiting: Vec<Waiting>,
    /// Whether to replace the plugin apply error on the next apply request.
    refused: bool,
    /// Whether to close Settings after all plugins accept changes applied from the close dialog.
    pub(super) close_when_applied: bool,
}

/// One plugin page's unapplied edits and the plugin's latest response.
#[derive(Default)]
struct Draft {
    /// Text typed into fields, by `id`.
    fields: HashMap<String, FieldState>,
    /// Selected options by field `id`.
    chosen: HashMap<String, String>,
    /// Switch positions by row `id`.
    switches: HashMap<String, bool>,
    /// IDs of fields and switches whose draft differs from the plugin's value.
    changed: HashSet<String>,
    /// Validation errors from the plugin by field `id`.
    errors: HashMap<String, String>,
    /// Latest tool status and the footer status at the time. The tool status overrides the footer
    /// until the footer changes.
    status: Option<(Status, Option<Status>)>,
    /// Submitted secret fields without validation errors. Show them as saved until Settings closes.
    saved: HashSet<String>,
    /// Groups folded or unfolded by hand, by title.
    folds: HashMap<String, Fold>,
}

/// A tool call from a plugin page.
struct Waiting {
    call: u64,
    plugin: String,
    /// The IDs of the secret fields sent by Apply, or `None` for a button's action.
    applied: Option<Vec<String>>,
}

impl Page {
    /// Switches to another plugin's page, keeping every draft.
    fn reset(&mut self, plugin: Option<String>) {
        self.plugin = plugin;
        self.typing = None;
        self.menu = None;
    }

    /// Counts unapplied plugin field and switch edits.
    pub(super) fn changes(&self) -> usize {
        self.drafts.values().map(|draft| draft.changed.len()).sum()
    }

    /// Checks whether the plugin's page has unapplied edits.
    fn plugin_changed(&self, plugin: &str) -> bool {
        self.drafts.get(plugin).is_some_and(|draft| !draft.changed.is_empty())
    }

    /// Clears unapplied edits and field errors while preserving status lines and Saved labels.
    pub(super) fn discard(&mut self) {
        self.typing = None;
        self.menu = None;
        self.refused = false;
        self.close_when_applied = false;
        for draft in self.drafts.values_mut() {
            draft.drop_edits();
            draft.errors.clear();
        }
    }

    /// Returns the open page's draft if it exists.
    fn draft(&self) -> Option<&Draft> {
        self.drafts.get(self.plugin.as_deref()?)
    }

    /// Returns the open page's draft, creating it if needed.
    fn draft_mut(&mut self) -> &mut Draft {
        self.drafts.entry(self.plugin.clone().unwrap_or_default()).or_default()
    }

    /// Checks whether this plugin has a pending apply request.
    fn applying(&self, plugin: &str) -> bool {
        self.waiting.iter().any(|waiting| waiting.plugin == plugin && waiting.applied.is_some())
    }

    /// Checks whether any plugin has a pending apply request.
    pub(super) fn applying_any(&self) -> bool {
        self.waiting.iter().any(|waiting| waiting.applied.is_some())
    }
}

impl Draft {
    /// Clears edits. Dropping each field state wipes its text.
    fn drop_edits(&mut self) {
        self.fields.clear();
        self.chosen.clear();
        self.switches.clear();
        self.changed.clear();
    }

    /// Records whether the item's draft differs from the plugin's value.
    fn mark(&mut self, key: &str, differs: bool) {
        if differs {
            self.changed.insert(key.to_string());
        } else {
            self.changed.remove(key);
        }
    }
}

/// Page control for pointer interaction and Tab navigation.
#[derive(Clone, PartialEq)]
pub(super) enum Control {
    /// A text or secret field, by `id`.
    Field(String),
    /// A choice field, by `id`, which opens its options.
    Choice(String),
    /// Show or Hide button for a secret field.
    Reveal(String),
    /// Option in the open choice menu.
    Option(String, usize),
    /// A switch, by its row's `id`.
    Switch(String),
    /// Action for a button.
    Act(ActionKind),
    /// Folds or unfolds the group with this title.
    Fold(String, Fold),
}

/// Item in the page layout.
pub(super) enum Laid {
    Field {
        field: Field,
        label: Rect,
        detail: Option<Rect>,
        input: Rect,
        error: Option<Rect>,
    },
    Row {
        row: Row,
        rect: Rect,
        switch: Option<Rect>,
        buttons: Vec<Rect>,
    },
    Buttons {
        buttons: Vec<(FooterAction, Rect)>,
    },
    Text {
        text: Text,
        rect: Rect,
    },
    /// A line between items in a card.
    Line(Rect),
    /// The heading of a card that folds.
    Fold {
        title: String,
        folded: bool,
        rect: Rect,
    },
}

/// Layout below the page heading.
pub(super) struct PluginFrame {
    /// Each card with its heading.
    pub cards: Vec<(Rect, String)>,
    pub items: Vec<Laid>,
    pub controls: Vec<(Rect, Control)>,
    pub height: f64,
}

impl PluginFrame {
    pub(super) fn shift(&mut self, amount: f64) {
        let move_rect = |rect: &mut Rect| rect.y += amount;
        for (rect, _) in &mut self.cards {
            move_rect(rect);
        }
        for (rect, _) in &mut self.controls {
            move_rect(rect);
        }
        for item in &mut self.items {
            match item {
                Laid::Field { label, detail, input, error, .. } => {
                    for rect in [Some(label), detail.as_mut(), Some(input), error.as_mut()].into_iter().flatten() {
                        move_rect(rect);
                    }
                }
                Laid::Row { rect, switch, buttons, .. } => {
                    move_rect(rect);
                    if let Some(switch) = switch {
                        move_rect(switch);
                    }
                    buttons.iter_mut().for_each(move_rect);
                }
                Laid::Buttons { buttons } => buttons.iter_mut().for_each(|(_, rect)| move_rect(rect)),
                Laid::Text { rect, .. } | Laid::Line(rect) | Laid::Fold { rect, .. } => move_rect(rect),
            }
        }
    }
}

/// One card on the page and the items in it.
struct Card<'a> {
    title: &'a str,
    /// The group, when it starts folded: its title then folds the card.
    folds: Option<&'a Group>,
    items: Vec<&'a Item>,
}

/// Builds a titled card per group. Items outside groups go in untitled cards. Each rule starts a
/// new card. Skips unsupported items.
fn cards(items: &[Item]) -> Vec<Card<'_>> {
    let mut cards: Vec<Card<'_>> = Vec::new();
    let mut loose: Vec<&Item> = Vec::new();
    fn flush<'a>(loose: &mut Vec<&'a Item>, cards: &mut Vec<Card<'a>>) {
        if !loose.is_empty() {
            cards.push(Card { title: "", folds: None, items: std::mem::take(loose) });
        }
    }
    for item in items {
        match item {
            Item::Group(group) => {
                flush(&mut loose, &mut cards);
                let items: Vec<&Item> = group.items.iter().filter(|item| shown(item)).collect();
                if !items.is_empty() {
                    let folds = (group.folded && !group.title.is_empty()).then_some(group);
                    cards.push(Card { title: &group.title, folds, items });
                }
            }
            Item::Rule => flush(&mut loose, &mut cards),
            item if shown(item) => loose.push(item),
            _ => {}
        }
    }
    flush(&mut loose, &mut cards);
    cards
}

/// Whether the card shows only its heading. A field with an error stays in view.
fn is_folded(card: &Card<'_>, draft: Option<&Draft>) -> bool {
    let Some(group) = card.folds else { return false };
    let wrong = card.items.iter().any(
        |item| matches!(item, Item::Field(field) if draft.is_some_and(|draft| draft.errors.contains_key(&field.key))),
    );
    !wrong && group.is_folded(draft.and_then(|draft| draft.folds.get(&group.title).copied()))
}

/// Checks whether Settings can display this item. Supports fields, rows, buttons, text and spacers.
fn shown(item: &Item) -> bool {
    matches!(item, Item::Field(_) | Item::Row(_) | Item::Buttons(_) | Item::Text(_) | Item::Space(_))
}

/// Collects fields from all cards on the page.
fn fields(block: &Block) -> Vec<&Field> {
    fn collect<'a>(items: &'a [Item], found: &mut Vec<&'a Field>) {
        for item in items {
            match item {
                Item::Field(field) => found.push(field),
                Item::Group(group) => collect(&group.items, found),
                _ => {}
            }
        }
    }
    let mut found = Vec::new();
    if let Some(view) = block.views.first() {
        collect(&view.items, &mut found);
    }
    found
}

/// Collects switch rows with an `id` from all cards on the page. The `id` identifies the switch
/// in the settings submitted to the plugin.
fn switch_rows(block: &Block) -> Vec<&Row> {
    fn collect<'a>(items: &'a [Item], found: &mut Vec<&'a Row>) {
        for item in items {
            match item {
                Item::Row(row) if row.switch.is_some() && !row.key.is_empty() => found.push(row),
                Item::Group(group) => collect(&group.items, found),
                _ => {}
            }
        }
    }
    let mut found = Vec::new();
    if let Some(view) = block.views.first() {
        collect(&view.items, &mut found);
    }
    found
}

/// Checks whether to mark an empty secret field as saved because the plugin marked it as saved or
/// accepted it from this page without saying whether it kept it.
fn reads_saved(field: &Field, saved: &HashSet<String>) -> bool {
    field.secret && field.saved.unwrap_or_else(|| saved.contains(&field.key))
}

/// Returns the footer text and whether it indicates success.
fn page_status(block: &Block) -> Option<Status> {
    block.footer.as_ref().filter(|footer| !footer.text.is_empty()).map(|footer| (footer.text.clone(), footer.good))
}

/// Extracts field errors and status from the tool response. Other fields are plugin-specific.
fn read_answer(answer: &Value) -> (HashMap<String, String>, Option<Status>) {
    let errors = answer["errors"]
        .as_object()
        .map(|errors| {
            errors
                .iter()
                .filter_map(|(field, message)| Some((field.clone(), message.as_str()?.to_string())))
                .filter(|(_, message)| !message.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let status = answer["status"].as_str().map(|status| (status.to_string(), answer["good"].as_bool() != Some(false)));
    (errors, status)
}

/// Adds every field and switch value to the tool arguments by `id`. These values override existing
/// arguments with the same name.
fn with_values(arguments: &Value, values: Vec<(String, Value)>) -> Value {
    let mut map = arguments.as_object().cloned().unwrap_or_else(Map::new);
    for (name, value) in values {
        map.insert(name, value);
    }
    Value::Object(map)
}

/// Returns the current field and switch values by `id`, whether the page has any secret fields,
/// and the IDs of nonempty secret fields.
fn page_values(block: &Block, draft: Option<&Draft>) -> (Vec<(String, Value)>, bool, Vec<String>) {
    let mut values = Vec::new();
    let mut secret = false;
    let mut filled = Vec::new();
    for field in fields(block).into_iter().filter(|field| !field.key.is_empty()) {
        secret |= field.secret;
        let value = if field.options.is_empty() {
            let typed = draft.and_then(|draft| draft.fields.get(&field.key));
            if field.secret && typed.is_some_and(|state| !state.input.text.is_empty()) {
                filled.push(field.key.clone());
            }
            typed.map_or(field.initial(), |state| state.input.text.as_str())
        } else {
            draft.and_then(|draft| draft.chosen.get(&field.key)).map_or(field.value.as_str(), String::as_str)
        };
        values.push((field.key.clone(), Value::from(value)));
    }
    for row in switch_rows(block) {
        let plugin = row.switch.as_ref().is_some_and(|switch| switch.checked);
        let checked = draft.and_then(|draft| draft.switches.get(&row.key)).copied().unwrap_or(plugin);
        values.push((row.key.clone(), Value::Bool(checked)));
    }
    (values, secret, filled)
}

impl Tileception {
    /// Returns plugin pages in panel order.
    pub(crate) fn settings_plugin_pages(&self) -> Vec<(&str, &Block)> {
        self.plugins.as_ref().map(crate::plugins::Host::pages).unwrap_or_default()
    }

    /// Counts built-in and plugin pages in the sidebar.
    pub(super) fn settings_page_count(&self) -> usize {
        CATEGORIES.len() + self.settings_plugin_pages().len()
    }

    /// Returns the title, icon and description for a built-in or plugin page.
    pub(super) fn settings_page_info(&self, page: usize) -> (String, &'static str, String) {
        if let Some(category) = CATEGORIES.get(page) {
            return (category.title.into(), category.icon, category.description.into());
        }
        let pages = self.settings_plugin_pages();
        let Some((plugin, block)) = pages.get(page - CATEGORIES.len()) else {
            return (String::new(), glyph::PLUG, String::new());
        };
        let title = if block.title.is_empty() { (*plugin).to_string() } else { block.title.clone() };
        let icon = block.icon.as_deref().and_then(glyph::named).unwrap_or(glyph::PLUG);
        (title, icon, block.summary.clone())
    }

    /// Returns the open plugin page and its plugin ID.
    pub(super) fn settings_plugin_page(&self) -> Option<(&str, &Block)> {
        let plugin = self.settings.plugin_page.plugin.as_deref()?;
        if self.settings.page.is_none_or(|page| page < CATEGORIES.len()) || !self.settings.query.is_empty() {
            return None;
        }
        self.settings_plugin_pages().into_iter().find(|(candidate, _)| *candidate == plugin)
    }

    /// Clears plugin page state when navigation changes the active page.
    pub(super) fn settings_plugin_arrive(&mut self) {
        let plugin = self
            .settings
            .page
            .and_then(|page| page.checked_sub(CATEGORIES.len()))
            .and_then(|index| self.settings_plugin_pages().get(index).map(|(plugin, _)| (*plugin).to_string()));
        if plugin != self.settings.plugin_page.plugin || plugin.is_none() {
            self.settings.plugin_page.reset(plugin);
        }
    }

    /// Finds the sidebar index for the plugin ID.
    pub(crate) fn settings_plugin_page_of(&self, plugin: &str) -> Option<usize> {
        self.settings_plugin_pages()
            .iter()
            .position(|(candidate, _)| *candidate == plugin)
            .map(|index| CATEGORIES.len() + index)
    }

    /// Opens the plugin page by title for a `settings` action. Returns whether a page was found.
    pub(super) fn settings_plugin_named(&self, title: &str) -> Option<usize> {
        let title = title.trim();
        self.settings_plugin_pages()
            .iter()
            .position(|(plugin, block)| block.title.eq_ignore_ascii_case(title) || plugin.eq_ignore_ascii_case(title))
            .map(|index| CATEGORIES.len() + index)
    }

    /// Keeps the active plugin page selected when the sidebar order changes. Returns to Overview if
    /// the plugin no longer provides that page.
    pub(crate) fn settings_plugin_pages_changed(&mut self) {
        if !self.settings.open {
            return;
        }
        // A tool's status holds until the footer says something else, also when that returns to
        // what it was.
        let footers: HashMap<String, Option<Status>> = self
            .settings_plugin_pages()
            .iter()
            .map(|(plugin, block)| ((*plugin).to_string(), page_status(block)))
            .collect();
        for (plugin, draft) in &mut self.settings.plugin_page.drafts {
            if draft.status.as_ref().is_some_and(|(_, then)| footers.get(plugin) != Some(then)) {
                draft.status = None;
            }
        }
        // Forget drafts for plugins that no longer offer a page.
        let offered: HashSet<String> =
            self.settings_plugin_pages().iter().map(|(plugin, _)| (*plugin).to_string()).collect();
        self.settings.plugin_page.drafts.retain(|plugin, _| offered.contains(plugin));
        if let Some(plugin) = self.settings.plugin_page.plugin.clone() {
            let place = self.settings_plugin_pages().iter().position(|(candidate, _)| *candidate == plugin);
            match place {
                Some(index) => self.settings.page = Some(CATEGORIES.len() + index),
                None => {
                    self.settings.page = None;
                    self.settings.plugin_page.reset(None);
                    self.settings.focus = None;
                }
            }
        }
        if let Some(Hit::Plugin(index)) = self.settings.focus
            && self.settings_frame().plugin.as_ref().is_none_or(|frame| index >= frame.controls.len())
        {
            self.settings.focus = None;
        }
        self.invalidate_settings_client();
        self.schedule_render();
    }

    /// Returns the latest tool status until the footer status changes, then returns the footer
    /// status.
    pub(super) fn settings_plugin_status(&self) -> Option<Status> {
        let (_, block) = self.settings_plugin_page()?;
        let own = page_status(block);
        match self.settings.plugin_page.draft().and_then(|draft| draft.status.as_ref()) {
            Some((answer, then)) if *then == own => Some(answer.clone()),
            _ => own,
        }
    }

    /// Returns the edited text or the field's initial value.
    fn settings_plugin_text<'a>(&'a self, field: &'a Field) -> &'a str {
        self.settings
            .plugin_page
            .draft()
            .and_then(|draft| draft.fields.get(&field.key))
            .map_or(field.initial(), |state| state.input.text.as_str())
    }

    /// Returns the selected option or the field's initial value.
    fn settings_plugin_choice<'a>(&'a self, field: &'a Field) -> &'a str {
        self.settings
            .plugin_page
            .draft()
            .and_then(|draft| draft.chosen.get(&field.key))
            .map_or(field.value.as_str(), String::as_str)
    }

    /// Returns the draft switch state, falling back to the plugin's value.
    fn settings_plugin_switch(&self, row: &Row) -> bool {
        let plugin = row.switch.as_ref().is_some_and(|switch| switch.checked);
        self.settings.plugin_page.draft().and_then(|draft| draft.switches.get(&row.key)).copied().unwrap_or(plugin)
    }

    /// Checks whether a plugin page in the sidebar has unapplied edits.
    pub(super) fn settings_plugin_page_changed(&self, page: usize) -> bool {
        let pages = self.settings_plugin_pages();
        page.checked_sub(CATEGORIES.len())
            .and_then(|index| pages.get(index))
            .is_some_and(|(plugin, _)| self.settings.plugin_page.plugin_changed(plugin))
    }

    /// Records whether the open page's field differs from the plugin's value after an edit.
    fn settings_plugin_mark_field(&mut self, field: &Field) {
        let differs = if field.options.is_empty() {
            self.settings_plugin_text(field) != field.initial()
        } else {
            self.settings_plugin_choice(field) != field.value
        };
        self.settings.plugin_page.draft_mut().mark(&field.key, differs);
    }

    /// Lays the page out from `top`, before scrolling.
    pub(super) fn settings_plugin_layout(&self, left: f64, top: f64, width: f64) -> Option<PluginFrame> {
        let (_, block) = self.settings_plugin_page()?;
        let page = &self.settings.plugin_page;
        let mut frame = PluginFrame { cards: Vec::new(), items: Vec::new(), controls: Vec::new(), height: 0. };
        let mut cursor = top;
        let inner = width - 2. * PAD;
        let open = page.plugin.as_deref().unwrap_or_default();
        let busy = page.waiting.iter().any(|waiting| waiting.plugin == open);
        let draft = page.draft();
        let measure = |text: &str, size: f32, lines: u8, width: f64| {
            self.text
                .borrow_mut()
                .styled_size(text, &self.theme.font, size, self.theme.text, width.max(1.) as f32, 400, lines)
                .map_or(18., |(_, height)| height)
        };
        let button_width = |title: &str| {
            self.text
                .borrow_mut()
                .styled_size(title, &self.theme.font, 12., self.theme.text, 400., 500, 1)
                .map_or(96., |(width, _)| (width + 32.).max(96.))
        };
        let items = block.views.first().map(|view| view.items.as_slice()).unwrap_or_default();
        for card in cards(items) {
            let folds = card.folds.is_some();
            if !card.title.is_empty() && !folds {
                cursor += HEADING;
            }
            let start = cursor;
            let folded = is_folded(&card, draft);
            if folds {
                let rect = Rect::new(left, cursor, width, FOLD_H);
                let fold = Fold { folded: !folded, started: true };
                frame.controls.push((rect, Control::Fold(card.title.to_string(), fold)));
                frame.items.push(Laid::Fold { title: card.title.to_string(), folded, rect });
                cursor += FOLD_H;
                if !folded {
                    frame.items.push(Laid::Line(Rect::new(left + 16., cursor, width - 32., 1.)));
                }
            }
            let items: &[&Item] = if folded { &[] } else { &card.items };
            for (position, item) in items.iter().enumerate() {
                if position > 0 && !matches!(item, Item::Space(_)) {
                    frame.items.push(Laid::Line(Rect::new(left + 16., cursor, width - 32., 1.)));
                }
                match item {
                    Item::Field(field) => {
                        cursor += 14.;
                        let label = Rect::new(left + PAD, cursor, inner, 21.);
                        cursor += 22.;
                        let detail = (!field.detail.is_empty()).then(|| {
                            let height = measure(&field.detail, 11., 3, inner);
                            let rect = Rect::new(left + PAD, cursor, inner, height);
                            cursor += height + 2.;
                            rect
                        });
                        cursor += 6.;
                        let input = Rect::new(left + PAD, cursor, inner.min(BOX_W), BOX);
                        cursor += BOX;
                        let error = draft.and_then(|draft| draft.errors.get(&field.key)).map(|message| {
                            let height = measure(message, 11., 3, inner);
                            let rect = Rect::new(left + PAD, cursor + 6., inner, height);
                            cursor += height + 6.;
                            rect
                        });
                        cursor += 16.;
                        if field.options.is_empty() {
                            frame.controls.push((input, Control::Field(field.key.clone())));
                            if field.secret {
                                let reveal = Rect::new(input.right() - 62., input.y + 4., 58., BOX - 8.);
                                frame.controls.push((reveal, Control::Reveal(field.key.clone())));
                            }
                        } else {
                            frame.controls.push((input, Control::Choice(field.key.clone())));
                        }
                        frame.items.push(Laid::Field { field: field.clone(), label, detail, input, error });
                    }
                    Item::Row(row) => {
                        let rect = Rect::new(left, cursor, width, ROW);
                        let switch = row.switch.as_ref().map(|_| Rect::new(rect.right() - 58., rect.y + 19., 40., 22.));
                        let mut right = switch.map_or(rect.right() - 16., |switch| switch.x - 14.);
                        let mut buttons: Vec<Rect> = row
                            .buttons
                            .iter()
                            .rev()
                            .map(|button| {
                                let width = button_width(&button.title);
                                right -= width;
                                let placed = Rect::new(right, rect.y + (ROW - BUTTON_H) / 2., width, BUTTON_H);
                                right -= 8.;
                                placed
                            })
                            .collect();
                        buttons.reverse();
                        let usable = row.enabled && !busy;
                        for (button, rect) in row.buttons.iter().zip(&buttons) {
                            if let (true, true, Some(action)) = (usable, button.enabled, &button.action) {
                                frame.controls.push((*rect, Control::Act(action.clone())));
                            }
                        }
                        // Apply changes submits the draft switch value under the row's `id`.
                        if let Some(rect) = switch
                            && row.enabled
                            && !row.key.is_empty()
                        {
                            frame.controls.push((rect, Control::Switch(row.key.clone())));
                        }
                        cursor += ROW;
                        frame.items.push(Laid::Row { row: row.clone(), rect, switch, buttons });
                    }
                    Item::Buttons(buttons) => {
                        let mut right = left + PAD;
                        let placed: Vec<(FooterAction, Rect)> = buttons
                            .buttons
                            .iter()
                            .map(|button| {
                                let width = button_width(&button.title);
                                let rect = Rect::new(right, cursor + 14., width, BUTTON_H);
                                right += width + 10.;
                                (button.clone(), rect)
                            })
                            .collect();
                        for (button, rect) in &placed {
                            if let (true, false, Some(action)) = (button.enabled, busy, &button.action) {
                                frame.controls.push((*rect, Control::Act(action.clone())));
                            }
                        }
                        cursor += BUTTON_H + 28.;
                        frame.items.push(Laid::Buttons { buttons: placed });
                    }
                    Item::Text(text) => {
                        let size = if text.look == TextLook::Caption { 10.5 } else { 11.5 };
                        let height = measure(&text.text, size, 8, inner);
                        let rect = Rect::new(left + PAD, cursor + 12., inner, height);
                        cursor += height + 24.;
                        frame.items.push(Laid::Text { text: text.clone(), rect });
                    }
                    Item::Space(space) => cursor += space.height.clamp(0., 200.),
                    _ => {}
                }
            }
            let heading = if folds { String::new() } else { card.title.to_string() };
            frame.cards.push((Rect::new(left, start, width, cursor - start), heading));
            cursor += GAP;
        }
        // The footer's buttons go under the cards, at the right.
        if let Some(footer) = block.footer.as_ref().filter(|footer| !footer.actions.is_empty()) {
            let mut right = left + width;
            let mut placed: Vec<(FooterAction, Rect)> = footer
                .actions
                .iter()
                .rev()
                .map(|action| {
                    let width = button_width(&action.title);
                    right -= width;
                    let rect = Rect::new(right, cursor, width, BUTTON_H);
                    right -= 10.;
                    (action.clone(), rect)
                })
                .collect();
            placed.reverse();
            for (button, rect) in &placed {
                if let (true, false, Some(action)) = (button.enabled, busy, &button.action) {
                    frame.controls.push((*rect, Control::Act(action.clone())));
                }
            }
            frame.items.push(Laid::Buttons { buttons: placed });
            cursor += BUTTON_H + GAP;
        }
        // Lay out open choice options last so they appear above other page content.
        if let Some((key, _)) = &page.menu
            && let Some((input, _)) =
                frame.controls.iter().find(|(_, control)| *control == Control::Choice(key.clone()))
            && let Some(field) = fields(block).into_iter().find(|field| field.key == *key)
        {
            let input = *input;
            let menu_w = input.w.min(360.);
            for (index, _) in field.options.iter().enumerate() {
                let rect = Rect::new(input.x, input.bottom() + 4. + index as f64 * OPTION_H, menu_w, OPTION_H);
                frame.controls.push((rect, Control::Option(key.clone(), index)));
            }
            let bottom = input.bottom() + 4. + field.options.len() as f64 * OPTION_H + 8.;
            cursor = cursor.max(bottom + GAP);
        }
        frame.height = (cursor - GAP - top).max(0.);
        Some(frame)
    }

    /// Returns the control at the hit index in the current layout.
    fn settings_plugin_control(&self, index: usize) -> Option<Control> {
        let frame = self.settings_frame();
        frame.plugin.as_ref()?.controls.get(index).map(|(_, control)| control.clone())
    }

    /// Activates a page control on click, Enter or Space.
    pub(super) fn settings_plugin_activate(&mut self, index: usize) {
        let Some(control) = self.settings_plugin_control(index) else { return };
        let page = &mut self.settings.plugin_page;
        if !matches!(control, Control::Field(_) | Control::Reveal(_)) {
            page.typing = None;
        }
        if !matches!(control, Control::Option(..) | Control::Choice(_)) {
            page.menu = None;
        }
        match control {
            Control::Field(key) => page.typing = Some(key),
            Control::Reveal(key) => {
                let field = page.draft_mut().fields.entry(key).or_default();
                field.reveal = !field.reveal;
            }
            Control::Choice(key) => {
                if page.menu.as_ref().is_some_and(|(open, _)| *open == key) {
                    page.menu = None;
                } else {
                    let Some((_, block)) = self.settings_plugin_page() else { return };
                    let Some(field) = fields(block).into_iter().find(|field| field.key == key) else { return };
                    let value = self.settings_plugin_choice(field);
                    let lit = field.options.iter().position(|option| option.value() == value).unwrap_or(0);
                    self.settings.plugin_page.menu = Some((key, lit));
                }
            }
            Control::Option(key, option) => self.settings_plugin_choose(&key, option),
            Control::Switch(key) => self.settings_plugin_toggle(&key),
            Control::Act(action) => self.settings_plugin_act(action),
            Control::Fold(title, fold) => {
                page.draft_mut().folds.insert(title, fold);
            }
        }
    }

    /// Selects an option in the draft.
    fn settings_plugin_choose(&mut self, key: &str, option: usize) {
        let Some((_, block)) = self.settings_plugin_page() else { return };
        let Some(field) = fields(block).into_iter().find(|field| field.key == key).cloned() else { return };
        let Some(value) = field.options.get(option).map(|option| option.value().to_string()) else { return };
        let page = &mut self.settings.plugin_page;
        page.menu = None;
        let draft = page.draft_mut();
        draft.errors.remove(key);
        draft.chosen.insert(key.to_string(), value);
        self.settings_plugin_mark_field(&field);
        // Keep keyboard focus on the choice field after selection.
        if let Some(index) = self.settings_frame().plugin.as_ref().and_then(|frame| {
            frame.controls.iter().position(|(_, control)| *control == Control::Choice(key.to_string()))
        }) {
            self.settings.focus = Some(Hit::Plugin(index));
        }
    }

    /// Flips a switch in the draft.
    fn settings_plugin_toggle(&mut self, key: &str) {
        let Some((_, block)) = self.settings_plugin_page() else { return };
        let Some(row) = switch_rows(block).into_iter().find(|row| row.key == key) else { return };
        let plugin = row.switch.as_ref().is_some_and(|switch| switch.checked);
        let checked = !self.settings_plugin_switch(row);
        let draft = self.settings.plugin_page.draft_mut();
        draft.switches.insert(key.to_string(), checked);
        draft.mark(key, checked != plugin);
    }

    /// Runs a button's action. Tool actions receive the current draft values. The panel handles
    /// other actions.
    fn settings_plugin_act(&mut self, action: ActionKind) {
        let Some((plugin, block)) = self.settings_plugin_page() else { return };
        let plugin = plugin.to_string();
        let ActionKind::Tool { name, arguments } = action else {
            self.panel_chip_action(&plugin, action);
            return;
        };
        let (values, secret, _) = page_values(block, self.settings.plugin_page.draft());
        let arguments = with_values(&arguments, values);
        let arguments = if secret { crate::plugins::Arguments::secret(arguments) } else { arguments.into() };
        let Some(plugins) = &self.plugins else { return };
        let call = plugins.settings_tool(plugin.clone(), name, arguments);
        self.settings.plugin_page.waiting.push(Waiting { call, plugin, applied: None });
        self.settings.message.clear();
    }

    /// Submits each changed plugin page to its `settings_apply` tool and returns the page count.
    /// Keeps each draft until the plugin accepts the changes.
    pub(super) fn settings_plugin_apply(&mut self) -> usize {
        self.settings.plugin_page.typing = None;
        self.settings.plugin_page.menu = None;
        let Some(plugins) = &self.plugins else { return 0 };
        let page = &self.settings.plugin_page;
        let mut sent = Vec::new();
        for (plugin, block) in self.settings_plugin_pages() {
            if !page.plugin_changed(plugin) || page.applying(plugin) {
                continue;
            }
            let draft = page.drafts.get(plugin);
            let (values, secret, filled) = page_values(block, draft);
            let arguments = with_values(&Value::Object(Map::new()), values);
            let arguments = if secret { crate::plugins::Arguments::secret(arguments) } else { arguments.into() };
            let call = plugins.settings_tool(plugin.to_string(), APPLY_TOOL.into(), arguments);
            sent.push(Waiting { call, plugin: plugin.to_string(), applied: Some(filled) });
        }
        let count = sent.len();
        let page = &mut self.settings.plugin_page;
        page.waiting.extend(sent);
        if count > 0 && page.refused {
            page.refused = false;
            self.settings.message.clear();
            self.settings.error = false;
        }
        count
    }

    /// Updates field errors and the status line from the tool response. After a successful apply
    /// request, clears the draft so the page shows the plugin's values again.
    pub(crate) fn settings_plugin_answered(&mut self, call: u64, result: Result<Value, String>) {
        let page = &mut self.settings.plugin_page;
        let Some(place) = page.waiting.iter().position(|waiting| waiting.call == call) else { return };
        let Waiting { plugin, applied, .. } = page.waiting.remove(place);
        let draft = page.drafts.entry(plugin.clone()).or_default();
        let accepted;
        let answered = match result {
            Ok(answer) => {
                let (errors, status) = read_answer(&answer);
                accepted = errors.is_empty();
                // Without a status of its own, the answer leaves the footer's.
                draft.status = None;
                if applied.is_none() && accepted && answer["applied"] == true {
                    draft.drop_edits();
                }
                if let Some(filled) = &applied {
                    // Mark sent secrets as saved if they have no field error.
                    draft.saved.extend(filled.iter().filter(|key| !errors.contains_key(*key)).cloned());
                    if accepted {
                        draft.drop_edits();
                    }
                }
                draft.errors = errors;
                status
            }
            Err(error) => {
                accepted = false;
                Some((error, false))
            }
        };
        let pages = self.settings_plugin_pages();
        let block = pages.iter().find(|(candidate, _)| *candidate == plugin).map(|(_, block)| *block);
        let own = block.and_then(page_status);
        let title = block
            .map_or(plugin.clone(), |block| if block.title.is_empty() { plugin.clone() } else { block.title.clone() });
        if let Some(answered) = answered
            && let Some(draft) = self.settings.plugin_page.drafts.get_mut(&plugin)
        {
            draft.status = Some((answered, own));
        }
        if applied.is_some() {
            let page = &mut self.settings.plugin_page;
            if !accepted {
                self.settings.message = format!("Could not apply changes. Open {title} in Settings for details.");
                self.settings.error = true;
                page.refused = true;
                page.close_when_applied = false;
            } else if !self.settings.error {
                self.settings.message = "Settings applied.".into();
            }
            // After applying from the close dialog, wait for the last plugin before closing.
            if page.close_when_applied && !page.applying_any() {
                page.close_when_applied = false;
                if !self.settings_unsaved() && self.settings.display_preview.is_none() {
                    self.close_settings();
                }
            }
        }
        self.invalidate_settings_client();
        self.schedule_render();
    }

    /// Checks whether a page field has keyboard focus.
    pub(super) fn settings_plugin_typing(&self) -> bool {
        self.settings.plugin_page.typing.is_some() && self.settings_plugin_page().is_some()
    }

    /// Handles keys for a field or an open choice menu. Returns whether the page handled the key.
    pub(super) fn settings_plugin_key(&mut self, sym: u32, mods: Mods) -> bool {
        if self.settings_plugin_page().is_none() {
            return false;
        }
        if let Some((key, lit)) = self.settings.plugin_page.menu.clone() {
            let count = self
                .settings_plugin_page()
                .and_then(|(_, block)| fields(block).into_iter().find(|field| field.key == key))
                .map_or(1, |field| field.options.len().max(1));
            let page = &mut self.settings.plugin_page;
            match sym {
                keysyms::KEY_Escape | keysyms::KEY_Tab | keysyms::KEY_ISO_Left_Tab => page.menu = None,
                keysyms::KEY_Up => page.menu = Some((key, (lit + count - 1) % count)),
                keysyms::KEY_Down => page.menu = Some((key, (lit + 1) % count)),
                keysyms::KEY_Page_Up | keysyms::KEY_Home => page.menu = Some((key, 0)),
                keysyms::KEY_Page_Down | keysyms::KEY_End => page.menu = Some((key, count - 1)),
                keysyms::KEY_Return | keysyms::KEY_space => self.settings_plugin_choose(&key, lit),
                _ => {}
            }
            self.schedule_render();
            return true;
        }
        let Some(key) = self.settings.plugin_page.typing.clone() else { return false };
        let Some(field) = self
            .settings_plugin_page()
            .and_then(|(_, block)| fields(block).into_iter().find(|field| field.key == key))
            .cloned()
        else {
            self.settings.plugin_page.typing = None;
            return false;
        };
        match sym {
            keysyms::KEY_Escape => self.settings.plugin_page.typing = None,
            keysyms::KEY_Tab | keysyms::KEY_ISO_Left_Tab => {
                // Move focus using the normal Settings tab order.
                self.settings.plugin_page.typing = None;
                return false;
            }
            // Enter ends editing, as in built-in fields. The draft already contains the text.
            keysyms::KEY_Return | keysyms::KEY_KP_Enter => self.settings.plugin_page.typing = None,
            _ => {
                let draft = self.settings.plugin_page.draft_mut();
                let state = draft.fields.entry(key.clone()).or_insert_with(|| FieldState::starting(&field));
                state.input.hidden = field.secret && !state.reveal;
                let typed = state.input.key(&mut self.settings.compose, sym, mods);
                if typed.changed {
                    draft.errors.remove(&key);
                    self.settings_plugin_mark_field(&field);
                }
                self.field_clipboard(typed.clipboard, crate::launcher::Paste::Settings(self.settings.editor_epoch));
            }
        }
        self.schedule_render();
        true
    }

    /// Pastes a single line into the focused field.
    pub(super) fn settings_plugin_paste(&mut self, text: &str) -> bool {
        if !self.settings_plugin_typing() {
            return false;
        }
        let Some(key) = self.settings.plugin_page.typing.clone() else { return false };
        let Some(field) = self
            .settings_plugin_page()
            .and_then(|(_, block)| fields(block).into_iter().find(|field| field.key == key))
            .cloned()
        else {
            return false;
        };
        let draft = self.settings.plugin_page.draft_mut();
        let state = draft.fields.entry(key.clone()).or_insert_with(|| FieldState::starting(&field));
        state.input.hidden = field.secret && !state.reveal;
        if state.input.paste(text) {
            draft.errors.remove(&key);
            self.settings_plugin_mark_field(&field);
        }
        true
    }

    /// Returns the field text's starting position and width.
    fn settings_plugin_text_rect(input: Rect, secret: bool) -> Rect {
        Rect::new(input.x + 10., input.y, input.w - if secret { 82. } else { 20. }, input.h)
    }

    /// Places the caret at the pointer position. Extends the selection when `extend` is set.
    pub(super) fn settings_plugin_caret(&mut self, frame: &Frame, point: Point, extend: bool) -> bool {
        let Some(key) = self.settings.plugin_page.typing.clone() else { return false };
        let Some(plugin) = &frame.plugin else { return false };
        let Some(input) =
            plugin.controls.iter().find(|(_, control)| *control == Control::Field(key.clone())).map(|(rect, _)| *rect)
        else {
            return false;
        };
        let Some(field) = self
            .settings_plugin_page()
            .and_then(|(_, block)| fields(block).into_iter().find(|field| field.key == key))
            .cloned()
        else {
            return false;
        };
        let text = Self::settings_plugin_text_rect(input, field.secret);
        let draft = self.settings.plugin_page.draft_mut();
        let state = draft.fields.entry(key).or_insert_with(|| FieldState::starting(&field));
        state.input.hidden = field.secret && !state.reveal;
        state.input.click_masked(
            &mut self.text.borrow_mut(),
            "\u{2022}",
            &self.theme.font,
            12.,
            text.w as f32,
            (point.x - text.x).max(0.) as f32,
            extend,
        );
        true
    }

    /// Returns the focused field's selection for middle-click paste.
    pub(super) fn settings_plugin_selected_text(&self) -> Option<String> {
        let page = &self.settings.plugin_page;
        page.draft()?.fields.get(page.typing.as_ref()?)?.input.selected_text()
    }

    /// Clears field focus and closes the choice menu when the user presses elsewhere.
    pub(super) fn settings_plugin_release(&mut self, hit: Hit) {
        if !matches!(hit, Hit::Plugin(_)) {
            self.settings.plugin_page.typing = None;
            self.settings.plugin_page.menu = None;
        }
    }

    /// Focuses a page field during tab navigation.
    pub(super) fn settings_plugin_tab_into(&mut self, index: usize) {
        self.settings.plugin_page.typing = match self.settings_plugin_control(index) {
            Some(Control::Field(key)) => Some(key),
            _ => None,
        };
    }

    /// Checks whether to show the text cursor over the hit control.
    pub(super) fn settings_plugin_text_hit(&self, frame: &Frame, index: usize) -> bool {
        frame
            .plugin
            .as_ref()
            .and_then(|plugin| plugin.controls.get(index))
            .is_some_and(|(_, control)| matches!(control, Control::Field(_)))
    }

    /// Draws the page's cards, fields, rows, buttons and notes. Draws an open choice menu above
    /// them.
    pub(super) fn settings_draw_plugin_page(&self, painter: &mut Painter<'_>, frame: &PluginFrame, pointer: Point) {
        let theme = &self.theme;
        let page = &self.settings.plugin_page;
        let draft = page.draft();
        let none = HashSet::new();
        let focused = |control: &Control| {
            matches!(self.settings.focus, Some(Hit::Plugin(index))
                if frame.controls.get(index).is_some_and(|(_, focused)| focused == control))
        };
        let usable = |control: &Control| frame.controls.iter().any(|(_, candidate)| candidate == control);
        for (card, heading) in &frame.cards {
            if !heading.is_empty() {
                painter.text(
                    &heading.to_uppercase(),
                    Rect::new(card.x + 2., card.y - 24., card.w, 20.),
                    Style::new(10., theme.muted).weight(600),
                );
            }
            painter.shape(*card, Shape { border_width: 1., border: theme.border, ..Shape::filled(theme.surface, 8.) });
        }
        let mut menu = None;
        for item in &frame.items {
            match item {
                Laid::Line(rect) => painter.fill(*rect, theme.border, 0.),
                Laid::Fold { title, folded, rect } => {
                    let focused = matches!(self.settings.focus, Some(Hit::Plugin(index)) if frame
                        .controls
                        .get(index)
                        .is_some_and(|(_, control)| matches!(control, Control::Fold(name, _) if name == title)));
                    if focused {
                        let ring = Shape { border_width: 1., border: theme.accent, radius: 8., ..Default::default() };
                        painter.shape(*rect, ring);
                    }
                    painter.text(
                        title,
                        Rect::new(rect.x + PAD, rect.y, rect.w - 2. * PAD - 24., rect.h),
                        Style::new(12., theme.text).weight(500),
                    );
                    let colour = if rect.contains(pointer) { theme.text } else { theme.muted };
                    painter.glyph(
                        if *folded { glyph::CHEVRON_DOWN } else { glyph::CHEVRON_UP },
                        Rect::new(rect.right() - PAD - 16., rect.y, 16., rect.h),
                        13,
                        colour,
                    );
                }
                Laid::Text { text, rect } => {
                    let colour = if text.alert { theme.danger } else { theme.muted };
                    let size = if text.look == TextLook::Caption { 10.5 } else { 11.5 };
                    painter.text(&text.text, *rect, Style::new(size, colour).lines(8));
                }
                Laid::Field { field, label, detail, input, error } => {
                    painter.text(&field.label, *label, Style::new(12., theme.text).weight(500));
                    if let Some(rect) = detail {
                        painter.text(&field.detail, *rect, Style::new(11., theme.muted).lines(3));
                    }
                    let wrong = draft.and_then(|draft| draft.errors.get(&field.key));
                    if let (Some(rect), Some(message)) = (error, wrong) {
                        painter.text(message, *rect, Style::new(11., theme.danger).lines(3));
                    }
                    let typing = page.typing.as_ref() == Some(&field.key);
                    let choice = !field.options.is_empty();
                    let control =
                        if choice { Control::Choice(field.key.clone()) } else { Control::Field(field.key.clone()) };
                    let hovered = input.contains(pointer);
                    let border = match () {
                        _ if wrong.is_some() => theme.danger,
                        _ if typing || focused(&control) => theme.accent,
                        _ if hovered => theme.muted,
                        _ => theme.border,
                    };
                    let fill = if choice { theme.surface_raised } else { theme.background.alpha(0.6) };
                    painter.shape(*input, Shape { border_width: 1., border, ..Shape::filled(fill, 6.) });
                    if choice {
                        let value = self.settings_plugin_choice(field);
                        let shown = field.options.iter().find(|option| option.value() == value);
                        let (label, colour) = match shown {
                            Some(option) => (option.title.as_str(), theme.text),
                            None if !field.placeholder.is_empty() => (field.placeholder.as_str(), theme.muted),
                            None => ("Choose\u{2026}", theme.muted),
                        };
                        painter.text(
                            label,
                            Rect::new(input.x + 12., input.y, input.w - 44., input.h),
                            Style::new(12., colour),
                        );
                        painter.glyph(
                            glyph::CHEVRON_DOWN,
                            Rect::new(input.right() - 26., input.y, 16., input.h),
                            12,
                            theme.muted,
                        );
                        if page.menu.as_ref().is_some_and(|(open, _)| *open == field.key) {
                            menu = Some(field);
                        }
                        continue;
                    }
                    let state = draft.and_then(|draft| draft.fields.get(&field.key));
                    let reveal = !field.secret || state.is_some_and(|state| state.reveal);
                    let text = Self::settings_plugin_text_rect(*input, field.secret);
                    let starting = crate::text_input::TextInput::new(field.initial());
                    let typed = state.map_or(&starting, |state| &state.input);
                    if typed.text.is_empty() && !typing {
                        // Show Saved in place of the placeholder for a saved secret.
                        let saved = reads_saved(field, draft.map_or(&none, |draft| &draft.saved));
                        let placeholder = if saved { "Saved" } else { field.placeholder.as_str() };
                        painter.text(placeholder, text, Style::new(12., theme.muted.alpha(0.7)));
                    }
                    let (shown, cursor, anchor) = if reveal {
                        (typed.text.clone(), typed.cursor, typed.anchor)
                    } else {
                        let dot = "\u{2022}";
                        let dots = |end: usize| typed.text[..end.min(typed.text.len())].chars().count() * dot.len();
                        (dot.repeat(typed.text.chars().count()), dots(typed.cursor), typed.anchor.map(dots))
                    };
                    let look =
                        crate::text::Field { cursor, anchor, visible: typing, accent: theme.accent.straight_rgba8() };
                    if let Some(image) =
                        self.text.borrow_mut().field(&shown, &theme.font, 12., theme.text, text.w as f32, look)
                    {
                        painter.image(&image.buffer, (text.x, text.y + (text.h - image.height) / 2.));
                    }
                    if field.secret {
                        let reveal_control = Control::Reveal(field.key.clone());
                        if let Some((rect, _)) = frame.controls.iter().find(|(_, control)| *control == reveal_control) {
                            let drawn = Button::new(if reveal { "Hide" } else { "Show" }, Look::Quiet)
                                .focused(focused(&reveal_control));
                            painter.button(*rect, drawn, rect.contains(pointer));
                        }
                    }
                }
                Laid::Row { row, rect, switch, buttons } => {
                    let enabled = row.enabled;
                    let right =
                        buttons.first().map_or(switch.map_or(rect.right() - 16., |switch| switch.x), |first| first.x)
                            - 12.;
                    let value_w = row
                        .value
                        .as_ref()
                        .map_or(0., |value| painter.measure(value, 200., Style::new(12., theme.text)).0 + 12.);
                    let text_w = (right - rect.x - PAD - value_w).max(1.);
                    let title_colour = if row.dim || !enabled { theme.muted } else { theme.text };
                    let top = if row.detail.is_empty() { rect.y + (ROW - 21.) / 2. } else { rect.y + (ROW - 42.) / 2. };
                    painter.text(
                        &row.title,
                        Rect::new(rect.x + PAD, top, text_w, 21.),
                        Style::new(12., title_colour).weight(500),
                    );
                    if !row.detail.is_empty() {
                        let colour = if row.alert { theme.danger } else { theme.muted };
                        painter.text(
                            &row.detail,
                            Rect::new(rect.x + PAD, top + 22., text_w, 20.),
                            Style::new(11., colour),
                        );
                    }
                    if let Some(value) = &row.value {
                        painter.text(
                            value,
                            Rect::new(right - value_w + 12., rect.y, value_w, ROW),
                            Style::new(12., theme.muted),
                        );
                    }
                    for (button, place) in row.buttons.iter().zip(buttons) {
                        let control = button.action.clone().map(Control::Act);
                        let live = control.as_ref().is_some_and(&usable);
                        let look = if button.primary {
                            Look::Primary
                        } else if button.warning {
                            Look::Warning
                        } else {
                            Look::Plain
                        };
                        let drawn = Button::new(&button.title, look)
                            .enabled(live)
                            .focused(live && control.as_ref().is_some_and(&focused));
                        painter.button(*place, drawn, live && place.contains(pointer));
                    }
                    if let (Some(place), Some(switch)) = (switch, &row.switch) {
                        let control = (!row.key.is_empty()).then(|| Control::Switch(row.key.clone()));
                        let live = control.as_ref().is_some_and(&usable);
                        let checked = self.settings_plugin_switch(row);
                        crate::panel::draw_switch(painter, *place, checked, switch.pending, live);
                        if live && control.as_ref().is_some_and(&focused) {
                            painter.shape(
                                place.inset(-3.),
                                Shape { border_width: 1., border: theme.accent, radius: 14., ..Default::default() },
                            );
                        }
                    }
                }
                Laid::Buttons { buttons } => {
                    for (button, place) in buttons {
                        let control = button.action.clone().map(Control::Act);
                        let live = control.as_ref().is_some_and(&usable);
                        let look = if button.primary {
                            Look::Primary
                        } else if button.warning {
                            Look::Warning
                        } else {
                            Look::Plain
                        };
                        let drawn = Button::new(&button.title, look)
                            .enabled(live)
                            .focused(live && control.as_ref().is_some_and(&focused));
                        painter.button(*place, drawn, live && place.contains(pointer));
                    }
                }
            }
        }
        if let Some(field) = menu {
            let options: Vec<Rect> = frame
                .controls
                .iter()
                .filter(|(_, control)| matches!(control, Control::Option(key, _) if *key == field.key))
                .map(|(rect, _)| *rect)
                .collect();
            if let (Some(first), Some(last)) = (options.first(), options.last()) {
                painter.shape(
                    Rect::new(first.x - 4., first.y - 4., first.w + 8., last.bottom() - first.y + 8.),
                    Shape {
                        border_width: 1.,
                        border: theme.border,
                        glow_radius: 16.,
                        glow: Colour([0., 0., 0., 0.35]),
                        ..Shape::filled(theme.surface, 8.)
                    },
                );
            }
            let lit = page.menu.as_ref().map_or(0, |(_, lit)| *lit);
            let value = self.settings_plugin_choice(field);
            for ((position, option), rect) in field.options.iter().enumerate().zip(options) {
                if position == lit || rect.contains(pointer) {
                    painter.fill(rect, theme.surface_raised, 5.);
                }
                let chosen = option.value() == value;
                painter.text(
                    &option.title,
                    Rect::new(rect.x + 12., rect.y, rect.w - 40., rect.h),
                    Style::new(12., if chosen { theme.accent } else { theme.text }),
                );
                if chosen {
                    painter.glyph(glyph::CHECK, Rect::new(rect.right() - 28., rect.y, 18., rect.h), 14, theme.accent);
                }
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test assertions")]
mod tests {
    use super::*;

    fn page(json: &str) -> Block {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn groups_are_cards_and_loose_items_share_one() {
        let block = page(
            r#"{"title":"Lamps","views":[{"items":[
                {"type":"text","text":"Connect your bridge."},
                {"type":"field","id":"host","label":"Bridge"},
                {"type":"group","title":"Account","items":[
                    {"type":"field","id":"key","label":"API key","secret":true},
                    {"type":"month","year":2026,"month":1}]},
                {"type":"rule"},
                {"type":"buttons","buttons":[{"title":"Test","enabled":true}]},
                {"type":"card","id":"left out"}]}]}"#,
        );
        let made = cards(&block.views[0].items);
        let shape: Vec<(&str, usize)> = made.iter().map(|card| (card.title, card.items.len())).collect();
        // Skip the unsupported month item and the card after the rule. Keep the field in its group.
        assert_eq!(shape, [("", 2), ("Account", 1), ("", 1)]);
        let ids: Vec<&str> = fields(&block).iter().map(|field| field.key.as_str()).collect();
        assert_eq!(ids, ["host", "key"]);
    }

    #[test]
    fn a_group_that_starts_folded_folds() {
        let block = page(
            r#"{"views":[{"items":[
                {"type":"group","title":"Help","folded":true,"items":[{"type":"text","text":"Try again."}]},
                {"type":"group","title":"Account","folded":true,"items":[{"type":"field","id":"key"}]},
                {"type":"group","title":"Lamps","items":[{"type":"text","text":"None"}]}]}]}"#,
        );
        let made = cards(&block.views[0].items);
        let folded = |draft: &Draft| made.iter().map(|card| is_folded(card, Some(draft))).collect::<Vec<_>>();
        let mut draft = Draft::default();
        assert_eq!(folded(&draft), [true, true, false]);
        // Only a group that starts folded has a heading to click.
        assert!(made[2].folds.is_none());
        draft.folds.insert("Help".into(), Fold { folded: false, started: true });
        assert_eq!(folded(&draft), [false, true, false]);
        // An error is never hidden.
        draft.errors.insert("key".into(), "Wrong".into());
        assert_eq!(folded(&draft), [false, false, false]);
    }

    #[test]
    fn a_tool_gets_every_field_by_its_id() {
        let arguments = with_values(
            &serde_json::json!({"mode": "test", "host": "old"}),
            vec![("host".into(), "10.0.0.2".into()), ("key".into(), "s3cret".into()), ("shout".into(), true.into())],
        );
        assert_eq!(arguments, serde_json::json!({"mode": "test", "host": "10.0.0.2", "key": "s3cret", "shout": true}));
        // Replace non-object arguments with an object containing the field values.
        assert_eq!(with_values(&Value::Null, vec![("a".into(), Value::from("b"))]), serde_json::json!({"a": "b"}));
    }

    #[test]
    fn answers_name_wrong_fields_and_set_the_status() {
        let (errors, status) = read_answer(&serde_json::json!({
            "errors": {"key": "This key was refused", "host": "", "other": 3},
            "status": "Not connected",
            "good": false
        }));
        assert_eq!(errors.len(), 1);
        assert_eq!(errors["key"], "This key was refused");
        assert_eq!(status, Some(("Not connected".into(), false)));
        let (errors, status) = read_answer(&serde_json::json!({"status": "Connected"}));
        assert!(errors.is_empty());
        assert_eq!(status, Some(("Connected".into(), true)));
        assert_eq!(read_answer(&serde_json::json!({"saved": true})).1, None);
    }

    #[test]
    fn a_saved_secret_reads_as_saved() {
        let block = page(
            r#"{"views":[{"items":[
                {"type":"field","id":"key","label":"Key","secret":true,"saved":true,"placeholder":"Not set"},
                {"type":"field","id":"other","label":"Other","secret":true,"placeholder":"Not set"},
                {"type":"field","id":"name","label":"Name","saved":true},
                {"type":"field","id":"dropped","label":"Dropped","secret":true,"saved":false}]}]}"#,
        );
        let found = fields(&block);
        let none = std::collections::HashSet::new();
        assert!(reads_saved(found[0], &none));
        assert!(!reads_saved(found[1], &none));
        // Show Saved after a successful submission from this page.
        assert!(reads_saved(found[1], &["other".to_string()].into_iter().collect()));
        // Unless the plugin says it did not keep it.
        assert!(!reads_saved(found[3], &["dropped".to_string()].into_iter().collect()));
        // The saved marker applies only to secret fields.
        assert!(!reads_saved(found[2], &none));
        // A saved secret still starts empty.
        assert_eq!(found[0].initial(), "");
    }

    #[test]
    fn apply_sends_the_draft_and_the_plugin_values() {
        let block = page(
            r#"{"views":[{"items":[
                {"type":"field","id":"host","label":"Host","value":"old"},
                {"type":"field","id":"room","label":"Room","value":"living",
                 "options":[{"title":"Living"},{"title":"Kitchen","value":"kitchen"}]},
                {"type":"field","id":"key","label":"Key","secret":true,"saved":true},
                {"type":"row","id":"shout","title":"Shout","enabled":true,"switch":{"on":false}},
                {"type":"row","title":"No id","enabled":true,"switch":{"on":true}}]}]}"#,
        );
        // Without a draft, the submission uses the plugin's values and an empty secret.
        let (values, secret, filled) = page_values(&block, None);
        assert!(secret);
        assert!(filled.is_empty());
        assert_eq!(
            Value::Object(values.into_iter().collect()),
            serde_json::json!({
                "host": "old", "room": "living", "key": "", "shout": false
            })
        );
        let mut draft = Draft::default();
        draft.fields.insert("host".into(), FieldState::starting(fields(&block)[0]));
        draft.fields.get_mut("host").unwrap().input = crate::text_input::TextInput::new("new");
        draft.fields.insert("key".into(), FieldState::default());
        draft.fields.get_mut("key").unwrap().input = crate::text_input::TextInput::new("s3cret");
        draft.chosen.insert("room".into(), "kitchen".into());
        draft.switches.insert("shout".into(), true);
        let (values, _, filled) = page_values(&block, Some(&draft));
        assert_eq!(filled, ["key"]);
        assert_eq!(
            Value::Object(values.into_iter().collect()),
            serde_json::json!({
                "host": "new", "room": "kitchen", "key": "s3cret", "shout": true
            })
        );
    }

    #[test]
    fn edits_count_as_changes_until_discarded() {
        let mut page = Page::default();
        page.reset(Some("lamps".into()));
        let draft = page.draft_mut();
        draft.switches.insert("sensors".into(), false);
        draft.mark("sensors", true);
        draft.mark("host", true);
        draft.mark("host", false);
        draft.errors.insert("host".into(), "Wrong".into());
        assert_eq!(page.changes(), 1);
        assert!(page.plugin_changed("lamps"));
        // Moving to another page keeps the draft.
        page.reset(Some("other".into()));
        assert_eq!(page.changes(), 1);
        page.discard();
        assert_eq!(page.changes(), 0);
        let draft = &page.drafts["lamps"];
        assert!(draft.switches.is_empty() && draft.errors.is_empty());
    }

    #[test]
    fn choices_send_their_value_and_secrets_start_empty() {
        let block = page(
            r#"{"views":[{"items":[
                {"type":"field","id":"region","label":"Region","value":"eu",
                 "options":[{"title":"Europe","value":"eu"},{"title":"Asia"}]},
                {"type":"field","id":"key","label":"Key","secret":true,"value":"leaked"}]}]}"#,
        );
        let found = fields(&block);
        assert_eq!(found[0].options[0].value(), "eu");
        assert_eq!(found[0].options[1].value(), "Asia");
        assert_eq!(found[0].initial(), "eu");
        assert_eq!(found[1].initial(), "");
    }
}
