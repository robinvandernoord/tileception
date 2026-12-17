//! Plugins' pages in Settings: a plugin describes its page in its
//! `tileception://settings` resource, a block in the panel's format, and
//! Tileception draws it as a Settings page, after its own pages in the
//! sidebar. A page is one column: fields (text, secret or a choice),
//! switches, rows that say something, buttons and notes, in cards headed by
//! the block's groups. Fields are drawn and edited as every field is
//! (`text_input`, `text::field`) and buttons through `Painter::button`.
//!
//! The plugin decides; Tileception only shows. A button's or a field's
//! `submit` tool gets every field's value, by `id`, in its arguments, and
//! its answer can name what is wrong with a field (`errors`), shown under
//! it, and set the page's status line (`status`, `good`). The status line
//! is the page's footer text until the plugin answers otherwise. There are
//! no rules for checking fields, no layout beyond one column and nothing
//! else that changes live: what is typed stays until the page is left.
//!
//! Unlike other pages these are not config.toml settings: they go to the
//! plugin at once, outside the draft.

use std::collections::HashMap;

use serde_json::{Map, Value};
use zeroize::Zeroize;

use super::*;
use crate::{
    panel::{
        FieldState,
        block::{Block, Field, FooterAction, Item, Row, Text, TextLook},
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
/// The widest a field's box gets on a wide page.
const BOX_W: f64 = 520.;

/// A status line, and whether it is good news.
type Status = (String, bool);

/// What the page keeps while it shows: what was typed and chosen, which
/// field has the keyboard, an open choice and what the plugin answered.
#[derive(Default)]
pub(super) struct Page {
    /// The plugin whose page shows.
    plugin: Option<String>,
    /// Text typed into fields, by `id`.
    fields: HashMap<String, FieldState>,
    /// Options chosen, by field `id`.
    chosen: HashMap<String, String>,
    /// The field that has the keyboard.
    typing: Option<String>,
    /// The choice whose options show, and the one lit.
    menu: Option<(String, usize)>,
    /// What the plugin said is wrong, by field `id`.
    errors: HashMap<String, String>,
    /// The status line the plugin last answered with, and whether it is
    /// good news, with the page's own status line then: the answer holds
    /// until the plugin changes that.
    status: Option<(Status, Option<Status>)>,
    /// Calls not answered yet, with the secrets each sent.
    waiting: Vec<(u64, Vec<String>)>,
    /// Secrets saved by a call that answered without an error for them,
    /// which read as saved until the page is left.
    saved: std::collections::HashSet<String>,
}

impl Page {
    /// Forgets what the page held, secrets first.
    fn reset(&mut self, plugin: Option<String>) {
        *self = Page { plugin, ..Page::default() };
    }
}

/// A control on the page, for clicks and Tab.
#[derive(Clone, PartialEq)]
pub(super) enum Control {
    /// A text or secret field, by `id`.
    Field(String),
    /// A choice field, by `id`, which opens its options.
    Choice(String),
    /// A secret field's Show or Hide.
    Reveal(String),
    /// One of an open choice's options.
    Option(String, usize),
    /// A switch, or a button: what it does, and whether it is the page's
    /// main button.
    Act(ActionKind, bool),
}

/// An item as laid out.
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
}

/// Where everything on the page goes, below its heading.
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
                Laid::Text { rect, .. } | Laid::Line(rect) => move_rect(rect),
            }
        }
    }
}

