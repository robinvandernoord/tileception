//! Subset of Tileception's block format (`docs/plugins.md`) used by this
//! plugin. These types describe UI content only; Tileception handles layout and
//! rendering.

use serde::Serialize;
use serde_json::Value;

/// The resources Tileception reads.
pub const PANEL: &str = "tileception://panel";
pub const BAR: &str = "tileception://bar";
pub const LOCK: &str = "tileception://lock";
pub const SETTINGS: &str = "tileception://settings";
pub const DOCTOR: &str = "tileception://doctor";

/// What a click does.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ActionKind {
    /// Calls one of this plugin's tools.
    Tool { name: String, arguments: Value },
    /// Opens a page of Settings by its title.
    Settings { page: String },
    /// Opens a web page.
    Open { target: String },
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Block {
    pub title: String,
    pub icon: Option<String>,
    /// Text shown beside the title while folded.
    pub summary: String,
    /// Text shown beside the title while unfolded; falls back to `summary` when
    /// omitted.
    pub summary_open: Option<String>,
    /// Number of items currently on. The block starts folded when 0 and unfolds
    /// when the count changes; manual folding persists until it changes.
    pub active: u32,
    /// Shown instead of items when setup is needed or there is nothing to
    /// display.
    pub notice: Option<Notice>,
    /// Views for listing items (such as by room or all at once); when multiple
    /// views exist, a switcher appears in the header.
    pub views: Vec<View>,
    pub footer: Option<Footer>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Notice {
    pub text: String,
    /// What clicking the block does.
    pub action: Option<ActionKind>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct View {
    pub title: String,
    pub items: Vec<Item>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Item {
    Group(Group),
    Row(Row),
    Card(Box<Card>),
    Field(Field),
    Text(Text),
    /// Buttons side by side, sharing the width.
    Buttons(Buttons),
}

/// A line of text: a `note` (small), a `message` (centred, where a list
/// would be) or a `caption` (small and centred, under buttons).
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Text {
    pub text: String,
    /// Draws the text in the danger colour.
    pub alert: bool,
    pub look: TextLook,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TextLook {
    #[default]
    Note,
    Message,
    Caption,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Buttons {
    pub buttons: Vec<FooterAction>,
}

/// A single-line text input (such as a password) using Tileception's standard
/// field editing. Tileception retains the text and submits it under `id`.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Field {
    /// `id`: preserves the field's text across updates.
    #[serde(rename = "id")]
    pub key: String,
    /// Label shown above the field.
    pub label: String,
    /// Help text below the field label in Settings.
    pub detail: String,
    /// Placeholder text shown when the field is empty.
    pub placeholder: String,
    /// Initial text, such as the current setting. Secret fields always start empty.
    pub value: String,
    /// Masks the input as dots, with Show and Hide beside the field.
    pub secret: bool,
    /// Whether the plugin has a saved secret. An empty field shows Saved in place of the
    /// placeholder. Submitting an empty field keeps the saved value.
    pub saved: bool,
    /// Options for a Settings choice field. Its `value` matches one of these options.
    pub options: Vec<FieldOption>,
}

/// Choice option with a display title and submitted value.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct FieldOption {
    pub title: String,
    /// Submitted value. Defaults to the title.
    pub value: Option<String>,
}

/// A group of items under a heading, such as a room; clicking the heading folds
/// the items.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Group {
    pub title: String,
    /// Detail text at the right of the heading, such as the room's temperature.
    pub detail: Option<String>,
    /// Starts folded until manually unfolded.
    pub folded: bool,
    pub items: Vec<Item>,
}

/// A single item row: an icon, a title over a detail line, an optional switch,
/// and level bars shown while the row is selected.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Row {
    /// `id`: unique within the block; keeps the selection across updates.
    #[serde(rename = "id")]
    pub key: String,
    pub title: String,
    pub detail: String,
    pub icon: Option<String>,
    pub tint: Tint,
    /// The title is drawn dimmer, as for something switched off.
    pub dim: bool,
    /// Marks the detail line as a problem, drawn in the danger colour.
    pub alert: bool,
    /// Whether the row can be used; disabled rows are drawn faded.
    pub enabled: bool,
    pub switch: Option<Switch>,
    pub levels: Vec<Level>,
    /// Small trend line on the right for rows without a switch, such as a
    /// sensor's recent hours.
    pub trend: Option<Trend>,
    /// A short reading at the right, such as a count, for a row without a
    /// switch or trend.
    pub value: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Switch {
    /// `on`.
    #[serde(rename = "on")]
    pub checked: bool,
    /// A change was sent and not yet confirmed.
    pub pending: bool,
    pub action: Option<ActionKind>,
}

/// A draggable bar from 0 to 100.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Level {
    pub title: String,
    pub value: u32,
    pub look: LevelLook,
    /// Unit suffix shown after the value, such as `%`.
    pub unit: String,
    /// Labels shown instead of numbers, spaced evenly across the range (such as
    /// Warm, Neutral and Cool).
    pub steps: Vec<String>,
    /// Sent while dragging and on release, with `value` in its arguments.
    pub action: Option<ActionKind>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LevelLook {
    #[default]
    Plain,
    /// Warm to cool colours under the knob.
    Warmth,
}

/// A larger tile, such as a thermostat or a timer: a big reading, a title
/// and detail, buttons, a stepper, a switch, rows of choices, a trend line
/// and a progress bar.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Card {
    /// `id`.
    #[serde(rename = "id")]
    pub key: String,
    pub title: String,
    pub detail: Option<String>,
    /// The big reading, such as the room temperature.
    pub value: String,
    pub icon: Option<String>,
    pub tint: Tint,
    /// Whether the item is on: highlights the stepper's value and selected
    /// options.
    pub lit: bool,
    pub enabled: bool,
    /// Action when clicking the title, such as showing the next thermostat.
    pub title_action: Option<ActionKind>,
    pub stepper: Option<Stepper>,
    pub switch: Option<Switch>,
    pub choices: Vec<Choices>,
    pub trend: Option<Trend>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Stepper {
    pub value: String,
    pub minus: Option<ActionKind>,
    pub plus: Option<ActionKind>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Choices {
    pub title: String,
    pub options: Vec<Choice>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Choice {
    pub title: String,
    pub selected: bool,
    pub action: Option<ActionKind>,
}

/// Lines over the last `span` seconds, newest at the right.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Trend {
    pub span: f64,
    pub lines: Vec<Line>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Line {
    /// Draws a thin dashed line (such as a target) instead of a solid line.
    pub dashed: bool,
    /// A second kind of reading, such as humidity beside temperature: drawn
    /// in a second colour, on its own scale.
    pub secondary: bool,
    /// Points as (seconds ago, value); each value holds until the next.
    pub points: Vec<(f64, f64)>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Footer {
    pub text: String,
    /// Whether the dot before the text lights up.
    pub good: bool,
    pub actions: Vec<FooterAction>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct FooterAction {
    pub title: String,
    pub enabled: bool,
    /// Primary action for the block, filled with the accent colour; in a
    /// popover, pressing Enter runs it when nothing else is selected.
    pub primary: bool,
    /// Marks an action that warrants caution, drawn in the warning colour.
    pub warning: bool,
    pub action: Option<ActionKind>,
}

/// Bar content read from a plugin's `tileception://bar` resource: transient
/// chips, such as one shown while lights are on.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Bar {
    pub chips: Vec<BarChip>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct BarChip {
    pub label: String,
    pub icon: Option<String>,
    pub tint: Tint,
}

/// What a plugin shows on Tileception's own lock screen, read from its
/// `tileception://lock` resource: readings such as the indoor temperature.
/// Nothing on the lock screen takes input, so readings have no actions.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Lock {
    pub readings: Vec<Reading>,
}

/// One reading on the lock screen: a `glyph:` icon, then the title and
/// the value, such as "Indoors 21°".
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Reading {
    pub title: String,
    pub value: String,
    pub icon: Option<String>,
}

/// Colours from the theme for icons and badges.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Tint {
    Accent,
    Cool,
    Warm,
    Danger,
    #[default]
    Muted,
    /// Muted and translucent, for an unresponsive item.
    Faded,
    /// Something that needs attention soon, such as security updates.
    Warning,
}
