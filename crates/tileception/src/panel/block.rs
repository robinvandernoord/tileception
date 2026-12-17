//! The panel block format: what a plugin says it shows in the notification
//! panel, read from its `tileception://panel` resource. Plugins only
//! describe; Tileception lays the block out and draws it in its own style.
//!
//! A block has a header (icon, title and a summary), an `active` count that
//! unfolds it when something turns on, and either a notice or one or more
//! views of items: folding groups, rows with a switch and level bars, and
//! cards with a stepper, choices and a trend line. Actions are the
//! launcher's action types; a level's action gets the chosen `value` added
//! to its arguments.
//!
//! The bar's chips ([`Bar`]) use the same icons, tints and actions, and the
//! cards under the launcher ([`Launcher`]) are the block's cards.

use serde::{Deserialize, Serialize};

use crate::plugins::ActionKind;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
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
    /// Beside the title, such as a refresh button: its icon, or its title
    /// when it has none.
    pub buttons: Vec<Button>,
    /// At the header's right, after the buttons, such as Wi-Fi on or off.
    pub switch: Option<Switch>,
    /// A popover's width; 360 when not given.
    pub width: Option<f64>,
    /// A popover's room between its edge and its items; 14 when not given.
    pub inset: Option<f64>,
    /// A popover's least height, such as to stay as tall while a list is
    /// replaced by a prompt.
    pub min_height: Option<f64>,
    /// A line under a popover's header, which then is a list's heading:
    /// a smaller title, the switch beside it.
    pub rule: bool,
    /// Ways to list the items, such as by room and all at once; a switch
    /// in the header chooses between several.
    pub views: Vec<View>,
    pub footer: Option<Footer>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Notice {
    pub text: String,
    /// What clicking the block does.
    pub action: Option<ActionKind>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct View {
    pub title: String,
    pub items: Vec<Item>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Item {
    Group(Group),
    Row(Row),
    Card(Box<Card>),
    Banner(Banner),
    Month(Box<Month>),
    Field(Field),
    /// A line across, between parts.
    Rule,
    /// Room between parts.
    Space(Space),
    Text(Text),
    Progress(Meter),
    /// Buttons side by side, sharing the width.
    Buttons(Buttons),
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Space {
    pub height: f64,
}

/// A line of text: a `note` (small), a `message` (centred, where a list
/// would be) or a `caption` (small and centred, under buttons).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Text {
    pub text: String,
    /// In the danger colour.
    pub alert: bool,
    pub look: TextLook,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextLook {
    #[default]
    Note,
    Message,
    Caption,
}

/// Something going on: a bold title, a detail and a bar from 0 to 100.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Meter {
    pub title: String,
    pub detail: String,
    pub value: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Buttons {
    pub buttons: Vec<FooterAction>,
}

/// A line of text to type in, such as a password, edited as every field of
/// Tileception is. Tileception keeps the text; `submit`, run by Enter or the
/// button, gets it as `text` in a tool's arguments.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Field {
    /// `id`: the text is kept by it across updates.
    #[serde(rename = "id")]
    pub key: String,
    /// Above the field.
    pub label: String,
    /// Under the label, on a Settings page: what the field is for.
    pub detail: String,
    /// In the empty field.
    pub placeholder: String,
    /// The text it starts with, such as the current setting. A secret
    /// field always starts empty.
    pub value: String,
    /// Shown as dots, with Show and Hide beside it.
    pub secret: bool,
    /// For a secret: a value is saved, which the plugin keeps to itself.
    /// The empty field then reads as saved rather than as its placeholder,
    /// and sending it empty keeps the saved one.
    pub saved: bool,
    /// On a Settings page, a choice instead of text: the `value` is one of
    /// these options' values.
    pub options: Vec<FieldOption>,
    /// The button after it and Enter, such as Join. On a Settings page,
    /// choosing an option runs it too.
    pub submit: Option<FooterAction>,
    /// The button before the submit button and Escape, such as Cancel.
    pub cancel: Option<FooterAction>,
}

impl Field {
    /// The text the field starts with: never a secret's.
    pub fn initial(&self) -> &str {
        if self.secret { "" } else { &self.value }
    }
}

/// One option of a choice field: what it says and the value it sends.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FieldOption {
    pub title: String,
    /// Sent as the field's value; its title when not given.
    pub value: Option<String>,
}

impl FieldOption {
    pub fn value(&self) -> &str {
        self.value.as_deref().unwrap_or(&self.title)
    }
}

/// A large line over a small one, such as the time over the date.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Banner {
    pub title: String,
    pub detail: String,
}

