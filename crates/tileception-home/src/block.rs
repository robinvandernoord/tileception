//! Block types for this plugin. See `docs/plugins.md` for the format.
//! Tileception uses these types to lay out and draw blocks.

use serde::Serialize;
use serde_json::Value;

/// The resources Tileception reads.
pub const PANEL: &str = "tileception://panel";
pub const BAR: &str = "tileception://bar";
pub const LOCK: &str = "tileception://lock";
pub const SETTINGS: &str = "tileception://settings";
pub const DOCTOR: &str = "tileception://doctor";

/// Action to run on click.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ActionKind {
    /// Calls one of this plugin's tools.
    Tool { name: String, arguments: Value },
    /// Opens a Settings page by title.
    Settings { page: String },
    /// Opens a web page.
    Open { target: String },
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Block {
    pub title: String,
    pub icon: Option<String>,
    /// Beside the title while folded.
    pub summary: String,
    /// Summary beside the expanded title. Defaults to the folded summary.
    pub summary_open: Option<String>,
    /// Number of active items. The block starts folded at 0 and unfolds when
    /// the count changes. Manual folding lasts until the count changes.
    pub active: u32,
    /// Instead of items: setup needed, or why there is nothing to show.
    pub notice: Option<Notice>,
    /// Item views, such as by room or all at once. The header has a switch
    /// when there are multiple views.
    pub views: Vec<View>,
    pub footer: Option<Footer>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Notice {
    pub text: String,
    /// Action to run when the block is clicked.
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
    /// In the danger colour.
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

/// A text field, such as a password field, with Tileception's standard
/// editing controls. Tileception keeps the text and submits it by `id`.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Field {
    /// `id`: identifies the field when retaining text across updates.
    #[serde(rename = "id")]
    pub key: String,
    /// Above the field.
    pub label: String,
    /// Help text below the field label in Settings.
    pub detail: String,
    /// In the empty field.
    pub placeholder: String,
    /// Initial text, such as the current setting. Secret fields always start empty.
    pub value: String,
    /// Masks the text with dots and adds Show and Hide controls.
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

/// A group of items, such as a room. Clicking its heading folds the group.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Group {
    pub title: String,
    /// Text to the right of the heading, such as the room temperature.
    pub detail: Option<String>,
    /// Starts folded and stays folded until the user opens it.
    pub folded: bool,
    pub items: Vec<Item>,
}

/// An item row with an icon, a name above its details, and an optional
/// switch. Level bars appear while the row is selected.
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
    /// Draws the detail in the danger colour to indicate a problem.
    pub alert: bool,
    /// Unavailable rows appear faded.
    pub enabled: bool,
    pub switch: Option<Switch>,
    pub levels: Vec<Level>,
    /// A small trend line at the right, for a row without a switch, such as
    /// a sensor's last hours.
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
    /// A change is awaiting confirmation.
    pub pending: bool,
    pub action: Option<ActionKind>,
}

/// A draggable bar from 0 to 100.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Level {
    pub title: String,
    pub value: u32,
    pub look: LevelLook,
    /// After the number, such as `%`.
    pub unit: String,
    /// Words instead of the number, spread evenly over the range, such as
    /// Warm, Neutral and Cool.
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
    /// Whether it is on: the stepper's value and chosen options stand out.
    pub lit: bool,
    pub enabled: bool,
    /// Clicking the title, such as showing the next thermostat.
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
    /// Draws a thin, dashed line for values such as a target.
    pub dashed: bool,
    /// A second reading, such as humidity alongside temperature. Uses a
    /// second colour and its own scale.
    pub secondary: bool,
    /// Points as (seconds ago, value). Each value holds until the next point.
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
    /// The block's main action, filled with the accent; Enter runs it in a
    /// popover before anything else is chosen.
    pub primary: bool,
    /// Draws the action in the warning colour.
    pub warning: bool,
    pub action: Option<ActionKind>,
}

/// What a plugin shows in the bar, read from its `tileception://bar`
/// resource: chips that come and go, such as one while lights are on.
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
    /// Muted and translucent for an unresponsive device.
    Faded,
    /// Items that need attention soon, such as security updates.
    Warning,
}
