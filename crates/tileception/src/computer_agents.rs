//! The agents that may use the screen, in the bar: a chip that stops the only
//! one, or opens a popover with a Stop button for each. The popover is a
//! block in the plugin format, drawn and handled by the same code as a plugin
//! chip's (`panel/popover.rs`); its tools come back here.

use serde_json::{Value, json};

use crate::{
    Tileception,
    computer::{ComputerCommand, Shown},
    panel::{
        BlockKey, Builtin,
        block::{Block, Button, Item, Row, View},
    },
    plugins::ActionKind,
};

const STOP: &str = "stop";
const STOP_ALL: &str = "stop-all";

fn tool(name: &str, arguments: Value) -> Option<ActionKind> {
    Some(ActionKind::Tool { name: name.into(), arguments })
}

/// What the chip says for the agents that may use the screen.
fn chip_label(agents: &[Shown<'_>]) -> Option<String> {
    match agents {
        [] => None,
        [Shown { name, .. }] => Some(format!("Stop {name}")),
        several => Some(format!("{} agents", several.len())),
    }
}

/// The popover: a row with a Stop button per agent, and one for all.
fn block(agents: &[Shown<'_>]) -> Option<Block> {
    if agents.is_empty() {
        return None;
    }
    let rows = agents.iter().map(|Shown { agent, name, session }| {
        Item::Row(Row {
            key: agent.as_str().into(),
            title: (*name).into(),
            // Before the rest, which may not fit: two can have the same name.
            detail: if session.is_empty() {
                "Allowed until you log out".into()
            } else {
                format!("Session {session}, allowed until it quits")
            },
            enabled: true,
            buttons: vec![Button {
                title: "Stop".into(),
                enabled: true,
                action: tool(STOP, json!({ "agent": agent.as_str() })),
                ..Button::default()
            }],
            ..Row::default()
        })
    });
    // In the header and not in a row of buttons, which would make it what
    // Enter does: an agent typing on the person's seat presses that too.
    let stop_all =
        Button { title: "Stop all".into(), enabled: true, action: tool(STOP_ALL, json!({})), ..Button::default() };
    Some(Block {
        title: "Using your computer".into(),
        buttons: vec![stop_all],
        views: vec![View { title: "Agents".into(), items: rows.collect() }],
        width: Some(320.0),
        ..Block::default()
    })
}

impl Tileception {
    fn computer_agents_key() -> BlockKey {
        BlockKey::builtin(Builtin::Agents)
    }

    pub(crate) fn computer_agents_open(&self) -> bool {
        self.popover_shows(&Self::computer_agents_key())
    }

    pub(crate) fn computer_chip_label(&self) -> Option<String> {
        chip_label(&self.computer_in_control())
    }

    /// Stops the only agent, or opens the list of them.
    pub(crate) fn computer_chip_clicked(&mut self) {
        let only = match self.computer_in_control()[..] {
            [Shown { agent, .. }] => Some(agent.clone()),
            _ => None,
        };
        match only {
            Some(agent) => self.computer_stop(&agent, "stopped by the person"),
            None => self.toggle_popover(Self::computer_agents_key()),
        }
    }

    pub(crate) fn computer_agents_block(&self) -> Option<Block> {
        block(&self.computer_in_control())
    }

    /// A button in the popover.
    pub(crate) fn computer_agents_tool(&mut self, name: &str, arguments: &Value) {
        match name {
            STOP => {
                let agents = self.computer_in_control();
                let agent = agents.iter().find(|shown| arguments["agent"] == shown.agent.as_str());
                if let Some(agent) = agent.map(|shown| shown.agent.clone()) {
                    self.computer_stop(&agent, "stopped by the person");
                }
            }
            STOP_ALL => {
                let _ = self.computer(ComputerCommand::StopAll);
            }
            _ => tracing::warn!("the agents' card has no tool {name}"),
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test assertions should fail immediately on unexpected errors")]
mod tests {
    use super::*;
    use crate::computer::AgentId;

    fn shown<'a>(agent: &'a AgentId, name: &'a str) -> Shown<'a> {
        Shown { agent, name, session: agent.as_str().get(..4).unwrap_or_default() }
    }

    #[test]
    fn the_chip_names_the_only_agent_and_counts_several() {
        let (first, second) = (AgentId::default(), AgentId::new("0123456789abcdef").unwrap());
        assert_eq!(chip_label(&[]), None);
        assert_eq!(chip_label(&[shown(&second, "Wizard")]).unwrap(), "Stop Wizard");
        assert_eq!(chip_label(&[shown(&first, "Command line"), shown(&second, "Wizard")]).unwrap(), "2 agents");
    }

    #[test]
    fn the_list_has_a_stop_button_for_each_and_one_for_all() {
        let (first, second) = (AgentId::default(), AgentId::new("0123456789abcdef").unwrap());
        assert_eq!(block(&[]), None);
        let block = block(&[shown(&first, "Command line"), shown(&second, "Wizard")]).unwrap();
        let Item::Row(row) = &block.views[0].items[1] else { panic!("not a row") };
        assert_eq!((row.title.as_str(), row.detail.as_str()), ("Wizard", "Session 0123, allowed until it quits"));
        assert_eq!(row.buttons[0].action, tool(STOP, json!({ "agent": "0123456789abcdef" })));
        assert_eq!(block.buttons[0].action, tool(STOP_ALL, json!({})));
        // Enter stops nobody by itself.
        assert!(!block.buttons[0].primary && block.views[0].items.len() == 2);
    }
}