/// A month of days, Monday first, with week numbers: six weeks from the
/// Monday on or before the 1st. Dates are `YYYY-MM-DD`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Month {
    /// `id`.
    #[serde(rename = "id")]
    pub key: String,
    pub year: i32,
    /// From 1 to 12.
    pub month: u32,
    /// Marked in the accent.
    pub today: Option<String>,
    /// Ringed, such as the day whose events show.
    pub selected: Option<String>,
    /// Days with a dot below them, such as days with events.
    pub marked: Vec<String>,
    /// The arrows, which the scroll wheel over the month also sends.
    pub previous: Option<ActionKind>,
    pub next: Option<ActionKind>,
    /// Clicking the month's name, such as going back to today.
    pub title_action: Option<ActionKind>,
    /// Clicking a day: a tool action gets `date` added to its arguments.
    pub day: Option<ActionKind>,
}

/// A heading over its items, such as a room; clicking it folds them.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Group {
    pub title: String,
    /// At the heading's right, such as the room's temperature.
    pub detail: Option<String>,
    pub items: Vec<Item>,
    /// Show this many rows at a time; the wheel and the keyboard scroll
    /// through the rest, and a thin bar says where they are.
    pub visible: Option<usize>,
}

/// One thing: an icon, a name over a detail line, an optional switch, and
/// level bars that show while the row is selected.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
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
    /// What clicking the row does, such as joining a network.
    pub action: Option<ActionKind>,
    /// At the right, such as Disconnect: its icon, or its title.
    pub buttons: Vec<Button>,
    /// A small `glyph:` icon at the right, such as a lock.
    pub mark: Option<String>,
    /// In a popover, a compact line instead: this word in an outlined tag
    /// in the tint, the detail after it and the value at the right.
    pub tag: Option<String>,
    /// In a popover, a thin bar in the tint at the left instead of the
    /// icon, such as for events.
    pub stripe: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Switch {
    /// `on`.
    #[serde(rename = "on")]
    pub checked: bool,
    /// A change was sent and not yet confirmed.
    pub pending: bool,
    pub action: Option<ActionKind>,
}

/// A draggable bar from 0 to 100.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LevelLook {
    #[default]
    Plain,
    /// Warm to cool colours under the knob.
    Warmth,
}

impl Level {
    /// What the bar says for a value.
    pub fn label(&self, value: u32) -> String {
        if self.steps.is_empty() {
            return format!("{value}{}", self.unit);
        }
        let index = (value.min(100) as usize * self.steps.len() / 100).min(self.steps.len() - 1);
        self.steps[index].clone()
    }
}

/// A larger tile, such as a thermostat or a timer: a big reading, a title
/// and detail, buttons, a stepper, a switch, rows of choices, a trend line
/// and a progress bar.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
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
    /// Beside the title, before the stepper, such as pause and stop.
    pub buttons: Vec<Button>,
    pub stepper: Option<Stepper>,
    pub switch: Option<Switch>,
    pub choices: Vec<Choices>,
    pub trend: Option<Trend>,
    /// A thin bar along the bottom, such as how far a timer is.
    pub progress: Option<Progress>,
}

/// A button on a card: its icon, or its title when it has none.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Button {
    pub title: String,
    pub icon: Option<String>,
    /// The card's main button, filled with the accent.
    pub primary: bool,
    /// Something to think twice about, drawn in the warning colour.
    pub warning: bool,
    /// On a card, shown only while the pointer is over the card or the
    /// keyboard is on the button, so a list of cards stays calm.
    pub hover: bool,
    pub enabled: bool,
    pub action: Option<ActionKind>,
}

