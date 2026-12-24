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

impl Item {
    /// A row's `id`; empty for one without, and for anything else.
    pub(crate) fn row_key(&self) -> String {
        if let Self::Row(row) = self { row.key.clone() } else { String::new() }
    }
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
    /// Help text below the field label in Settings.
    pub detail: String,
    /// In the empty field.
    pub placeholder: String,
    /// Initial text, such as the current setting. Secret fields always start empty.
    pub value: String,
    /// Shown as dots, with Show and Hide beside it.
    pub secret: bool,
    /// Whether the plugin has a saved secret. An empty field shows Saved in place of the
    /// placeholder. Submitting an empty field keeps the saved value. When omitted, a secret the
    /// plugin accepted from the page counts as saved; `false` means it was not kept.
    pub saved: Option<bool>,
    /// Options for a Settings choice field. Its `value` matches one of these options.
    pub options: Vec<FieldOption>,
    /// Submit action for the adjacent button or Enter, such as Join. Settings pages ignore this
    /// action and submit field values through Apply changes.
    pub submit: Option<FooterAction>,
    /// The button before the submit button and Escape, such as Cancel.
    pub cancel: Option<FooterAction>,
}

impl Field {
    /// Returns the initial text, or an empty string for a secret field.
    pub fn initial(&self) -> &str {
        if self.secret { "" } else { &self.value }
    }
}

/// Choice option with a display title and submitted value.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FieldOption {
    pub title: String,
    /// Submitted value. Defaults to the title.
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

/// A titled group of items, such as a room; clicking the heading folds its
/// items. In Settings, only a group that starts folded can be folded.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Group {
    pub title: String,
    /// At the heading's right, such as the room's temperature.
    pub detail: Option<String>,
    /// Whether the group starts folded, such as for seldom-needed help. Manual
    /// folding persists until this field changes.
    pub folded: bool,
    pub items: Vec<Item>,
    /// Show this many rows at a time; the wheel and the keyboard scroll
    /// through the rest, and a thin bar says where they are.
    pub visible: Option<usize>,
}

/// Manual fold state for a group, paired with the plugin's initial state at
/// that time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fold {
    pub folded: bool,
    pub started: bool,
}

impl Group {
    /// Returns whether the group's items are hidden, accounting for any manual
    /// override in `by_hand`.
    pub fn is_folded(&self, by_hand: Option<Fold>) -> bool {
        by_hand.filter(|fold| fold.started == self.folded).map_or(self.folded, |fold| fold.folded)
    }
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
        level_label(value, &self.unit, &self.steps)
    }
}

/// Formats a value with its unit or the matching step label.
fn level_label(value: u32, unit: &str, steps: &[String]) -> String {
    if steps.is_empty() {
        return format!("{value}{unit}");
    }
    let index = (value.min(100) as usize * steps.len() / 100).min(steps.len() - 1);
    steps[index].clone()
}

/// On-screen display card at the bottom of the screen. Plugins send
/// `notifications/tileception/osd`. Volume, microphone and brightness cards use the same format.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Osd {
    pub title: String,
    pub icon: Option<String>,
    /// Level from 0 to 100. The bar sits below the title and the label sits to its right.
    pub value: Option<u32>,
    /// After the number, such as `%`.
    pub unit: String,
    /// Step labels in place of the number, as on a panel level.
    pub steps: Vec<String>,
    /// Override for the label to the right of the title, such as Muted.
    pub label: Option<String>,
    /// Short message below the title when there is no value, or on its own.
    pub text: Option<String>,
    /// Mutes the icon and bar to show the level is off.
    pub dim: bool,
    /// Colours the icon and label as a warning when there is a problem or the level exceeds its
    /// safe range.
    pub alert: bool,
    /// Extends the scale past 100 for boosted volume. Plugin levels always end at 100.
    #[serde(skip)]
    pub max: Option<u32>,
}

/// Character limit for each on-screen display title, label and message.
const OSD_TEXT: usize = 64;

impl Osd {
    /// Parses a plugin card, caps its level at 100 and truncates text to fit.
    pub fn from_plugin(params: serde_json::Value) -> Result<Self, String> {
        let mut osd: Osd = serde_json::from_value(params).map_err(|error| error.to_string())?;
        if osd.title.trim().is_empty() && osd.text.as_deref().is_none_or(|text| text.trim().is_empty()) {
            return Err("an on-screen display needs a title or message".into());
        }
        osd.value = osd.value.map(|value| value.min(100));
        osd.max = None;
        for text in [Some(&mut osd.title), osd.label.as_mut(), osd.text.as_mut()].into_iter().flatten() {
            *text = shortened(text.trim(), OSD_TEXT);
        }
        Ok(osd)
    }

    /// Returns the override label or the formatted value to show beside the title.
    pub fn value_label(&self) -> Option<String> {
        self.label.clone().or_else(|| self.value.map(|value| level_label(value, &self.unit, &self.steps)))
    }
}

/// Truncates `text` after `most` characters and appends an ellipsis if truncated.
fn shortened(text: &str, most: usize) -> String {
    match text.char_indices().nth(most) {
        Some((end, _)) => format!("{}\u{2026}", text[..end].trim_end()),
        None => text.to_string(),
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
    /// Image in place of the icon, such as cover art or an avatar. Accepts an absolute path or a
    /// `data:image/...;base64,` URI and applies the dashboard image limits.
    pub image: Option<String>,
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
        shortened(label.trim(), LOCK_LABEL)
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
    fn a_hand_fold_holds_until_the_plugin_folds() {
        let help = |folded| Group { folded, ..Group::default() };
        assert!(help(true).is_folded(None) && !help(false).is_folded(None));
        // Manually unfolded after starting folded.
        let unfolded = Fold { folded: false, started: true };
        assert!(!help(true).is_folded(Some(unfolded)));
        assert!(!help(false).is_folded(Some(unfolded)));
        // Manually folded after starting unfolded, then the plugin folds and
        // unfolds it again.
        let folded = Fold { folded: true, started: false };
        assert!(help(false).is_folded(Some(folded)));
        assert!(help(true).is_folded(Some(folded)));
        assert!(!help(false).is_folded(Some(unfolded)));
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
    fn reads_a_plugin_osd() {
        let osd = Osd::from_plugin(serde_json::json!({
            "title": "Desk lamp", "icon": "glyph:bulb", "value": 140, "unit": "%", "max": 200
        }))
        .unwrap();
        // Cap plugin levels at 100 regardless of the supplied maximum.
        assert_eq!(osd.value, Some(100));
        assert_eq!(osd.max, None);
        assert_eq!(osd.value_label().as_deref(), Some("100%"));

        let warmth = Osd::from_plugin(serde_json::json!({
            "title": "Warmth", "value": 10, "steps": ["Warm", "Neutral", "Cool"]
        }))
        .unwrap();
        assert_eq!(warmth.value_label().as_deref(), Some("Warm"));

        let text = Osd::from_plugin(serde_json::json!({ "text": "Scene: Evening", "label": "x" })).unwrap();
        assert_eq!(text.value, None);
        assert_eq!(text.value_label().as_deref(), Some("x"));

        let long = Osd::from_plugin(serde_json::json!({ "title": "a".repeat(200) })).unwrap();
        assert_eq!(long.title.chars().count(), OSD_TEXT + 1);

        assert!(Osd::from_plugin(serde_json::json!({ "title": " ", "text": "" })).is_err());
        assert!(Osd::from_plugin(serde_json::json!({ "title": "Lamp", "value": -3 })).is_err());
        assert!(Osd::from_plugin(serde_json::json!("Lamp")).is_err());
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