/// The cards a page's items make: each group is a card under its title,
/// and the items between groups share an untitled one. A rule starts a new
/// card; other items a page cannot show are left out.
fn cards(items: &[Item]) -> Vec<(String, Vec<&Item>)> {
    let mut cards: Vec<(String, Vec<&Item>)> = Vec::new();
    let mut loose: Vec<&Item> = Vec::new();
    fn flush<'a>(loose: &mut Vec<&'a Item>, cards: &mut Vec<(String, Vec<&'a Item>)>) {
        if !loose.is_empty() {
            cards.push((String::new(), std::mem::take(loose)));
        }
    }
    for item in items {
        match item {
            Item::Group(group) => {
                flush(&mut loose, &mut cards);
                let inside: Vec<&Item> = group.items.iter().filter(|item| shown(item)).collect();
                if !inside.is_empty() {
                    cards.push((group.title.clone(), inside));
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

/// Whether a page shows this item: fields, rows, buttons, text and room.
fn shown(item: &Item) -> bool {
    matches!(item, Item::Field(_) | Item::Row(_) | Item::Buttons(_) | Item::Text(_) | Item::Space(_))
}

/// The fields of a page, wherever they are.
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

/// Whether an empty secret reads as saved: the plugin says one is, or
/// it took one from this page.
fn reads_saved(field: &Field, saved: &std::collections::HashSet<String>) -> bool {
    field.secret && (field.saved || saved.contains(&field.key))
}

/// The page's own status line: its footer's text, and whether that is
/// good news.
fn page_status(block: &Block) -> Option<Status> {
    block.footer.as_ref().filter(|footer| !footer.text.is_empty()).map(|footer| (footer.text.clone(), footer.good))
}

/// What a page's answer says: the errors by field and the status line.
/// Anything else in it is the plugin's own.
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

/// The arguments a tool gets: its own, with every field's value by `id`.
/// A tool's own argument of the same name gives way to the field.
fn with_values(arguments: &Value, values: Vec<(String, String)>) -> Value {
    let mut map = arguments.as_object().cloned().unwrap_or_else(Map::new);
    for (name, value) in values {
        map.insert(name, Value::String(value));
    }
    Value::Object(map)
}

impl Tileception {
    /// The plugins' pages, in the panel's order.
    pub(super) fn settings_plugin_pages(&self) -> Vec<(&str, &Block)> {
        self.plugins.as_ref().map(crate::plugins::Host::pages).unwrap_or_default()
    }

    /// How many pages the sidebar lists: Tileception's own, then the
    /// plugins'.
    pub(super) fn settings_page_count(&self) -> usize {
        CATEGORIES.len() + self.settings_plugin_pages().len()
    }

    /// A page's title, icon and description, a plugin's page included.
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

    /// The plugin page that shows, with its plugin.
    pub(super) fn settings_plugin_page(&self) -> Option<(&str, &Block)> {
        let plugin = self.settings.plugin_page.plugin.as_deref()?;
        if self.settings.page.is_none_or(|page| page < CATEGORIES.len()) || !self.settings.query.is_empty() {
            return None;
        }
        self.settings_plugin_pages().into_iter().find(|(candidate, _)| *candidate == plugin)
    }

    /// The page shown changed: a plugin's page starts afresh, and what was
    /// typed on another is forgotten.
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

    /// The sidebar's place of a plugin's page, by its plugin id.
    pub(crate) fn settings_plugin_page_of(&self, plugin: &str) -> Option<usize> {
        self.settings_plugin_pages()
            .iter()
            .position(|(candidate, _)| *candidate == plugin)
            .map(|index| CATEGORIES.len() + index)
    }

    /// Opens Settings on a plugin's page by its title, as `settings`
    /// actions ask. Returns whether there is one.
    pub(super) fn settings_plugin_named(&self, title: &str) -> Option<usize> {
        let title = title.trim();
        self.settings_plugin_pages()
            .iter()
            .position(|(plugin, block)| block.title.eq_ignore_ascii_case(title) || plugin.eq_ignore_ascii_case(title))
            .map(|index| CATEGORIES.len() + index)
    }

    /// The plugins' pages changed: the page that shows follows its plugin
    /// to its new place in the sidebar, or goes back to the overview when
    /// its plugin offers no page any more.
    pub(crate) fn settings_plugin_pages_changed(&mut self) {
        if !self.settings.open {
            return;
        }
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

    /// The page's status line: the plugin's last answer, until the page's
    /// own status line, its footer's text, changes; else that.
    pub(super) fn settings_plugin_status(&self) -> Option<Status> {
        let (_, block) = self.settings_plugin_page()?;
        let own = page_status(block);
        match &self.settings.plugin_page.status {
            Some((answer, then)) if *then == own => Some(answer.clone()),
            _ => own,
        }
    }

    /// A field's text as it is now: typed, else what the page gave it.
    fn settings_plugin_text<'a>(&'a self, field: &'a Field) -> &'a str {
        self.settings.plugin_page.fields.get(&field.key).map_or(field.initial(), |state| state.input.text.as_str())
    }

    /// A choice's value as it is now: chosen, else the page's.
    fn settings_plugin_choice<'a>(&'a self, field: &'a Field) -> &'a str {
        self.settings.plugin_page.chosen.get(&field.key).map_or(field.value.as_str(), String::as_str)
    }

    /// Lays the page out from `top`, before scrolling.
    pub(super) fn settings_plugin_layout(&self, left: f64, top: f64, width: f64) -> Option<PluginFrame> {
        let (_, block) = self.settings_plugin_page()?;
        let page = &self.settings.plugin_page;
        let mut frame = PluginFrame { cards: Vec::new(), items: Vec::new(), controls: Vec::new(), height: 0. };
        let mut cursor = top;
        let inner = width - 2. * PAD;
        let busy = !page.waiting.is_empty();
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
        for (heading, items) in cards(items) {
            if !heading.is_empty() {
                cursor += HEADING;
            }
            let start = cursor;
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
                        let error = page.errors.get(&field.key).map(|message| {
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
                                frame.controls.push((*rect, Control::Act(action.clone(), button.primary)));
                            }
                        }
                        if let (Some(rect), Some(action)) =
                            (switch, row.switch.as_ref().and_then(|switch| switch.action.as_ref()))
                            && usable
                        {
                            frame.controls.push((rect, Control::Act(action.clone(), false)));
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
                                frame.controls.push((*rect, Control::Act(action.clone(), button.primary)));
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
                    frame.controls.push((*rect, Control::Act(action.clone(), button.primary)));
                }
            }
            frame.items.push(Laid::Buttons { buttons: placed });
            cursor += BUTTON_H + GAP;
        }
        // An open choice's options go last: over what is under them.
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

    /// The control a hit is, on the page as laid out now.
    fn settings_plugin_control(&self, index: usize) -> Option<Control> {
        let frame = self.settings_frame();
        frame.plugin.as_ref()?.controls.get(index).map(|(_, control)| control.clone())
    }

    /// A click on, or Enter or Space at, one of the page's controls.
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
                let field = page.fields.entry(key).or_default();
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
            Control::Act(action, _) => self.settings_plugin_act(action),
        }
    }

    /// Chooses one of a choice's options; the field's `submit` runs with it.
    fn settings_plugin_choose(&mut self, key: &str, option: usize) {
        let Some((_, block)) = self.settings_plugin_page() else { return };
        let Some(field) = fields(block).into_iter().find(|field| field.key == key) else { return };
        let Some(value) = field.options.get(option).map(|option| option.value().to_string()) else { return };
        let submit = field.submit.as_ref().filter(|submit| submit.enabled).and_then(|submit| submit.action.clone());
        let page = &mut self.settings.plugin_page;
        page.menu = None;
        page.errors.remove(key);
        page.chosen.insert(key.to_string(), value);
        // Focus stays on the choice, for the keys after.
        if let Some(index) = self.settings_frame().plugin.as_ref().and_then(|frame| {
            frame.controls.iter().position(|(_, control)| *control == Control::Choice(key.to_string()))
        }) {
            self.settings.focus = Some(Hit::Plugin(index));
        }
        if let Some(action) = submit {
            self.settings_plugin_act(action);
        }
    }

    /// Does what a control asks: a tool gets the fields' values; other
    /// actions are done as the panel does them.
    fn settings_plugin_act(&mut self, action: ActionKind) {
        let Some((plugin, block)) = self.settings_plugin_page() else { return };
        let plugin = plugin.to_string();
        let ActionKind::Tool { name, arguments } = action else {
            self.panel_chip_action(&plugin, action);
            return;
        };
        let mut secret = false;
        let values: Vec<(String, String)> = fields(block)
            .into_iter()
            .filter(|field| !field.key.is_empty())
            .map(|field| {
                secret |= field.secret;
                let value = if field.options.is_empty() {
                    self.settings_plugin_text(field)
                } else {
                    self.settings_plugin_choice(field)
                };
                (field.key.clone(), value.to_string())
            })
            .collect();
        let secrets: Vec<String> =
            fields(block).into_iter().filter(|field| field.secret).map(|field| field.key.clone()).collect();
        // The secrets sent with something in them: saved, once answered.
        let filled: Vec<String> = secrets
            .iter()
            .filter(|key| self.settings.plugin_page.fields.get(*key).is_some_and(|state| !state.input.text.is_empty()))
            .cloned()
            .collect();
        let arguments = with_values(&arguments, values);
        let arguments = if secret { crate::plugins::Arguments::secret(arguments) } else { arguments.into() };
        let Some(plugins) = &self.plugins else { return };
        let call = plugins.settings_tool(plugin, name, arguments);
        let page = &mut self.settings.plugin_page;
        page.waiting.push((call, filled));
        // A secret is sent once; it is not kept on the page.
        for key in secrets {
            if let Some(mut state) = page.fields.remove(&key) {
                state.input.text.zeroize();
            }
        }
        self.settings.message.clear();
    }

    /// A tool of a plugin's page answered: what is wrong goes by its
    /// fields, and the status line says what the answer says.
    pub(crate) fn settings_plugin_answered(&mut self, call: u64, result: Result<Value, String>) {
        let page = &mut self.settings.plugin_page;
        let Some(place) = page.waiting.iter().position(|(waiting, _)| *waiting == call) else { return };
        let (_, filled) = page.waiting.remove(place);
        let answered = match result {
            Ok(answer) => {
                let (errors, status) = read_answer(&answer);
                // A secret the plugin took without complaint is saved now.
                page.saved.extend(filled.into_iter().filter(|key| !errors.contains_key(key)));
                page.errors = errors;
                status
            }
            Err(error) => Some((error, false)),
        };
        if let Some(answered) = answered {
            let own = self.settings_plugin_page().and_then(|(_, block)| page_status(block));
            self.settings.plugin_page.status = Some((answered, own));
        }
        self.invalidate_settings_client();
        self.schedule_render();
    }

    /// Whether a field of the page has the keyboard.
    pub(super) fn settings_plugin_typing(&self) -> bool {
        self.settings.plugin_page.typing.is_some() && self.settings_plugin_page().is_some()
    }

    /// Keys for the page: a field's, or an open choice's. Returns whether
    /// the page took the key.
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
                // On to the next control, as Tab goes anywhere in Settings.
                self.settings.plugin_page.typing = None;
                return false;
            }
            keysyms::KEY_Return => {
                // The field's own submit, else the page's main button.
                let action =
                    field.submit.as_ref().filter(|submit| submit.enabled).and_then(|submit| submit.action.clone());
                let main = self.settings_frame().plugin.and_then(|frame| {
                    frame.controls.into_iter().find_map(|(_, control)| match control {
                        Control::Act(action, true) => Some(action),
                        _ => None,
                    })
                });
                if let Some(action) = action.or(main) {
                    self.settings.plugin_page.typing = None;
                    self.settings_plugin_act(action);
                }
            }
            _ => {
                let page = &mut self.settings.plugin_page;
                let state = page.fields.entry(key.clone()).or_insert_with(|| FieldState::starting(&field));
                state.input.hidden = field.secret && !state.reveal;
                let typed = state.input.key(&mut self.settings.compose, sym, mods);
                if typed.changed {
                    page.errors.remove(&key);
                }
                self.field_clipboard(typed.clipboard, crate::launcher::Paste::Settings(self.settings.editor_epoch));
            }
        }
        self.schedule_render();
        true
    }

    /// Pasted text for the field that has the keyboard, as one line.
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
        let page = &mut self.settings.plugin_page;
        let state = page.fields.entry(key.clone()).or_insert_with(|| FieldState::starting(&field));
        state.input.hidden = field.secret && !state.reveal;
        if state.input.paste(text) {
            page.errors.remove(&key);
        }
        true
    }

    /// Where a field's text starts and how wide it is drawn.
    fn settings_plugin_text_rect(input: Rect, secret: bool) -> Rect {
        Rect::new(input.x + 10., input.y, input.w - if secret { 82. } else { 20. }, input.h)
    }

    /// Places the caret where a field was pressed; `extend` selects.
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
        let page = &mut self.settings.plugin_page;
        let state = page.fields.entry(key).or_insert_with(|| FieldState::starting(&field));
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

    /// What is selected in the field that has the keyboard, for a middle
    /// click elsewhere.
    pub(super) fn settings_plugin_selected_text(&self) -> Option<String> {
        let page = &self.settings.plugin_page;
        page.fields.get(page.typing.as_ref()?)?.input.selected_text()
    }

    /// A press elsewhere takes the keyboard from the page's field and
    /// closes an open choice.
    pub(super) fn settings_plugin_release(&mut self, hit: Hit) {
        if !matches!(hit, Hit::Plugin(_)) {
            self.settings.plugin_page.typing = None;
            self.settings.plugin_page.menu = None;
        }
    }

    /// Tab reached one of the page's controls: a field takes the keys.
    pub(super) fn settings_plugin_tab_into(&mut self, index: usize) {
        self.settings.plugin_page.typing = match self.settings_plugin_control(index) {
            Some(Control::Field(key)) => Some(key),
            _ => None,
        };
    }

    /// Whether the control a hit is shows the text cursor.
    pub(super) fn settings_plugin_text_hit(&self, frame: &Frame, index: usize) -> bool {
        frame
            .plugin
            .as_ref()
            .and_then(|plugin| plugin.controls.get(index))
            .is_some_and(|(_, control)| matches!(control, Control::Field(_)))
    }

    /// Draws the page: its cards, fields, rows, buttons and notes, and an
    /// open choice's options over them.
    pub(super) fn settings_draw_plugin_page(&self, painter: &mut Painter<'_>, frame: &PluginFrame, pointer: Point) {
        let theme = &self.theme;
        let page = &self.settings.plugin_page;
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
                    let wrong = page.errors.get(&field.key);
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
                    let state = page.fields.get(&field.key);
                    let reveal = !field.secret || state.is_some_and(|state| state.reveal);
                    let text = Self::settings_plugin_text_rect(*input, field.secret);
                    let starting = crate::text_input::TextInput::new(field.initial());
                    let typed = state.map_or(&starting, |state| &state.input);
                    if typed.text.is_empty() && !typing {
                        // A saved secret says so, rather than its placeholder.
                        let saved = reads_saved(field, &page.saved);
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
                        let control = button.action.clone().map(|action| Control::Act(action, button.primary));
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
                        let control = switch.action.clone().map(|action| Control::Act(action, false));
                        let live = control.as_ref().is_some_and(&usable);
                        crate::panel::draw_switch(painter, *place, switch.checked, switch.pending, live);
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
                        let control = button.action.clone().map(|action| Control::Act(action, button.primary));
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
        let shape: Vec<(&str, usize)> = made.iter().map(|(title, items)| (title.as_str(), items.len())).collect();
        // The month is not a page's: the group keeps its field only, and the
        // card after the rule is left out.
        assert_eq!(shape, [("", 2), ("Account", 1), ("", 1)]);
        let ids: Vec<&str> = fields(&block).iter().map(|field| field.key.as_str()).collect();
        assert_eq!(ids, ["host", "key"]);
    }

    #[test]
    fn a_tool_gets_every_field_by_its_id() {
        let arguments = with_values(
            &serde_json::json!({"mode": "test", "host": "old"}),
            vec![("host".into(), "10.0.0.2".into()), ("key".into(), "s3cret".into())],
        );
        assert_eq!(arguments, serde_json::json!({"mode": "test", "host": "10.0.0.2", "key": "s3cret"}));
        // Arguments that are not an object are replaced by the values.
        assert_eq!(with_values(&Value::Null, vec![("a".into(), "b".into())]), serde_json::json!({"a": "b"}));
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
                {"type":"field","id":"name","label":"Name","saved":true}]}]}"#,
        );
        let found = fields(&block);
        let none = std::collections::HashSet::new();
        assert!(reads_saved(found[0], &none));
        assert!(!reads_saved(found[1], &none));
        // Once this page saved it, it reads as saved too.
        assert!(reads_saved(found[1], &["other".to_string()].into_iter().collect()));
        // Only secrets keep their value to themselves.
        assert!(!reads_saved(found[2], &none));
        // The saved value itself never comes to the page.
        assert_eq!(found[0].initial(), "");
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
