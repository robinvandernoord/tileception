//! The popover under the bar's updates chip: what is waiting by kind, the
//! housekeeping offers, and the buttons that install. It is a block in the
//! plugin format, drawn and handled by the same popover code as a plugin
//! chip's (`panel/popover.rs`); its tools come back here.

use tileception_updates::{self as backend, apt};

use super::{Page, Task};
use crate::{
    Tileception,
    panel::{
        BlockKey, Builtin,
        block::{Block, Button, Buttons, FooterAction, Item, Meter, Row, Text, TextLook, Tint, View},
    },
    plugins::ActionKind,
};

/// What the popover's controls do, by tool name.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Hit {
    Check,
    Install,
    Security,
    Review,
    Clean,
    Release,
    Restart,
}

impl Hit {
    const ALL: [Hit; 7] =
        [Hit::Check, Hit::Install, Hit::Security, Hit::Review, Hit::Clean, Hit::Release, Hit::Restart];

    fn name(self) -> &'static str {
        match self {
            Hit::Check => "check",
            Hit::Install => "install",
            Hit::Security => "security",
            Hit::Review => "review",
            Hit::Clean => "clean",
            Hit::Release => "release",
            Hit::Restart => "restart",
        }
    }

    fn action(self) -> Option<ActionKind> {
        Some(ActionKind::Tool { name: self.name().into(), arguments: serde_json::json!({}) })
    }
}

/// "openssl, curl, 2 more".
fn names(updates: &[&apt::Update]) -> String {
    let shown: Vec<&str> = updates.iter().take(2).map(|update| update.label()).collect();
    match updates.len().saturating_sub(shown.len()) {
        0 => shown.join(", "),
        more => format!("{}, {more} more", shown.join(", ")),
    }
}

fn footer_action(title: &str, hit: Hit, primary: bool, warning: bool) -> FooterAction {
    FooterAction { title: title.into(), enabled: true, primary, warning, action: hit.action() }
}

impl Tileception {
    fn updates_key() -> BlockKey {
        BlockKey::builtin(Builtin::Updates)
    }

    pub(crate) fn updates_popover_open(&self) -> bool {
        self.popover_shows(&Self::updates_key())
    }

    /// Returns when the open popover's "checked ... ago" label changes.
    pub(crate) fn updates_popover_due(&self, now: std::time::Instant) -> crate::redraw::Due {
        match self.updates.snapshot.checked {
            Some(checked) if self.updates_popover_open() => crate::ui::ago_due(checked, now),
            _ => crate::redraw::Due::Never,
        }
    }

    pub(crate) fn toggle_updates_popover(&mut self) {
        self.toggle_popover(Self::updates_key());
    }

    /// Zooms the card back into its chip. Returns whether it was open.
    pub(crate) fn close_updates_popover(&mut self) -> bool {
        self.close_popover_of(&Self::updates_key())
    }

    /// The card's tool, by name.
    pub(crate) fn updates_tool(&mut self, name: &str) {
        let Some(hit) = Hit::ALL.into_iter().find(|hit| hit.name() == name) else {
            tracing::warn!("the updates card has no tool {name}");
            return;
        };
        let result = match hit {
            Hit::Check => self.updates_start(Task::Refresh),
            Hit::Install => self.updates_install_reviewed(),
            Hit::Security => self.updates_install(true),
            Hit::Review => {
                self.close_updates_popover();
                self.open_updates(Page::Available);
                Ok(())
            }
            Hit::Clean => {
                self.close_updates_popover();
                self.open_updates(Page::Kernels);
                self.updates_queue_suggested();
                Ok(())
            }
            Hit::Release => {
                self.close_updates_popover();
                self.open_updates(Page::Release);
                Ok(())
            }
            Hit::Restart => {
                self.close_updates_popover();
                self.shell_power_menu();
                if let Some(menu) = self.power_menu.as_mut() {
                    let restart = crate::power::PowerAction::Restart;
                    menu.selected =
                        crate::power::PowerAction::ALL.iter().position(|action| *action == restart).unwrap_or(0);
                }
                Ok(())
            }
        };
        if let Err(error) = result {
            self.updates.outcome = Some(Err(error));
        }
    }

