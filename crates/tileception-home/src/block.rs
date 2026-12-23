//! What the plugin tells Tileception to show: the parts of its block format
//! (`docs/plugins.md`) this plugin uses. They only describe; Tileception lays
//! them out and draws them.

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
    /// Beside the title while folded.
    pub summary: String,
    /// Beside the title while unfolded; the folded summary when missing.
    pub summary_open: Option<String>,
    /// How many things are on. The block starts folded while this is 0 and
    /// unfolds when it changes; folding by hand holds until it does.
    pub active: u32,
    /// Instead of items: setup needed, or why there is nothing to show.
    pub notice: Option<Notice>,
    /// Ways to list the items, such as by room and all at once; a switch
    /// in the header chooses between several.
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

/// A line of text to type in, such as a password, edited as every field of
/// Tileception is. Tileception keeps the text and sends it by its `id`.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Field {
    /// `id`: the text is kept by it across updates.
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
    /// Shown as dots, with Show and Hide beside it.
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

/// A heading over its items, such as a room; clicking it folds them.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Group {
    pub title: String,
    /// At the heading's right, such as the room's temperature.
    pub detail: Option<String>,
    /// Starts folded, until it is unfolded by hand.
    pub folded: bool,
    pub items: Vec<Item>,
}

/// One thing: an icon, a name over a detail line, an optional switch, and
/// level bars that show while the row is selected.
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
    /// The detail is a problem, drawn in the danger colour.
    pub alert: bool,
    /// Whether it can be used now; a row that cannot is drawn faded.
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
    /// Thin and dashed, such as a target, instead of a solid reading.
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
    /// The block's main action, filled with the accent; Enter runs it in a
    /// popover before anything else is chosen.
    pub primary: bool,
    /// Something to think twice about, drawn in the warning colour.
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
    /// Muted and see-through, for something that does not answer.
    Faded,
    /// Something to look at soon, such as security updates.
    Warning,
}