/// How far something is, from 0 to 100.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Progress {
    pub value: f64,
}

impl Progress {
    /// The share done, from 0 to 1.
    pub fn share(self) -> f64 {
        if self.value.is_finite() { (self.value / 100.0).clamp(0.0, 1.0) } else { 0.0 }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Stepper {
    pub value: String,
    pub minus: Option<ActionKind>,
    pub plus: Option<ActionKind>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Choices {
    pub title: String,
    pub options: Vec<Choice>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Choice {
    pub title: String,
    pub selected: bool,
    pub action: Option<ActionKind>,
}

/// Lines over the last `span` seconds, newest at the right.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Trend {
    pub span: f64,
    pub lines: Vec<Line>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Line {
    /// Thin and dashed, such as a target, instead of a solid reading.
    pub dashed: bool,
    /// A second kind of reading, such as humidity beside temperature: drawn
    /// in a second colour, on its own scale.
    pub secondary: bool,
    /// Points as (seconds ago, value); each value holds until the next.
    pub points: Vec<(f64, f64)>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Footer {
    pub text: String,
    /// Whether the dot before the text lights up.
    pub good: bool,
    pub actions: Vec<FooterAction>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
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
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Bar {
    pub chips: Vec<BarChip>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BarChip {
    pub label: String,
    pub icon: Option<String>,
    pub tint: Tint,
    /// Only the icon, without the pill and its label, like the network
    /// chip and the bell. The label then shows as the tooltip's title.
    pub icon_only: bool,
    /// A count over the icon's corner, like the bell's unread count; none
    /// at zero.
    pub badge: Option<u32>,
    /// Shown while the pointer is over the chip.
    pub tooltip: Option<Tooltip>,
    /// What clicking it does. Without one, clicking opens the popover, or
    /// else the panel with the plugin's block unfolded.
    pub action: Option<ActionKind>,
    /// A block in the panel's format that opens under the chip when it is
    /// clicked, laid out and drawn as a panel block is.
    pub popover: Option<Box<Block>>,
}

/// A chip's hover tooltip: a bold title over a line or two.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tooltip {
    pub title: String,
    pub text: String,
}

/// What a plugin shows under the launcher, read from its
/// `tileception://launcher` resource: cards that come and go, such as one
/// per running timer.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Launcher {
    pub cards: Vec<Card>,
}

/// The most cards one plugin shows under the launcher.
pub const LAUNCHER_CARDS: usize = 4;

/// What a plugin shows on Tileception's own lock screen, read from its
/// `tileception://lock` resource: readings such as the indoor temperature.
/// Nothing on the lock screen takes input, so readings have no actions.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Lock {
    pub readings: Vec<Reading>,
}

/// One reading on the lock screen: a `glyph:` icon, then the title and
/// the value, such as "Indoors 21°".
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Reading {
    pub title: String,
    pub value: String,
    pub icon: Option<String>,
}

impl Reading {
    /// What the lock screen says: the title and the value, cut short.
    pub fn label(&self) -> String {
        let label = format!("{} {}", self.title.trim(), self.value.trim());
        let label = label.trim();
        match label.char_indices().nth(LOCK_LABEL) {
            Some((end, _)) => format!("{}\u{2026}", label[..end].trim_end()),
            None => label.to_string(),
        }
    }
}

/// The most readings one plugin shows on the lock screen.
pub const LOCK_READINGS: usize = 2;
/// The most characters of a reading's label.
const LOCK_LABEL: usize = 32;

/// Colours from the theme for icons and badges.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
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

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test assertions")]
mod tests {
    use super::*;

    #[test]
    fn level_labels() {
        let plain = Level { unit: "%".into(), ..Level::default() };
        assert_eq!(plain.label(40), "40%");
        let warmth = Level { steps: vec!["Warm".into(), "Neutral".into(), "Cool".into()], ..Level::default() };
        assert_eq!(warmth.label(0), "Warm");
        assert_eq!(warmth.label(33), "Warm");
        assert_eq!(warmth.label(34), "Neutral");
        assert_eq!(warmth.label(66), "Neutral");
        assert_eq!(warmth.label(67), "Cool");
        assert_eq!(warmth.label(100), "Cool");
    }

    #[test]
    fn reads_a_small_block() {
        let block: Block = serde_json::from_str(
            r#"{"title":"Home","active":1,"views":[{"title":"Rooms","items":[
                {"type":"group","title":"Living","items":[
                    {"type":"row","id":"lamp","title":"Lamp","enabled":true,
                     "switch":{"on":true,"action":{"type":"tool","name":"toggle","arguments":{"device":"lamp"}}}}
                ]}
            ]}]}"#,
        )
        .unwrap();
        let Item::Group(group) = &block.views[0].items[0] else { panic!("a group") };
        let Item::Row(row) = &group.items[0] else { panic!("a row") };
        assert!(row.switch.as_ref().unwrap().checked);
        assert_eq!(block.active, 1);
    }