    /// The card as a block: a tag line per kind of update with its count,
    /// notes, the housekeeping offers, the buttons and the download size.
    pub(crate) fn updates_block(&self) -> Block {
        let updates = &self.updates;
        let pending = &updates.snapshot.updates;
        let totals = updates.snapshot.totals();
        let mut items = Vec::new();
        if updates.busy() {
            let (title, label, fraction) = updates.progress().unwrap_or(("", "", 0.0));
            items.push(Item::Progress(Meter { title: title.into(), detail: label.into(), value: fraction * 100.0 }));
        }
        let group = |label: &str, warning: bool, wanted: &dyn Fn(&apt::Update) -> bool| {
            let matching: Vec<&apt::Update> = pending.iter().filter(|update| wanted(update)).collect();
            (!matching.is_empty()).then(|| {
                Item::Row(Row {
                    key: label.to_lowercase(),
                    tag: Some(label.into()),
                    detail: names(&matching),
                    tint: if warning { Tint::Warning } else { Tint::Muted },
                    value: Some(matching.len().to_string()),
                    ..Row::default()
                })
            })
        };
        items.extend(group("Security", true, &|update| update.security));
        items.extend(group("Kernel", false, &|update| !update.security && update.kind == apt::Kind::Kernel));
        items.extend(group("Desktop", false, &|update| !update.security && update.kind == apt::Kind::Desktop));
        items.extend(group("Software", false, &|update| !update.security && update.kind == apt::Kind::System));
        items.extend(group("Apps", false, &|update| update.kind == apt::Kind::App));
        items.extend(group("Firmware", false, &|update| update.kind == apt::Kind::Firmware));
        let note = |text: &str, alert: bool| Item::Text(Text { text: text.into(), alert, look: TextLook::Note });
        if let Some(error) = &updates.snapshot.error {
            items.push(note(error, true));
        } else if pending.is_empty() && !updates.busy() {
            let text = if updates.scanned { "Everything is up to date." } else { "Looking for updates..." };
            items.push(note(text, false));
        }
        match updates.outcome() {
            Some(Err(reason)) => items.push(note(reason, true)),
            Some(Ok(message)) if pending.is_empty() => items.push(note(message, false)),
            _ => {}
        }
        let offer = |key: &str, title: String, detail: String, button: &str, hit: Hit| {
            Item::Row(Row {
                key: key.into(),
                title,
                detail,
                enabled: true,
                buttons: vec![Button {
                    title: button.into(),
                    enabled: true,
                    action: hit.action(),
                    ..Button::default()
                }],
                ..Row::default()
            })
        };
        let mut offers = Vec::new();
        if updates.snapshot.restart {
            let detail = "Required to finish installing earlier updates".into();
            offers.push(offer("restart", "Restart to finish".into(), detail, "Restart", Hit::Restart));
        }
        if let Some(summary) = updates.cleanup_summary() {
            let detail = "Keeps the running kernel and a fallback".into();
            offers.push(offer("clean", summary, detail, "Clean up", Hit::Clean));
        }
        if let Some(name) = updates.release() {
            let system = &updates.snapshot.system;
            let brand = system.pretty.split_whitespace().next().unwrap_or("Release");
            let detail = format!("You're on {}", system.pretty);
            offers.push(offer("release", format!("{brand} {name}"), detail, "Details", Hit::Release));
        }
        if !offers.is_empty() {
            items.push(Item::Rule);
            items.extend(offers);
        }
        items.push(Item::Rule);
        let buttons = if updates.busy() {
            vec![footer_action("Open Updates", Hit::Review, false, false)]
        } else if pending.is_empty() {
            vec![
                footer_action("Check now", Hit::Check, false, false),
                footer_action("Open Updates", Hit::Review, false, false),
            ]
        } else {
            let mut buttons = vec![
                footer_action("Review", Hit::Review, true, false),
                footer_action("Install all", Hit::Install, false, false),
            ];
            if totals.security > 0 && totals.security < totals.count {
                buttons.push(footer_action("Security only", Hit::Security, false, true));
            }
            buttons
        };
        items.push(Item::Buttons(Buttons { buttons }));
        if !updates.busy() && !pending.is_empty() && totals.bytes > 0 {
            let text = format!("{} download", backend::human_size(totals.bytes));
            items.push(Item::Text(Text { text, alert: false, look: TextLook::Caption }));
        }
        let title = match totals.count {
            0 => "Updates".to_string(),
            1 => "1 update".to_string(),
            count => format!("{count} updates"),
        };
        let refresh = (!updates.busy()).then(|| Button {
            title: "Check for updates".into(),
            icon: Some("glyph:restart".into()),
            enabled: true,
            action: Hit::Check.action(),
            ..Button::default()
        });
        Block {
            title,
            summary: updates.checked(),
            buttons: refresh.into_iter().collect(),
            views: vec![View { title: "Updates".into(), items }],
            width: Some(344.0),
            inset: Some(14.0),
            ..Block::default()
        }
    }
}
