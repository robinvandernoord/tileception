//! Launcher rows, actions and prompts, as plugins send them.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// How long a plugin has to answer a request, unless a prompt step says
/// otherwise.
pub const TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Row {
    pub title: String,
    #[serde(default)]
    pub detail: String,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub actions: Vec<Action>,
    /// What Tab puts in the launcher's field.
    #[serde(default)]
    pub completion: Option<String>,
    /// What Ctrl+Enter does instead of the first action.
    #[serde(default)]
    pub alternate: Option<Box<Action>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Action {
    pub title: String,
    #[serde(flatten)]
    pub kind: ActionKind,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ActionKind {
    Copy {
        text: String,
        /// A password or code: offered with `x-kde-passwordManagerHint`,
        /// kept out of clipboard persistence and handoff.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sensitive: bool,
    },
    Open {
        target: String,
    },
    Run {
        command: String,
        #[serde(default)]
        args: Vec<String>,
    },
    Tool {
        name: String,
        #[serde(default = "empty_object")]
        arguments: Value,
    },
    /// Opens the user's terminal in a folder.
    Terminal {
        directory: String,
    },
    /// Opens a page of Tileception's Settings by its title, such as
    /// "Smart home".
    Settings {
        page: String,
    },
    /// Asks for input or waits in the launcher, in steps that call the
    /// plugin's tools. Launcher only.
    Prompt {
        prompt: Box<Prompt>,
    },
}

impl ActionKind {
    /// What a prompt's tool may ask the launcher to do afterwards: what a
    /// row may do, except calling tools or prompting again.
    pub fn after_prompt(&self) -> bool {
        !matches!(self, ActionKind::Tool { .. } | ActionKind::Prompt { .. })
    }
}

fn empty_object() -> Value {
    json!({})
}

/// Steps and fields a prompt may have at most.
pub const PROMPT_STEPS: usize = 8;
/// Few enough fields that a prompt with its text and an error fits on a
/// 768 pixel high screen.
pub const PROMPT_FIELDS: usize = 4;

/// A small dialog in the launcher for a plugin, such as unlocking a vault
/// with a passphrase or a security key. It opens on its first step.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "PromptShape")]
pub struct Prompt {
    pub title: String,
    #[serde(default)]
    pub detail: String,
    #[serde(default)]
    pub icon: Option<String>,
    pub steps: Vec<Step>,
}

/// A prompt as sent, before it is checked.
#[derive(Deserialize)]
struct PromptShape {
    title: String,
    #[serde(default)]
    detail: String,
    #[serde(default)]
    icon: Option<String>,
    steps: Vec<Step>,
}

impl TryFrom<PromptShape> for Prompt {
    type Error = String;

    fn try_from(shape: PromptShape) -> Result<Self, String> {
        let PromptShape { title, detail, icon, steps } = shape;
        if steps.is_empty() || steps.len() > PROMPT_STEPS {
            return Err(format!("a prompt needs 1 to {PROMPT_STEPS} steps"));
        }
        let mut ids = std::collections::BTreeSet::new();
        for step in &steps {
            if step.step_id.is_empty() || !ids.insert(step.step_id.as_str()) {
                return Err("prompt step ids must be nonempty and unique".into());
            }
            if step.tool.is_empty() || !step.arguments.is_object() {
                return Err(format!("prompt step {}: needs a tool and object arguments", step.step_id));
            }
            if let StepKind::Fields { fields, .. } = &step.kind {
                let mut names = std::collections::BTreeSet::new();
                if fields.is_empty() || fields.len() > PROMPT_FIELDS {
                    return Err(format!("prompt step {}: needs 1 to {PROMPT_FIELDS} fields", step.step_id));
                }
                if fields.iter().any(|field| field.name.is_empty() || !names.insert(field.name.as_str())) {
                    return Err(format!("prompt step {}: field names must be nonempty and unique", step.step_id));
                }
                if fields.iter().any(|field| field.secret && !field.value.is_empty()) {
                    return Err(format!("prompt step {}: secret fields cannot have a value", step.step_id));
                }
            }
        }
        for step in &steps {
            if let Some(alternate) = &step.alternate
                && !ids.contains(alternate.step.as_str())
            {
                return Err(format!("prompt step {}: no step {:?} to switch to", step.step_id, alternate.step));
            }
        }
        Ok(Prompt { title, detail, icon, steps })
    }
}

impl Prompt {
    pub fn step_index(&self, step_id: &str) -> Option<usize> {
        self.steps.iter().position(|step| step.step_id == step_id)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Step {
    #[serde(rename = "id")]
    pub step_id: String,
    /// Shown above the step's fields, or while waiting.
    #[serde(default)]
    pub text: String,
    /// A second way through, such as a passphrase instead of a key.
    #[serde(default)]
    pub alternate: Option<Alternate>,
    pub tool: String,
    #[serde(default = "empty_object")]
    pub arguments: Value,
    /// Seconds the tool may take.
    #[serde(default)]
    pub timeout: Option<f64>,
    #[serde(flatten)]
    pub kind: StepKind,
}

impl Step {
    /// How long the step's tool may take: its `timeout`, from 3 to 60
    /// seconds; else 30 for a wait and the usual 3 for fields.
    pub fn timeout(&self) -> Duration {
        let default = match self.kind {
            StepKind::Wait => Duration::from_secs(30),
            StepKind::Fields { .. } => TIMEOUT,
        };
        let seconds = self.timeout.unwrap_or(default.as_secs_f64());
        Duration::from_secs_f64(seconds.clamp(TIMEOUT.as_secs_f64(), 60.0))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StepKind {
    /// Calls its tool on entering and waits for the answer, such as a
    /// security key being touched.
    Wait,
    /// Fields to fill in; submitting calls the tool with their values.
    Fields {
        fields: Vec<PromptField>,
        /// The submit button's label.
        #[serde(default)]
        submit: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PromptField {
    pub name: String,
    #[serde(default)]
    pub label: String,
    /// Masked, wiped from memory once sent, and never logged.
    #[serde(default)]
    pub secret: bool,
    /// What the field holds when the step opens, such as a default or the
    /// current setting. Secret fields always start empty.
    #[serde(default)]
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Alternate {
    pub title: String,
    pub step: String,
}