    #[test]
    fn reads_a_chip_with_a_popover() {
        let bar: Bar = serde_json::from_str(
            r#"{"chips":[
                {"label":"Odoo","icon":"glyph:bell","icon_only":true,"badge":2,
                 "tooltip":{"title":"Odoo","text":"1 mention"},
                 "popover":{"title":"Odoo","views":[{"title":"Unread","items":[
                    {"type":"card","id":"chat","title":"Rien","enabled":true}]}]}},
                {"label":"Lamp"}
            ]}"#,
        )
        .unwrap();
        let chip = &bar.chips[0];
        assert!(chip.icon_only);
        assert_eq!(chip.badge, Some(2));
        assert_eq!(chip.tooltip.as_ref().unwrap().text, "1 mention");
        let popover = chip.popover.as_ref().unwrap();
        assert!(matches!(&popover.views[0].items[0], Item::Card(card) if card.key == "chat"));
        // The older chips read as before.
        assert_eq!(bar.chips[1], BarChip { label: "Lamp".into(), ..BarChip::default() });
    }

    #[test]
    fn reads_launcher_cards() {
        let launcher: Launcher = serde_json::from_str(
            r#"{"cards":[{"id":"tea","title":"Tea","value":"2:41","enabled":true,
                "buttons":[{"title":"Pause","icon":"glyph:pause","primary":true,"enabled":true,
                            "action":{"type":"tool","name":"pause","arguments":{"timer":"tea"}}},
                           {"title":"Stop"}],
                "progress":{"value":35.5}}]}"#,
        )
        .unwrap();
        let card = &launcher.cards[0];
        assert_eq!(card.buttons.len(), 2);
        assert!(card.buttons[0].primary && card.buttons[0].enabled);
        assert!(!card.buttons[1].enabled && card.buttons[1].action.is_none());
        assert!((card.progress.unwrap().share() - 0.355).abs() < 1e-9);
        assert!((Progress { value: 250.0 }.share() - 1.0).abs() < 1e-9);
        assert!(Progress { value: f64::NAN }.share().abs() < 1e-9);
    }

    #[test]
    fn lock_readings_take_no_actions() {
        let lock: Lock = serde_json::from_str(
            r#"{"readings":[
                {"title":"Indoors","value":"21\u00b0","icon":"glyph:thermometer",
                 "action":{"type":"tool","name":"toggle"}},
                {"title":"A very long name for a reading that goes on","value":"and on"}
            ]}"#,
        )
        .unwrap();
        assert_eq!(lock.readings[0].label(), "Indoors 21\u{b0}");
        // An action is not part of a reading, so it is not even kept.
        let kept = serde_json::to_value(&lock.readings[0]).unwrap();
        assert!(kept.get("action").is_none(), "{kept}");
        let long = lock.readings[1].label();
        assert!(long.ends_with('\u{2026}') && long.chars().count() <= LOCK_LABEL + 1, "{long}");
        assert_eq!(Reading { value: "21\u{b0}".into(), ..Reading::default() }.label(), "21\u{b0}");
    }
}
