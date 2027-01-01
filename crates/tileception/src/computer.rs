//! Computer use: what an agent sees and does, through `tileception msg
//! computer observe` and `computer act` (and the `computer-mcp` server that
//! offers them to agents, in `computer_mcp.rs`).
//!
//! `observe` answers with the windows, their titles and places, and a
//! picture of the screen scaled to fit `max`, as JSON. `act` runs a list of
//! actions in order and answers with an observation once they are done, so
//! an agent can do several things per turn and look once.
//!
//! After each action the screen is given time to settle: until no window
//! has drawn more than a caret's worth for [`QUIET`] and the layout is not
//! moving, and at most [`SETTLE_CAP`]. A blinking caret or a spinner does
//! not hold it up, and the reply says when the cap was reached instead. A
//! window that opens or closes stops the list, so the agent can look before
//! it acts on what is no longer there.
//!
//! Actions go through the agent's own seat (`computer_seat.rs`), using the
//! person's seat for Tileception panels, shortcuts and single-seat programs
//! once the person allows computer use.
//!
//! Every agent has its own [`Agent`] here: the person allows and stops each
//! by itself, and each has its own pointer position and focused window. They
//! share one seat, so they take turns: one `act` runs at a time, and the seat
//! changes hands when another agent's starts. `computer-mcp` registers its
//! process with an id and a name, over a connection that stays open as long
//! as it runs; an agent is forgotten when that closes. The name is what the
//! program calls itself, to tell agents apart. It is no proof of who it is.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    time::{Duration, Instant},
};

use base64::Engine as _;
use serde::Deserialize;
use serde_json::{Value, json};
use smithay::{
    reexports::calloop::{
        RegistrationToken, channel,
        timer::{TimeoutAction, Timer},
    },
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{Buffer, Logical, Point, Rectangle},
    wayland::compositor::{BufferAssignment, Damage, SurfaceAttributes, with_states},
};

use crate::{Tileception, computer_seat::Desk, inject::Inject};

/// How long nothing may change before the screen counts as settled.
const QUIET: Duration = Duration::from_millis(150);
/// The least time given to a program to start answering an action.
const FIRST_LOOK: Duration = Duration::from_millis(60);
/// Extra time for the key release timer to fire after the hold duration.
const HOLD_MARGIN: Duration = Duration::from_millis(50);
/// The most an action waits for the screen to settle.
const SETTLE_CAP: Duration = Duration::from_secs(3);
/// How often the screen is checked while waiting.
const POLL: Duration = Duration::from_millis(16);
/// Damage up to this many pixels is a caret blinking or a spinner turning.
const SMALL_CHANGE: i64 = 32 * 32;
/// The picture's size when the agent does not say: what agents are told to
/// expect, and about 1,300 image tokens.
const DEFAULT_MAX: (u32, u32) = (1280, 800);
/// The longest `wait` action.
const LONGEST_WAIT: u64 = 30_000;
/// How long a call waits for the person to allow computer use.
const CONSENT_WAIT: Duration = Duration::from_secs(120);
/// How long a refusal holds before an agent may ask again.
const REFUSED_FOR: Duration = Duration::from_secs(300);
/// How long `check` keeps the turn for what the agent does outside the
/// compositor, until its next `act`: longer than accessibility takes to answer
/// (a few calls of at most 1 s each), and short when nothing follows.
const RESERVED_FOR: Duration = Duration::from_secs(10);
/// The longest name shown for an agent, in characters.
const NAME_MAX: usize = 32;
/// How much of an agent's id is shown, unless another's starts the same.
const SESSION_MIN: usize = 4;
/// The most agents registered at once. Each keeps a connection to the command
/// socket open, which takes a limited number of them.
const AGENTS_MAX: usize = 32;
/// Told to a command with an id that is not registered (any more).
const UNKNOWN_AGENT: &str = "computer: no agent is registered with this id";
/// Told to an agent whose turn it is not.
const ANOTHER_ACTS: &str = "computer act: another agent is acting now; try again in a moment";
/// The name of whoever runs `tileception msg computer`.
const COMMAND_LINE: &str = "Command line";

/// The `[computer]` section of the config.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ComputerConfig {
    /// Make the agent's pointer and keyboard at login, not when an agent
    /// first acts: programs only take them if they start after they exist.
    pub seat: bool,
}

/// Which agent a command is from: the random id its process registered with,
/// or the default for `tileception msg computer` without one, which has no
/// lasting process.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct AgentId(String);

impl AgentId {
    pub(crate) fn new(text: &str) -> Result<AgentId, String> {
        let valid = (16..=64).contains(&text.len()) && text.bytes().all(|byte| byte.is_ascii_alphanumeric());
        valid
            .then(|| AgentId(text.into()))
            .ok_or_else(|| "computer: an agent's id is 16 to 64 letters and digits".into())
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

/// `tileception msg computer ...`.
#[derive(Debug, Clone, PartialEq)]
pub enum ComputerCommand {
    /// A new agent and what it calls itself. It lasts as long as the
    /// connection that sent this.
    Register(AgentId, String),
    /// What an agent asks for.
    Call(AgentId, Call),
    /// Stops every agent.
    StopAll,
    /// The person's answer to one agent, from its notification's buttons
    /// (not available as text, so an agent cannot give it itself).
    Consent(AgentId, bool),
}

/// What an agent can ask for.
#[derive(Debug, Clone, PartialEq)]
pub enum Call {
    Observe(Look),
    Act(Vec<Step>, Look),
    /// Whether an agent may act now, for what it does outside the
    /// compositor: asks the person like any other command, and fails while
    /// the screen is locked or another agent acts. Others then wait until
    /// this agent's next `act` is done, or for [`RESERVED_FOR`].
    Check,
    /// Stops the agent's own actions and gives its permission back.
    Stop,
}

/// Whether the person lets an agent use this session.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
enum Consent {
    #[default]
    Unasked,
    /// Asked; the notification has this id.
    Asking(u32),
    Allowed,
    /// Refused at this time: asked again after [`REFUSED_FOR`].
    Refused(Instant),
}

/// What an observation includes.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Look {
    /// The picture's largest size; it keeps the screen's proportions.
    pub max: (u32, u32),
    /// Only this part of the screen, in screen coordinates, for a closer look.
    pub region: Option<(f64, f64, f64, f64)>,
    /// Whether to include a picture at all.
    pub image: bool,
}

impl Default for Look {
    fn default() -> Self {
        Look { max: DEFAULT_MAX, region: None, image: true }
    }
}

/// An action with positions in logical screen pixels. Pointer actions can hold
/// `modifiers` such as `shift` or `ctrl`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Step {
    Click {
        #[serde(rename = "x")]
        x_pos: f64,
        #[serde(rename = "y")]
        y_pos: f64,
        #[serde(default)]
        button: Button,
        #[serde(default)]
        modifiers: Vec<String>,
    },
    DoubleClick {
        #[serde(rename = "x")]
        x_pos: f64,
        #[serde(rename = "y")]
        y_pos: f64,
        #[serde(default)]
        button: Button,
        #[serde(default)]
        modifiers: Vec<String>,
    },
    TripleClick {
        #[serde(rename = "x")]
        x_pos: f64,
        #[serde(rename = "y")]
        y_pos: f64,
        #[serde(default)]
        button: Button,
        #[serde(default)]
        modifiers: Vec<String>,
    },
    Move {
        #[serde(rename = "x")]
        x_pos: f64,
        #[serde(rename = "y")]
        y_pos: f64,
    },
    Drag {
        from: (f64, f64),
        #[serde(rename = "to")]
        target: (f64, f64),
        #[serde(default)]
        button: Button,
        #[serde(default)]
        modifiers: Vec<String>,
    },
    /// Holds a button and its modifiers until the matching `MouseUp` or the
    /// end of the action sequence.
    MouseDown {
        #[serde(rename = "x")]
        x_pos: f64,
        #[serde(rename = "y")]
        y_pos: f64,
        #[serde(default)]
        button: Button,
        #[serde(default)]
        modifiers: Vec<String>,
    },
    /// Releases the held button and its modifiers. Moves the pointer first if
    /// coordinates are provided.
    MouseUp {
        #[serde(default, rename = "x")]
        x_pos: Option<f64>,
        #[serde(default, rename = "y")]
        y_pos: Option<f64>,
        #[serde(default)]
        button: Button,
    },
    Scroll {
        #[serde(rename = "x")]
        x_pos: f64,
        #[serde(rename = "y")]
        y_pos: f64,
        notches: f64,
        /// Scroll horizontally. Positive values scroll right.
        #[serde(default)]
        horizontal: bool,
        #[serde(default)]
        modifiers: Vec<String>,
    },
    /// Text typed as keys.
    Type(String),
    /// A key or combination such as `Return` or `ctrl+s`.
    Key(String),
    /// Holds a key or combination for `ms` milliseconds, for example to repeat
    /// a key or keep a preview visible.
    HoldKey {
        key: String,
        #[serde(rename = "ms")]
        millis: u64,
    },
    /// Milliseconds to wait, for something that takes long to start.
    Wait(u64),
    /// Waits until a window whose title or app contains `window` (in any
    /// case) is open, at most `timeout` milliseconds.
    WaitFor {
        window: String,
        #[serde(default = "default_wait_for")]
        timeout: u64,
    },
    /// No input: waits for the screen to settle, watching this window too.
    /// For actions done another way, such as through accessibility.
    Settle(u64),
}

fn default_wait_for() -> u64 {
    10_000
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Button {
    #[default]
    Left,
    Right,
    Middle,
}

impl Button {
    fn name(self) -> &'static str {
        match self {
            Button::Left => "left",
            Button::Right => "right",
            Button::Middle => "middle",
        }
    }

    fn code(self) -> u32 {
        match self {
            Button::Left => crate::inject::BTN_LEFT,
            Button::Right => crate::inject::BTN_RIGHT,
            Button::Middle => crate::inject::BTN_MIDDLE,
        }
    }
}

/// The first word and what follows it.
fn first_word(text: &str) -> (&str, &str) {
    let text = text.trim();
    let (word, rest) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    (word, rest.trim())
}

/// `computer observe [JSON]` or `computer act JSON`, or those after `as ID`
/// for a registered agent.
pub fn parse(rest: &str) -> Result<ComputerCommand, String> {
    match first_word(rest) {
        ("register", json) => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Register {
                #[serde(rename = "id")]
                agent: String,
                name: String,
            }
            let register: Register =
                serde_json::from_str(json).map_err(|error| format!("computer register: {error}"))?;
            Ok(ComputerCommand::Register(AgentId::new(&register.agent)?, register.name))
        }
        ("as", rest) => {
            let (agent, call) = first_word(rest);
            Ok(ComputerCommand::Call(AgentId::new(agent)?, parse_call(call)?))
        }
        // The person's way to end all computer use.
        ("stop", "") => Ok(ComputerCommand::StopAll),
        _ => Ok(ComputerCommand::Call(AgentId::default(), parse_call(rest)?)),
    }
}

fn parse_call(text: &str) -> Result<Call, String> {
    let (verb, json) = first_word(text);
    match verb {
        "observe" => {
            let look = if json.is_empty() { Look::default() } else { look_from(json)? };
            Ok(Call::Observe(look))
        }
        "act" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Act {
                actions: Vec<Step>,
                #[serde(default)]
                look: Look,
            }
            let act: Act = serde_json::from_str(json).map_err(|error| format!("computer act: {error}"))?;
            if act.actions.is_empty() {
                return Err("computer act: no actions".into());
            }
            if let Some(millis) = act.actions.iter().map(Step::longest).find(|millis| *millis > LONGEST_WAIT) {
                return Err(format!("computer act: a wait of {millis} ms is longer than {LONGEST_WAIT} ms"));
            }
            let modifiers = act.actions.iter().flat_map(Step::modifiers);
            if let Some(unknown) = modifiers.into_iter().find(|name| crate::inject::modifier_key(name).is_none()) {
                return Err(format!("computer act: {unknown:?} is not a modifier: use shift, ctrl, alt or super"));
            }
            Ok(Call::Act(act.actions, act.look))
        }
        "check" if json.is_empty() => Ok(Call::Check),
        "stop" if json.is_empty() => Ok(Call::Stop),
        _ => Err("computer takes \"observe [JSON]\", \"act JSON\", \"check\" or \"stop\"".into()),
    }
}

/// An agent's name as it is shown: one line of plain text without markup or
/// characters that change how the text around it reads, and not too long.
fn shown_name(name: &str) -> String {
    let plain: String = name
        .chars()
        .filter(|letter| {
            // Marks that turn the direction of text, or take no room.
            let hidden = matches!(letter, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}');
            !hidden && !matches!(letter, '<' | '>' | '&')
        })
        .map(|letter| if letter.is_control() { ' ' } else { letter })
        .collect();
    let words = plain.split_whitespace().collect::<Vec<_>>().join(" ");
    match words.char_indices().nth(NAME_MAX) {
        Some((end, _)) => format!("{}\u{2026}", words[..end].trim_end()),
        None if words.is_empty() => "Unnamed agent".into(),
        None => words,
    }
}

fn look_from(json: &str) -> Result<Look, String> {
    let look: Look = serde_json::from_str(json).map_err(|error| format!("computer observe: {error}"))?;
    if look.max.0 < 64 || look.max.1 < 64 {
        return Err("computer observe: max must be at least 64x64".into());
    }
    Ok(look)
}

/// Builds events to press `modifiers` in order or release them in reverse.
fn hold(modifiers: &[String], pressed: bool) -> Vec<Inject> {
    let held = modifiers.iter().map(|key| Inject::HoldKey { key: key.clone(), pressed });
    if pressed { held.collect() } else { held.rev().collect() }
}

impl Step {
    /// Returns the input events for this step in order. `Wait` produces no
    /// events. For `MouseUp`, `Tileception::computer_next` releases the
    /// modifiers recorded for the matching `MouseDown`.
    fn inputs(&self) -> Vec<Inject> {
        // Move first so the target under the pointer receives the modifiers.
        let around = |modifiers: &[String], place: (f64, f64), middle: Vec<Inject>| {
            let mut inputs = vec![Inject::Pointer(place.0, place.1)];
            inputs.extend(hold(modifiers, true));
            inputs.extend(middle);
            inputs.extend(hold(modifiers, false));
            inputs
        };
        let clicks = |count, button: Button| vec![Inject::Click { position: None, button: button.code() }; count];
        let press = |button: Button, pressed| Inject::Button { button: button.code(), pressed };
        match self {
            Step::Click { x_pos, y_pos, button, modifiers } => around(modifiers, (*x_pos, *y_pos), clicks(1, *button)),
            Step::DoubleClick { x_pos, y_pos, button, modifiers } => {
                around(modifiers, (*x_pos, *y_pos), clicks(2, *button))
            }
            Step::TripleClick { x_pos, y_pos, button, modifiers } => {
                around(modifiers, (*x_pos, *y_pos), clicks(3, *button))
            }
            Step::Move { x_pos, y_pos } => vec![Inject::Pointer(*x_pos, *y_pos)],
            Step::Drag { from, target, button, modifiers } => {
                let mut middle = vec![press(*button, true)];
                // In steps, as a hand moves: programs start a drag past a threshold.
                for step in 1..=8 {
                    let along = f64::from(step) / 8.0;
                    middle.push(Inject::Pointer(
                        from.0 + (target.0 - from.0) * along,
                        from.1 + (target.1 - from.1) * along,
                    ));
                }
                middle.push(press(*button, false));
                around(modifiers, *from, middle)
            }
            Step::MouseDown { x_pos, y_pos, button, modifiers } => {
                let mut inputs = vec![Inject::Pointer(*x_pos, *y_pos)];
                inputs.extend(hold(modifiers, true));
                inputs.push(press(*button, true));
                inputs
            }
            Step::MouseUp { x_pos, y_pos, button } => {
                let moved = x_pos.zip(*y_pos).map(|(x_pos, y_pos)| Inject::Pointer(x_pos, y_pos));
                moved.into_iter().chain([press(*button, false)]).collect()
            }
            Step::Scroll { x_pos, y_pos, notches, horizontal, modifiers } => {
                around(modifiers, (*x_pos, *y_pos), vec![Inject::Scroll { notches: *notches, horizontal: *horizontal }])
            }
            Step::Type(text) => vec![Inject::Type(text.clone())],
            Step::Key(combo) => vec![Inject::Key { combo: combo.replace(' ', ""), hold: None }],
            Step::HoldKey { key, millis } => {
                // Parsing rejects durations above `LONGEST_WAIT`.
                let millis = u32::try_from(*millis).unwrap_or(u32::MAX);
                vec![Inject::Key { combo: key.replace(' ', ""), hold: Some(millis) }]
            }
            Step::Wait(_) | Step::WaitFor { .. } | Step::Settle(_) => Vec::new(),
        }
    }

    /// The longest this step may wait, in milliseconds.
    fn longest(&self) -> u64 {
        match self {
            Step::Wait(millis) | Step::WaitFor { timeout: millis, .. } | Step::HoldKey { millis, .. } => *millis,
            _ => 0,
        }
    }

    fn modifiers(&self) -> &[String] {
        match self {
            Step::Click { modifiers, .. }
            | Step::DoubleClick { modifiers, .. }
            | Step::TripleClick { modifiers, .. }
            | Step::Drag { modifiers, .. }
            | Step::MouseDown { modifiers, .. }
            | Step::Scroll { modifiers, .. } => modifiers,
            _ => &[],
        }
    }
}

/// An agent and what the person lets it do.
struct Agent {
    agent_id: AgentId,
    /// What it calls itself, made fit to show.
    name: String,
    /// The start of its id, which no other agent's has: tells two with the
    /// same name apart. Empty for the command line.
    session: String,
    consent: Consent,
    /// Calls waiting for the person's answer.
    waiting: Vec<(u64, Call)>,
    /// The connection that lasts as long as its process, as the request
    /// that opened it.
    connection: Option<u64>,
    /// Its pointer and focus while another agent has the seat.
    desk: Desk,
}

impl Agent {
    fn new(agent_id: AgentId, name: String, connection: Option<u64>) -> Agent {
        Agent {
            agent_id,
            name,
            session: String::new(),
            consent: Consent::default(),
            waiting: Vec::new(),
            connection,
            desk: Desk::default(),
        }
    }
}

/// An agent as the person sees it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Shown<'a> {
    pub(crate) agent: &'a AgentId,
    pub(crate) name: &'a str,
    /// Empty for the command line.
    pub(crate) session: &'a str,
}

/// Every agent, in the order they came. The command line is always there.
struct Agents {
    list: Vec<Agent>,
    /// Names refused lately, so that restarting an agent does not ask again
    /// at once.
    refused: BTreeMap<String, Instant>,
}

impl Default for Agents {
    fn default() -> Self {
        let command_line = Agent::new(AgentId::default(), COMMAND_LINE.into(), None);
        Agents { list: vec![command_line], refused: BTreeMap::new() }
    }
}

impl Agents {
    fn get(&self, agent: &AgentId) -> Option<&Agent> {
        self.list.iter().find(|known| known.agent_id == *agent)
    }

    fn get_mut(&mut self, agent: &AgentId) -> Option<&mut Agent> {
        self.list.iter_mut().find(|known| known.agent_id == *agent)
    }

    fn register(&mut self, agent: AgentId, name: &str, connection: u64) -> Result<(), String> {
        if self.get(&agent).is_some() {
            return Err("computer: an agent with this id is registered already".into());
        }
        if self.list.len() > AGENTS_MAX {
            return Err(format!("computer: {AGENTS_MAX} agents are registered already"));
        }
        // Ids are letters and digits, and none is registered twice.
        let session = (SESSION_MIN..agent.0.len())
            .map(|end| &agent.0[..end])
            .find(|start| self.list.iter().all(|known| known.session != *start))
            .unwrap_or(&agent.0)
            .to_string();
        let mut new = Agent { session, ..Agent::new(agent, shown_name(name), Some(connection)) };
        self.refused.retain(|_, when| when.elapsed() < REFUSED_FOR);
        if let Some(when) = self.refused.get(&new.name) {
            new.consent = Consent::Refused(*when);
        }
        self.list.push(new);
        Ok(())
    }

    /// Notes the person's answer and gives the calls that waited for it.
    fn answer(&mut self, agent: &AgentId, allowed: bool) -> Vec<(u64, Call)> {
        let Some(known) = self.list.iter_mut().find(|known| known.agent_id == *agent) else { return Vec::new() };
        known.consent = if allowed {
            self.refused.remove(&known.name);
            Consent::Allowed
        } else {
            let now = Instant::now();
            self.refused.insert(known.name.clone(), now);
            Consent::Refused(now)
        };
        std::mem::take(&mut known.waiting)
    }

    /// Takes the agent's permission back, so the person is asked next time;
    /// gives the calls that waited and the notification still asking. A
    /// refusal stays: an agent must not clear it by stopping.
    fn stop(&mut self, agent: &AgentId) -> (Vec<(u64, Call)>, Option<u32>) {
        let Some(known) = self.get_mut(agent) else { return (Vec::new(), None) };
        let asking = match known.consent {
            Consent::Asking(notification) => Some(notification),
            _ => None,
        };
        if !matches!(known.consent, Consent::Refused(_)) {
            known.consent = Consent::Unasked;
        }
        (std::mem::take(&mut known.waiting), asking)
    }

    /// The agent asking in this notification.
    fn asking(&self, notification: u32) -> Option<AgentId> {
        let asked = self.list.iter().find(|known| known.consent == Consent::Asking(notification));
        asked.map(|known| known.agent_id.clone())
    }
}

/// Computer use's part of the compositor's state.
pub struct Computer {
    /// When a window last drew more than [`SMALL_CHANGE`].
    changed: Instant,
    run: Option<Run>,
    /// Observations whose picture is not sent yet. One taken out of here,
    /// as the screen locks or the person stops the agent, is never sent.
    observing: BTreeMap<u64, AgentId>,
    /// Pictures encoded off the compositor thread come back here.
    encoded: Option<(channel::Sender<Encoded>, RegistrationToken)>,
    /// The agent's own pointer and keyboard (`computer_seat.rs`).
    pub(crate) seat: Option<crate::computer_seat::AgentSeat>,
    agents: Agents,
    /// The agent whose pointer and focus the seat has: the last that acted.
    on_seat: Option<AgentId>,
    /// Who has the turn for what it does outside the compositor, until when.
    reserved: Option<(AgentId, Instant)>,
    /// The panels open now, to tell which agent's they are.
    pub(crate) panels: crate::computer_seat::OpenPanels,
    /// An agent's input is being given the person's way now.
    pub(crate) pretending: bool,
}

impl Default for Computer {
    fn default() -> Self {
        Computer {
            changed: Instant::now(),
            run: None,
            observing: BTreeMap::new(),
            encoded: None,
            seat: None,
            agents: Agents::default(),
            on_seat: None,
            reserved: None,
            panels: Default::default(),
            pretending: false,
        }
    }
}

impl Computer {
    /// Whether an agent has acted, so that others' panels matter.
    pub(crate) fn seat_taken(&self) -> bool {
        self.on_seat.is_some()
    }

    /// Why `agent` has to wait: another is acting, or about to.
    fn reserved_from(&self, agent: &AgentId) -> Option<&'static str> {
        let (holder, until) = self.reserved.as_ref()?;
        (holder != agent && Instant::now() < *until).then_some(ANOTHER_ACTS)
    }
}

/// An `act` being carried out.
struct Run {
    request: u64,
    agent: AgentId,
    steps: VecDeque<Step>,
    total: usize,
    done: usize,
    look: Look,
    /// When the step being waited for was done, and the soonest it may settle.
    acted: Instant,
    earliest: Instant,
    /// Steps whose screen had not settled within [`SETTLE_CAP`].
    unsettled: usize,
    /// How long each step waited for the screen, in milliseconds.
    waited: Vec<u64>,
    /// Inputs given the person's way.
    shared: usize,
    windows: BTreeSet<u64>,
    /// The windows the step being waited for concerns: where the agent
    /// types, what is under its pointer, and where the person's input went.
    watch: BTreeSet<tileception_core::WindowId>,
    /// The step being waited for.
    current: Option<Step>,
    /// A window that opened, to give the agent's keyboard to.
    take: Option<u64>,
    stopped: Option<String>,
    /// Buttons and modifiers held by `MouseDown` until the matching `MouseUp`
    /// or until the run ends for any reason.
    held: Vec<(Button, Vec<String>)>,
}

/// A finished observation's text, waiting for its picture.
struct Encoded {
    request: u64,
    report: Value,
    picture: Result<Option<Value>, String>,
}

/// An observation's picture, captured on the next frame.
#[derive(Debug, Clone)]
pub struct Capture {
    pub request: u64,
    max: (u32, u32),
    report: Value,
}

impl Tileception {
    /// A surface committed: notes when more than a caret's worth changed in
    /// a window the actions concern. Others, such as a video playing or a
    /// page animating elsewhere, do not hold the actions up.
    pub(crate) fn computer_commit(&mut self, surface: &WlSurface, damage: i64) {
        if damage <= SMALL_CHANGE || self.computer.run.is_none() {
            return;
        }
        let Some(window) = self.window_of(surface) else { return };
        let Some(run) = self.computer.run.as_ref() else { return };
        // Watched, or opened while the actions run.
        if run.watch.contains(&window) || !run.windows.contains(&window.0) {
            self.computer.changed = Instant::now();
        }
    }

    pub(crate) fn computer(&mut self, command: ComputerCommand) -> Result<String, String> {
        match command {
            ComputerCommand::Register(agent, name) => {
                if !self.ipc.is_serving() {
                    return Err("computer register: only a program can register, over the command socket".into());
                }
                let connection = self.ipc.next_request();
                self.computer.agents.register(agent, &name, connection)?;
                self.keep_connection(connection);
                Ok("registered\n".into())
            }
            ComputerCommand::StopAll => {
                let agents: Vec<AgentId> =
                    self.computer.agents.list.iter().map(|known| known.agent_id.clone()).collect();
                for agent in agents {
                    self.computer_stop(&agent, "stopped by the person");
                    // The person's own word, unlike an agent's stop, also ends
                    // a refusal: asked again next time.
                    if let Some(known) = self.computer.agents.get_mut(&agent) {
                        known.consent = Consent::Unasked;
                    }
                }
                self.computer.agents.refused.clear();
                Ok("stopped\n".into())
            }
            ComputerCommand::Consent(agent, allowed) => {
                for (request, waiting) in self.computer.agents.answer(&agent, allowed) {
                    if !self.reply_awaited(request) {
                        continue;
                    }
                    if allowed {
                        let _ = self.computer_start(&agent, request, waiting, false);
                    } else {
                        self.reply_later(request, Err("the person did not allow computer use".into()));
                    }
                }
                self.computer_agents_changed();
                Ok(String::new())
            }
            ComputerCommand::Call(agent, Call::Stop) => {
                if self.computer.agents.get(&agent).is_none() {
                    return Err(UNKNOWN_AGENT.into());
                }
                self.computer_stop(&agent, "stopped");
                Ok("stopped\n".into())
            }
            ComputerCommand::Call(agent, call) => {
                let Some(known) = self.computer.agents.get(&agent) else { return Err(UNKNOWN_AGENT.into()) };
                let consent = known.consent;
                let request = self.ipc.next_request();
                match consent {
                    _ if !self.computer_real() => {}
                    Consent::Allowed => {}
                    Consent::Refused(when) if when.elapsed() < REFUSED_FOR => {
                        return Err("the person did not allow computer use; try again later".into());
                    }
                    asked => {
                        // Asked once, for as long as the notification shows.
                        let showing = matches!(asked, Consent::Asking(shown) if self.local_notification_shows(shown));
                        if !showing {
                            self.ask_consent(&agent);
                        }
                        // Those that timed out wait no longer.
                        let ipc = &self.ipc;
                        if let Some(known) = self.computer.agents.get_mut(&agent) {
                            known.waiting.retain(|(request, _)| ipc.awaited(*request));
                            known.waiting.push((request, call.clone()));
                        }
                        self.defer_reply_for(request, CONSENT_WAIT + budget(&call), "the person did not answer");
                        return Ok(String::new());
                    }
                }
                self.computer_start(&agent, request, call, true)
            }
        }
    }

    /// Ends what one agent is doing or waiting for, and its permission.
    pub(crate) fn computer_stop(&mut self, agent: &AgentId, reason: &str) {
        self.computer_cancel(Some(agent), reason);
        let (waiting, asking) = self.computer.agents.stop(agent);
        for (request, _) in waiting {
            self.reply_later(request, Err(reason.into()));
        }
        if let Some(notification) = asking {
            self.close_local_notification(notification);
        }
        self.computer_agents_changed();
    }

    /// A connection closed: when it was an agent's, its process ended, and
    /// its permission with it.
    pub(crate) fn computer_hung_up(&mut self, request: u64) {
        let gone = self.computer.agents.list.iter().find(|known| known.connection == Some(request));
        let Some(agent) = gone.map(|known| known.agent_id.clone()) else { return };
        self.computer_stop(&agent, "the agent ended");
        // It stays noted as the last on the seat, which the next one clears.
        if self.computer.on_seat.as_ref() == Some(&agent) {
            self.computer_sit(Desk::default());
        }
        self.computer.agents.list.retain(|known| known.agent_id != agent);
    }

    /// The bar shows which agents may use the screen, and so does its list.
    fn computer_agents_changed(&mut self) {
        self.chip_popover_changed();
        self.schedule_render();
    }

    /// Gives the seat to `agent`, with its own pointer and focus, when
    /// another had it.
    fn computer_take_seat(&mut self, agent: &AgentId) {
        if self.computer.on_seat.as_ref() == Some(agent) {
            return;
        }
        let desk = self.computer.agents.get(agent).map(|known| known.desk.clone()).unwrap_or_default();
        let before = self.computer.on_seat.replace(agent.clone());
        // The first has the seat to itself.
        let Some(before) = before else { return };
        let left = self.computer_sit(desk);
        if let Some(known) = self.computer.agents.get_mut(&before) {
            known.desk = left;
        }
    }

    /// An agent's pointer, once it moved it.
    fn computer_pointer_of(&self, agent: &AgentId) -> Option<Point<f64, Logical>> {
        if self.computer.on_seat.as_ref() == Some(agent) {
            return self.computer_pointer();
        }
        self.computer.agents.get(agent).and_then(|known| known.desk.pointer)
    }

    /// Forgets a closed window where an agent without the seat had its
    /// keyboard in it.
    pub(crate) fn computer_desks_forget(&mut self, window: tileception_core::WindowId) {
        for known in &mut self.computer.agents.list {
            known.desk.forget(window);
        }
    }

    /// Sends one input event. Returns `true` for the shared seat path,
    /// `false` for the agent seat or headless and nested fallback, or a delivery error.
    fn computer_give(&mut self, input: Inject) -> Result<bool, String> {
        match self.computer_input(&input) {
            crate::computer_seat::Reach::Done => Ok(false),
            crate::computer_seat::Reach::Shared => Ok(true),
            // In headless or nested sessions, nobody else uses the user's seat.
            crate::computer_seat::Reach::Not(_) if !self.computer_real() => {
                // A held key is let go when the run ends, unlike a script's.
                if let Inject::Key { combo, hold: hold @ Some(_) } = &input {
                    return match self.computer_key_as_person(combo, *hold) {
                        crate::computer_seat::Reach::Not(why) => Err(why),
                        _ => Ok(false),
                    };
                }
                self.inject(input).map(|()| false)
            }
            crate::computer_seat::Reach::Not(why) => Err(why),
        }
    }

    /// Takes the active run and releases its held buttons, modifiers and keys.
    /// This prevents stuck drags and modifiers that affect the user's typing
    /// or the next agent's.
    fn computer_end_run(&mut self) -> Option<Run> {
        let mut run = self.computer.run.take()?;
        self.computer_let_go();
        for (button, modifiers) in std::mem::take(&mut run.held).into_iter().rev() {
            let release = Inject::Button { button: button.code(), pressed: false };
            for input in std::iter::once(release).chain(hold(&modifiers, false)) {
                if let Err(why) = self.computer_give(input) {
                    tracing::warn!("computer use: could not let go: {why}");
                }
            }
        }
        Some(run)
    }

    /// Ends the actions running and the observations not sent yet, of one
    /// agent or of all.
    fn computer_cancel(&mut self, agent: Option<&AgentId>, reason: &str) {
        let meant = |owner: &AgentId| agent.is_none_or(|agent| agent == owner);
        self.computer.reserved.take_if(|(owner, _)| meant(owner));
        if self.computer.run.as_ref().is_some_and(|run| meant(&run.agent))
            && let Some(run) = self.computer_end_run()
        {
            let (done, total) = (run.done, run.total);
            self.reply_later(run.request, Err(format!("{reason}, after {done} of {total} actions")));
        }
        let (ended, kept) =
            std::mem::take(&mut self.computer.observing).into_iter().partition(|(_, owner)| meant(owner));
        self.computer.observing = kept;
        let ended: BTreeMap<u64, AgentId> = ended;
        for request in ended.into_keys() {
            self.reply_later(request, Err(reason.into()));
        }
    }

    /// The screen locked: it is the person's, so an agent sees none of it,
    /// not even in an answer already on its way.
    pub(crate) fn computer_lock_changed(&mut self) {
        if self.is_locked() {
            self.computer_cancel(None, "the screen locked");
        }
    }

    /// The person closed a notification without choosing: closing the
    /// question about computer use refuses it, so nothing keeps waiting.
    pub(crate) fn computer_prompt_closed(&mut self, notification: u32) {
        if let Some(agent) = self.computer.agents.asking(notification) {
            let _ = self.computer(ComputerCommand::Consent(agent, false));
        }
    }

    /// Whether a person may be at this screen: a real session, or an
    /// instance started with `TILECEPTION_COMPUTER_ASK=1`. Only then is the
    /// person asked first, and only then do refused actions (`Reach::Not`)
    /// stop instead of falling back to `inject`.
    fn computer_real(&self) -> bool {
        (self.headless.is_none() && !self.nested) || std::env::var_os("TILECEPTION_COMPUTER_ASK").is_some()
    }

    /// The agents that may use the screen now, or are using it: the bar then offers to stop them.
    pub(crate) fn computer_in_control(&self) -> Vec<Shown<'_>> {
        let running = self.computer.run.as_ref().map(|run| &run.agent);
        let agents = self.computer.agents.list.iter();
        agents
            .filter(|known| known.consent == Consent::Allowed || running == Some(&known.agent_id))
            .map(|known| Shown { agent: &known.agent_id, name: &known.name, session: &known.session })
            .collect()
    }

    /// Whether the agent that has the seat may use the screen now.
    pub(crate) fn computer_seat_in_control(&self) -> bool {
        self.computer
            .on_seat
            .as_ref()
            .is_some_and(|on_seat| self.computer_in_control().iter().any(|shown| shown.agent == on_seat))
    }

    /// Whether `command` is an answer only the person can give, while an
    /// agent is pressing what gives it: one agent must not allow another.
    pub(crate) fn computer_must_not_answer(&self, command: Option<&crate::commands::Command>) -> bool {
        use crate::commands::Command;
        self.computer.pretending && matches!(command, Some(Command::Computer(ComputerCommand::Consent(..))))
    }

    /// Asks the person, in a notification, whether an agent may use the session.
    fn ask_consent(&mut self, agent: &AgentId) {
        use crate::commands::Command;
        let Some(known) = self.computer.agents.get(agent) else { return };
        let (name, session) = (known.name.clone(), known.session.clone());
        // The card shows the first lines: what it may do, and whose name this is.
        let (may, until) = if *agent == AgentId::default() {
            (
                "Any program that runs \u{201c}tileception msg computer\u{201d} could then see your screen and \
                 click and type anywhere."
                    .to_string(),
                "you log out",
            )
        } else {
            (
                format!(
                    "Session {session} could then see your screen and click and type anywhere. The program \
                     chose its name itself; Tileception cannot check it."
                ),
                "it quits, you log out",
            )
        };
        let notification = self.notify_locally_with(
            &format!("{name} wants to use your computer"),
            &format!(
                "{may} In your windows it has its own pointer and keyboard; in Tileception's panels and \
                 shortcuts, and in apps that only take one mouse and keyboard, it uses yours. This lasts \
                 until {until} or you stop it in the bar."
            ),
            tileception_notify::Urgency::Critical,
            vec![
                ("Allow", Some(Command::Computer(ComputerCommand::Consent(agent.clone(), true)))),
                ("Don't allow", Some(Command::Computer(ComputerCommand::Consent(agent.clone(), false)))),
            ],
        );
        if let Some(known) = self.computer.agents.get_mut(agent) {
            known.consent = Consent::Asking(notification);
        }
    }

    /// Starts an observation or actions for `request`. `now` while the
    /// command is being handled: then the answer is returned, and a later
    /// one is deferred; otherwise it is sent.
    fn computer_start(&mut self, agent: &AgentId, request: u64, call: Call, now: bool) -> Result<String, String> {
        let answer = |state: &mut Self, answer: Result<String, String>| {
            if now {
                answer
            } else {
                state.reply_later(request, answer);
                Ok(String::new())
            }
        };
        match call {
            Call::Observe(look) => {
                if let Some(observed) = self.observe(agent, request, &look, json!({})) {
                    return answer(self, observed);
                }
                if now {
                    self.defer_reply_for(request, crate::capture::SCREENSHOT_WAIT, "the screen was not drawn in time");
                }
                Ok(String::new())
            }
            Call::Act(steps, look) => {
                if let Err(why) = self.computer_turn(agent) {
                    return answer(self, Err(why.into()));
                }
                // The run has the turn from here.
                self.computer.reserved = None;
                self.computer_take_seat(agent);
                let budget = budget(&Call::Act(steps.clone(), look.clone()));
                let started = Instant::now();
                self.computer.run = Some(Run {
                    request,
                    agent: agent.clone(),
                    total: steps.len(),
                    steps: steps.into(),
                    done: 0,
                    look,
                    acted: started,
                    earliest: started,
                    unsettled: 0,
                    waited: Vec::new(),
                    shared: 0,
                    windows: self.window_ids(),
                    watch: BTreeSet::new(),
                    current: None,
                    take: None,
                    stopped: None,
                    held: Vec::new(),
                });
                // From the event loop: the reply can only be sent once this
                // command has returned, and the first action may fail.
                let inserted = self.loop_handle.insert_source(Timer::immediate(), move |_, _, state| {
                    if state.computer_runs(request) {
                        state.computer_next();
                    }
                    TimeoutAction::Drop
                });
                if let Err(error) = inserted {
                    self.computer.run = None;
                    return answer(self, Err(format!("computer act: {error}")));
                }
                if now {
                    self.defer_reply_for(request, budget, "the actions took too long");
                }
                Ok(String::new())
            }
            Call::Check => {
                if self.is_locked() {
                    return answer(self, Err("the screen is locked".into()));
                }
                if let Err(why) = self.computer_turn(agent) {
                    return answer(self, Err(why.into()));
                }
                self.computer.reserved = Some((agent.clone(), Instant::now() + RESERVED_FOR));
                answer(self, Ok("ok\n".into()))
            }
            Call::Stop => Ok(String::new()),
        }
    }

    /// Fails while actions are running, or another agent has the turn for
    /// something it does outside the compositor.
    fn computer_turn(&mut self, agent: &AgentId) -> Result<(), &'static str> {
        if let Some(run) = self.computer.run.as_ref().filter(|run| self.reply_awaited(run.request)) {
            return Err(if run.agent == *agent {
                "computer act: the actions before these are still running"
            } else {
                ANOTHER_ACTS
            });
        }
        if let Some(why) = self.computer.reserved_from(agent) {
            return Err(why);
        }
        // One that nobody waits for any more.
        self.computer_end_run();
        Ok(())
    }

    /// Whether the actions of `request` are the ones running.
    fn computer_runs(&self, request: u64) -> bool {
        self.computer.run.as_ref().is_some_and(|run| run.request == request)
    }

    /// The windows a step concerns once it is done.
    fn computer_watch(&self) -> BTreeSet<tileception_core::WindowId> {
        let pointer = self.computer_pointer().unwrap_or(self.pointer);
        let under = self.surface_under(pointer).and_then(|(surface, _)| self.window_of(&surface));
        // Headless or nested, fallback `inject` input goes to the person's focus.
        let pretend = if self.computer_real() { None } else { self.world.focus() };
        let settling = match self.computer.run.as_ref().and_then(|run| run.current.as_ref()) {
            Some(Step::Settle(window)) => Some(tileception_core::WindowId(*window)),
            _ => None,
        };
        [self.computer_focus(), under, pretend, settling].into_iter().flatten().collect()
    }

    /// An open window whose title or app contains `text`, in any case.
    fn window_matching(&self, text: &str) -> Option<tileception_core::WindowId> {
        let text = text.to_lowercase();
        self.windows.iter().find_map(|(window_id, window)| {
            let title = crate::state::window_title(window).to_lowercase();
            let app = crate::state::app_id(window).to_lowercase();
            (title.contains(&text) || app.contains(&text)).then_some(*window_id)
        })
    }

    fn window_ids(&self) -> BTreeSet<u64> {
        self.windows.keys().map(|window| window.0).collect()
    }

    /// Does the next step, or observes once there is none.
    fn computer_next(&mut self) {
        // Allowed or started while the screen was already locked.
        self.computer_lock_changed();
        let Some(run) = self.computer.run.as_mut() else { return };
        let Some(step) = run.steps.pop_front() else {
            let run = self.computer_end_run().expect("checked above");
            let mut report = json!({ "ran": run.done, "of": run.total, "waited_ms": run.waited });
            if let Some(reason) = run.stopped {
                report["stopped"] = reason.into();
            }
            if run.unsettled > 0 {
                report["unsettled"] = run.unsettled.into();
            }
            if run.shared > 0 {
                report["shared"] = run.shared.into();
            }
            if let Some(answer) = self.observe(&run.agent, run.request, &run.look, report) {
                self.reply_later(run.request, answer);
            }
            return;
        };
        let request = run.request;
        let now = Instant::now();
        run.acted = now;
        run.earliest = now + FIRST_LOOK;
        match step {
            Step::Wait(millis) => run.earliest = now + Duration::from_millis(millis),
            // Allow the key release timer to fire before the next action.
            Step::HoldKey { millis, .. } => run.earliest = now + Duration::from_millis(millis) + HOLD_MARGIN,
            _ => {}
        }
        run.current = Some(step.clone());
        let mut inputs = Ok(step.inputs());
        match &step {
            Step::MouseDown { button, .. } if run.held.iter().any(|(held, _)| held == button) => {
                inputs = Err(format!("the {} button is already held", button.name()));
            }
            Step::MouseDown { button, modifiers, .. } => run.held.push((*button, modifiers.clone())),
            Step::MouseUp { button, .. } => match run.held.iter().position(|(held, _)| held == button) {
                Some(index) => {
                    let (_, modifiers) = run.held.remove(index);
                    if let Ok(inputs) = inputs.as_mut() {
                        inputs.extend(hold(&modifiers, false));
                    }
                }
                None => inputs = Err(format!("the {} button is not held: use mouse_down first", button.name())),
            },
            _ => {}
        }
        let given = inputs.and_then(|inputs| {
            for input in inputs {
                if self.computer_give(input)?
                    && let Some(run) = self.computer.run.as_mut()
                {
                    run.shared += 1;
                }
            }
            Ok(())
        });
        if let Err(why) = given {
            if let Some(run) = self.computer.run.as_mut() {
                run.stopped = Some(format!("the next action was not done: {why}"));
                run.steps.clear();
            }
            // Observe immediately after a failed action.
            self.computer_next();
            return;
        }
        let watch = self.computer_watch();
        if let Some(run) = self.computer.run.as_mut() {
            run.watch = watch;
        }
        self.schedule_render();
        let timer = Timer::from_duration(POLL);
        let inserted = self.loop_handle.insert_source(timer, move |_, _, state| {
            if !state.computer_runs(request) || state.computer_waited() {
                TimeoutAction::Drop
            } else {
                TimeoutAction::ToDuration(POLL)
            }
        });
        if let Err(error) = inserted {
            tracing::warn!("computer use: {error}");
        }
    }

    /// Checks whether the screen settled after a step; goes on when it has.
    /// True once the waiting is over.
    fn computer_waited(&mut self) -> bool {
        let now = Instant::now();
        // The camera's timer also runs when it ends where it started (on a
        // focus change between windows already on screen): only a view that
        // is still on its way counts.
        let animating = self.world.view(self.now()) != self.world.target_view();
        let changed = self.computer.changed;
        let windows = self.window_ids();
        let wanted = match self.computer.run.as_ref().and_then(|run| run.current.clone()) {
            Some(Step::WaitFor { window, timeout }) => Some((self.window_matching(&window), window, timeout)),
            _ => None,
        };
        let Some(request) = self.computer.run.as_ref().map(|run| run.request) else { return true };
        if !self.reply_awaited(request) {
            // Timed out, or given up by its sender.
            self.computer_end_run();
            return true;
        }
        if let Some((found, window, timeout)) = &wanted {
            let Some(run) = self.computer.run.as_mut() else { return true };
            let Some(found) = *found else {
                if now.duration_since(run.acted) < Duration::from_millis(*timeout) {
                    return false;
                }
                run.stopped = Some(format!("no window matching {window:?} opened within {timeout} ms"));
                run.steps.clear();
                run.current = None;
                self.computer_next();
                return true;
            };
            run.watch.insert(found);
            // What it waited for is where it works next.
            if self.computer_focus() != Some(found) {
                self.computer_take(found);
            }
        }
        let Some(run) = self.computer.run.as_mut() else { return true };
        let quiet = now.duration_since(changed.max(run.acted)) >= QUIET && !animating;
        // A wait counts from when what it waits for appeared.
        let capped = now.duration_since(run.acted)
            >= SETTLE_CAP + Duration::from_millis(run.current.as_ref().map_or(0, Step::longest));
        if now < run.earliest || !(quiet || capped) {
            return false;
        }
        run.done += 1;
        run.waited.push(now.duration_since(run.acted).as_millis() as u64);
        if !quiet {
            run.unsettled += 1;
        }
        // A window that opened meanwhile is most likely the agent's doing:
        // its keyboard goes there, once `run` is let go below.
        run.take = windows.difference(&run.windows).max().copied();
        // Not when the next step waits for a window: the agent expects one.
        let expected = matches!(run.steps.front(), Some(Step::WaitFor { .. }))
            || matches!(run.current, Some(Step::WaitFor { .. }));
        if windows != run.windows && !run.steps.is_empty() && !expected {
            let opened = windows.difference(&run.windows).count();
            let closed = run.windows.difference(&windows).count();
            let what = match (opened, closed) {
                (0, _) => "a window closed",
                (_, 0) => "a window opened",
                _ => "windows opened and closed",
            };
            run.stopped = Some(what.to_string());
            run.steps.clear();
        }
        run.windows = windows;
        if let Some(opened) = run.take.take() {
            self.computer_take(tileception_core::WindowId(opened));
        }
        self.computer_next();
        true
    }

    /// The windows and, when asked for, a picture: the answer now when it
    /// needs no picture, or `None` once a capture answers `request` later.
    fn observe(
        &mut self,
        agent: &AgentId,
        request: u64,
        look: &Look,
        mut report: Value,
    ) -> Option<Result<String, String>> {
        if self.is_locked() {
            return Some(Err("the screen is locked".into()));
        }
        let screen = self.output_rect();
        report["screen"] = json!({ "width": screen.w.round(), "height": screen.h.round() });
        let pointer = self.computer_pointer_of(agent).unwrap_or(self.pointer);
        report["pointer"] = json!([pointer.x.round(), pointer.y.round()]);
        report["windows"] = self.window_report();
        if let Some(known) = self.computer.agents.get(agent).filter(|known| !known.session.is_empty()) {
            report["session"] = known.session.as_str().into();
        }
        let (pixels_w, pixels_h) = self.output_pixels();
        let per_point = if screen.w > 0.0 { f64::from(pixels_w) / screen.w } else { 1.0 };
        let (left, top, width, height) = look.region.unwrap_or((0.0, 0.0, screen.w, screen.h));
        let region = Rectangle::<i32, Buffer>::new(
            ((left * per_point).round() as i32, (top * per_point).round() as i32).into(),
            ((width * per_point).round() as i32, (height * per_point).round() as i32).into(),
        );
        let whole = Rectangle::<i32, Buffer>::from_size((pixels_w, pixels_h).into());
        let Some(region) = region.intersection(whole).filter(|region| !region.is_empty()) else {
            return Some(Err("the region is not on the screen".into()));
        };
        // Image pixels per screen coordinate, so the agent can convert.
        let fit = fit((region.size.w as u32, region.size.h as u32), look.max);
        report["image_scale"] = json!(f64::from(fit.0) / (f64::from(region.size.w as u32) / per_point));
        report["image_origin"] = json!([f64::from(region.loc.x) / per_point, f64::from(region.loc.y) / per_point]);
        if !look.image {
            return Some(Ok(format!("{report}\n")));
        }
        let capture = Capture { request, max: look.max, report };
        // Without those that timed out before a frame was drawn.
        let mut observing = std::mem::take(&mut self.computer.observing);
        observing.retain(|request, _| self.reply_awaited(*request));
        observing.insert(request, agent.clone());
        self.computer.observing = observing;
        self.pending_captures
            .push(crate::capture::PendingCapture { region, target: crate::capture::CaptureTarget::Computer(capture) });
        self.schedule_render();
        None
    }

    /// The process a window belongs to.
    fn window_pid(&self, window: &smithay::desktop::Window) -> Option<i32> {
        use smithay::{reexports::wayland_server::Resource as _, wayland::seat::WaylandFocus as _};
        if let Some(x11) = window.x11_surface() {
            return x11.pid().and_then(|pid| i32::try_from(pid).ok());
        }
        let surface = window.wl_surface()?;
        let client = self.display_handle.get_client(surface.id()).ok()?;
        client.get_credentials(&self.display_handle).ok().map(|credentials| credentials.pid)
    }

    fn window_report(&self) -> Value {
        let now = self.now();
        let drawn = self.drawn_windows(now);
        let focus = self.world.focus();
        let mut windows: Vec<Value> = self
            .windows
            .iter()
            .map(|(window_id, window)| {
                let geometry = window.geometry();
                let mut entry = json!({
                    "id": window_id.0,
                    "app": crate::state::app_id(window),
                    "title": crate::state::window_title(window),
                    "focused": Some(*window_id) == focus,
                    // For matching accessibility objects: their positions are
                    // in the window's own size, before it is scaled to fit.
                    "size": [geometry.size.w, geometry.size.h],
                    "x11": window.x11_surface().is_some(),
                });
                if let Some(pid) = self.window_pid(window) {
                    entry["pid"] = pid.into();
                }
                if let Some(shown) = drawn.iter().find(|shown| shown.window_id == *window_id) {
                    let rect = shown.content;
                    entry["rect"] = json!([rect.x.round(), rect.y.round(), rect.w.round(), rect.h.round()]);
                }
                entry
            })
            .collect();
        windows.sort_by_key(|entry| entry["id"].as_u64());
        Value::Array(windows)
    }

    /// The captured pixels of an observation: scaled and encoded off the
    /// compositor thread, then sent.
    pub(crate) fn computer_captured(&mut self, capture: Capture, pixels: Result<(Vec<u8>, u32, u32), String>) {
        if !self.computer.observing.contains_key(&capture.request) {
            return;
        }
        let Some(sender) = self.computer_encoder() else {
            self.reply_later(capture.request, Err("could not start the encoder".into()));
            return;
        };
        let Capture { request, max, report } = capture;
        std::thread::spawn(move || {
            let picture = pixels.and_then(|(rgba, width, height)| encode(rgba, width, height, max).map(Some));
            let _ = sender.send(Encoded { request, report, picture });
        });
    }

    fn computer_encoder(&mut self) -> Option<channel::Sender<Encoded>> {
        if self.computer.encoded.is_none() {
            let (sender, receiver) = channel::channel::<Encoded>();
            let token = self
                .loop_handle
                .insert_source(receiver, |event, _, state| {
                    if let channel::Event::Msg(Encoded { request, mut report, picture }) = event
                        && state.computer.observing.remove(&request).is_some()
                    {
                        let reply = picture.map(|picture| {
                            if let Some(picture) = picture {
                                report["image"] = picture;
                            }
                            format!("{report}\n")
                        });
                        state.reply_later(request, reply);
                    }
                })
                .map_err(|error| tracing::warn!("computer use: {error}"))
                .ok()?;
            self.computer.encoded = Some((sender, token));
        }
        Some(self.computer.encoded.as_ref()?.0.clone())
    }
}

/// The longest a command's answer may take once it starts.
fn budget(call: &Call) -> Duration {
    match call {
        Call::Act(steps, _) => {
            let waits: u64 = steps.iter().map(Step::longest).sum();
            SETTLE_CAP * steps.len() as u32 + Duration::from_millis(waits) + Duration::from_secs(5)
        }
        _ => crate::capture::SCREENSHOT_WAIT,
    }
}

/// How many pixels a commit changed, roughly: the areas of its damage added
/// up. Damage waits until a buffer comes with it, so only a commit with a new
/// buffer counts, and counts it once.
pub(crate) fn damage_of(surface: &WlSurface) -> i64 {
    with_states(surface, |states| {
        let mut attributes = states.cached_state.get::<SurfaceAttributes>();
        let current = attributes.current();
        if !matches!(current.buffer, Some(BufferAssignment::NewBuffer(_))) {
            return 0;
        }
        current
            .damage
            .iter()
            .map(|damage| {
                let size = match damage {
                    Damage::Surface(rect) => (rect.size.w, rect.size.h),
                    Damage::Buffer(rect) => (rect.size.w, rect.size.h),
                };
                i64::from(size.0.max(0)).saturating_mul(i64::from(size.1.max(0)))
            })
            .fold(0, i64::saturating_add)
    })
}

/// The size `size` scales down to so it fits in `max`, keeping proportions.
fn fit(size: (u32, u32), max: (u32, u32)) -> (u32, u32) {
    let scale = (f64::from(max.0) / f64::from(size.0.max(1))).min(f64::from(max.1) / f64::from(size.1.max(1))).min(1.0);
    ((f64::from(size.0) * scale).round().max(1.0) as u32, (f64::from(size.1) * scale).round().max(1.0) as u32)
}

/// The picture as base64 PNG with its size. Scaled with `thumbnail`, which
/// averages the pixels each one covers: legible text, and fast.
fn encode(mut rgba: Vec<u8>, width: u32, height: u32, max: (u32, u32)) -> Result<Value, String> {
    use image::ImageEncoder as _;
    for pixel in rgba.as_chunks_mut::<4>().0 {
        pixel[3] = 255;
    }
    let image = image::DynamicImage::ImageRgba8(image::RgbaImage::from_raw(width, height, rgba).ok_or("bad capture")?);
    let (fit_w, fit_h) = fit((width, height), max);
    let scaled = if (fit_w, fit_h) == (width, height) { image } else { image.thumbnail_exact(fit_w, fit_h) };
    let rgb = scaled.to_rgb8();
    let mut png = Vec::new();
    image::codecs::png::PngEncoder::new_with_quality(
        &mut png,
        image::codecs::png::CompressionType::Fast,
        image::codecs::png::FilterType::Adaptive,
    )
    .write_image(rgb.as_raw(), rgb.width(), rgb.height(), image::ExtendedColorType::Rgb8)
    .map_err(|error| error.to_string())?;
    Ok(json!({
        "width": rgb.width(),
        "height": rgb.height(),
        "mime": "image/png",
        "data": base64::engine::general_purpose::STANDARD.encode(png),
    }))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test assertions should fail immediately on unexpected errors")]
mod tests {
    use super::*;

    #[test]
    fn act_takes_a_list_of_actions() {
        let command = parse(
            r#"act {"actions": [{"click": {"x": 10, "y": 20}}, {"type": "hello"}, {"key": "ctrl+s"}, {"wait": 500},
                {"click": {"x": 1, "y": 2, "button": "right"}}, {"drag": {"from": [1, 2], "to": [30, 40]}}],
                "look": {"max": [1024, 768]}}"#,
        )
        .unwrap();
        let ComputerCommand::Call(_, Call::Act(steps, look)) = command else { panic!("not act") };
        assert_eq!(steps.len(), 6);
        assert_eq!(steps[0], Step::Click { x_pos: 10.0, y_pos: 20.0, button: Button::Left, modifiers: vec![] });
        assert_eq!(steps[1], Step::Type("hello".into()));
        assert_eq!(steps[3], Step::Wait(500));
        assert_eq!(steps[4], Step::Click { x_pos: 1.0, y_pos: 2.0, button: Button::Right, modifiers: vec![] });
        assert_eq!(look.max, (1024, 768));
        assert!(look.image);
    }

    #[test]
    fn observe_defaults_to_a_picture_that_fits_agents() {
        assert_eq!(parse("observe"), Ok(ComputerCommand::Call(AgentId::default(), Call::Observe(Look::default()))));
        let ComputerCommand::Call(_, Call::Observe(look)) =
            parse(r#"observe {"region": [0, 0, 200, 100], "image": false}"#).unwrap()
        else {
            panic!("not observe")
        };
        assert_eq!(look.region, Some((0.0, 0.0, 200.0, 100.0)));
        assert!(!look.image);
    }

    #[test]
    fn mistakes_are_refused_with_a_reason() {
        assert!(parse(r#"act {"actions": []}"#).unwrap_err().contains("no actions"));
        assert!(parse(r#"act {"actions": [{"tap": {"x": 1}}]}"#).unwrap_err().contains("unknown variant"));
        assert!(parse(r#"act {"actions": [{"wait": 600000}]}"#).unwrap_err().contains("longer than"));
        assert!(parse(r#"observe {"max": [10, 10]}"#).unwrap_err().contains("at least"));
        assert!(parse("dance").is_err());
    }

    #[test]
    fn wait_for_names_a_window_and_has_a_timeout() {
        let ComputerCommand::Call(_, Call::Act(steps, _)) =
            parse(r#"act {"actions": [{"key": "Super+T"}, {"wait_for": {"window": "foot"}}]}"#).unwrap()
        else {
            panic!("not act")
        };
        assert_eq!(steps[1], Step::WaitFor { window: "foot".into(), timeout: 10_000 });
        assert!(parse(r#"act {"actions": [{"wait_for": {"window": "x", "timeout": 99000}}]}"#).is_err());
    }

    #[test]
    fn stop_is_text_but_consent_is_not() {
        assert_eq!(parse("stop"), Ok(ComputerCommand::StopAll));
        assert_eq!(parse("check"), Ok(ComputerCommand::Call(AgentId::default(), Call::Check)));
        assert!(parse("stop now").is_err());
        // Only the notification's buttons give consent: an agent cannot.
        assert!(parse("consent").is_err());
        assert!(parse("allow").is_err());
        assert!(parse(&format!("as {WIZARD} consent")).is_err());
        assert!(parse(&format!("as {WIZARD} allow")).is_err());
    }

    const WIZARD: &str = "0123456789abcdef0123456789abcdef";
    const OTHER: &str = "fedcba9876543210fedcba9876543210";

    fn agent_id(text: &str) -> AgentId {
        AgentId::new(text).unwrap()
    }

    #[test]
    fn a_registered_agent_commands_by_its_id() {
        assert_eq!(
            parse(&format!(r#"register {{"id": "{WIZARD}", "name": "Claude Code"}}"#)),
            Ok(ComputerCommand::Register(agent_id(WIZARD), "Claude Code".into()))
        );
        assert!(parse(r#"register {"id": "", "name": "Claude Code"}"#).is_err());
        assert!(parse("register").is_err());
        assert_eq!(parse(&format!("as {WIZARD} check")), Ok(ComputerCommand::Call(agent_id(WIZARD), Call::Check)));
        // Its own stop is not everyone's.
        assert_eq!(parse(&format!("as {WIZARD} stop")), Ok(ComputerCommand::Call(agent_id(WIZARD), Call::Stop)));
        let ComputerCommand::Call(agent, Call::Act(steps, _)) =
            parse(&format!(r#"as {WIZARD} act {{"actions": [{{"type": "as  is"}}]}}"#)).unwrap()
        else {
            panic!("not act")
        };
        assert_eq!((agent, steps), (agent_id(WIZARD), vec![Step::Type("as  is".into())]));
        assert!(parse("as observe").is_err());
        assert!(parse(&format!("as {WIZARD}")).is_err());
    }

    /// Two registered agents, both waiting for an answer.
    fn two_asking() -> Agents {
        let mut agents = Agents::default();
        for (number, (agent, name)) in [(WIZARD, "Wizard"), (OTHER, "Codex")].into_iter().enumerate() {
            agents.register(agent_id(agent), name, number as u64).unwrap();
            let known = agents.get_mut(&agent_id(agent)).unwrap();
            known.consent = Consent::Asking(number as u32);
            known.waiting.push((number as u64, Call::Check));
        }
        agents
    }

    #[test]
    fn an_answer_and_a_stop_are_for_one_agent() {
        let mut agents = two_asking();
        assert_eq!(agents.asking(1), Some(agent_id(OTHER)));
        assert_eq!(agents.answer(&agent_id(WIZARD), true), [(0, Call::Check)]);
        assert_eq!(agents.get(&agent_id(WIZARD)).unwrap().consent, Consent::Allowed);
        assert_eq!(agents.get(&agent_id(OTHER)).unwrap().consent, Consent::Asking(1));
        assert_eq!(agents.get(&AgentId::default()).unwrap().consent, Consent::Unasked);
        assert_eq!(agents.answer(&agent_id(OTHER), true).len(), 1);
        assert_eq!(agents.stop(&agent_id(WIZARD)), (vec![], None));
        assert_eq!(agents.get(&agent_id(WIZARD)).unwrap().consent, Consent::Unasked);
        assert_eq!(agents.get(&agent_id(OTHER)).unwrap().consent, Consent::Allowed);
        // Stopped while it is asked about: its calls and its notification end.
        assert_eq!(two_asking().stop(&agent_id(OTHER)), (vec![(1, Call::Check)], Some(1)));
    }

    #[test]
    fn a_refusal_holds_for_a_new_process_with_the_same_name() {
        let mut agents = two_asking();
        agents.answer(&agent_id(WIZARD), false);
        assert_eq!(agents.get(&agent_id(OTHER)).unwrap().consent, Consent::Asking(1));
        // Nor does the agent clear it by stopping.
        agents.stop(&agent_id(WIZARD));
        assert!(matches!(agents.get(&agent_id(WIZARD)).unwrap().consent, Consent::Refused(_)));
        let (again, unrelated) = ("a".repeat(32), "b".repeat(32));
        agents.register(agent_id(&again), "Wizard", 2).unwrap();
        assert!(matches!(agents.get(&agent_id(&again)).unwrap().consent, Consent::Refused(_)));
        agents.register(agent_id(&unrelated), "Claude Code", 3).unwrap();
        assert_eq!(agents.get(&agent_id(&unrelated)).unwrap().consent, Consent::Unasked);
    }

    #[test]
    fn an_id_is_registered_once_and_there_is_room_for_so_many() {
        let mut agents = Agents::default();
        agents.register(agent_id(WIZARD), "Wizard", 0).unwrap();
        assert!(agents.register(agent_id(WIZARD), "Codex", 1).is_err());
        for number in 1..AGENTS_MAX {
            agents.register(agent_id(&format!("{number:032x}")), "Codex", number as u64).unwrap();
        }
        assert!(agents.register(agent_id(OTHER), "Codex", 99).unwrap_err().contains("32 agents"));
    }

    #[test]
    fn agents_with_the_same_name_show_different_sessions() {
        let mut agents = Agents::default();
        let ids = [WIZARD.to_string(), format!("0123{}", "a".repeat(28)), format!("0123a{}", "b".repeat(27))];
        for (number, known) in ids.iter().enumerate() {
            agents.register(agent_id(known), "Claude Code", number as u64).unwrap();
        }
        let sessions: Vec<&str> = agents.list.iter().map(|known| known.session.as_str()).collect();
        assert_eq!(sessions, ["", "0123", "0123a", "0123ab"]);
    }

    #[test]
    fn a_check_keeps_the_turn_from_other_agents_for_a_while() {
        let mut computer = Computer::default();
        assert_eq!(computer.reserved_from(&agent_id(OTHER)), None);
        computer.reserved = Some((agent_id(WIZARD), Instant::now() + RESERVED_FOR));
        assert_eq!(computer.reserved_from(&agent_id(WIZARD)), None);
        assert!(computer.reserved_from(&agent_id(OTHER)).is_some());
        computer.reserved = Some((agent_id(WIZARD), Instant::now()));
        assert_eq!(computer.reserved_from(&agent_id(OTHER)), None);
    }

    #[test]
    fn a_name_is_shown_as_one_short_plain_line() {
        assert_eq!(shown_name("Claude Code"), "Claude Code");
        assert_eq!(shown_name("  <b>Two</b>\n lines\u{202e}"), "bTwo/b lines");
        assert_eq!(shown_name("\u{200b} \n"), "Unnamed agent");
        assert_eq!(shown_name(&"n".repeat(100)).chars().count(), NAME_MAX + 1);
    }

    #[test]
    fn the_seat_is_made_on_demand_unless_configured() {
        assert!(!ComputerConfig::default().seat);
        let config: ComputerConfig = toml::from_str("seat = true").unwrap();
        assert!(config.seat);
    }

    #[test]
    fn a_drag_moves_in_steps_between_press_and_release() {
        let inputs =
            Step::Drag { from: (0.0, 0.0), target: (80.0, 0.0), button: Button::Left, modifiers: vec![] }.inputs();
        assert_eq!(inputs.first(), Some(&Inject::Pointer(0.0, 0.0)));
        assert_eq!(inputs[1], Inject::Button { button: crate::inject::BTN_LEFT, pressed: true });
        assert_eq!(inputs[2], Inject::Pointer(10.0, 0.0));
        assert_eq!(inputs.last(), Some(&Inject::Button { button: crate::inject::BTN_LEFT, pressed: false }));
    }

    #[test]
    fn modifiers_are_held_around_the_pointer_action_after_it_moves() {
        let ComputerCommand::Call(_, Call::Act(steps, _)) = parse(
            r#"act {"actions": [{"click": {"x": 5, "y": 6, "modifiers": ["shift", "ctrl"]}},
                {"drag": {"from": [0, 0], "to": [8, 0], "button": "middle", "modifiers": ["alt"]}}]}"#,
        )
        .unwrap() else {
            panic!("not act")
        };
        let hold = |key: &str, pressed| Inject::HoldKey { key: key.into(), pressed };
        assert_eq!(
            steps[0].inputs(),
            vec![
                Inject::Pointer(5.0, 6.0),
                hold("shift", true),
                hold("ctrl", true),
                Inject::Click { position: None, button: crate::inject::BTN_LEFT },
                hold("ctrl", false),
                hold("shift", false),
            ]
        );
        let drag = steps[1].inputs();
        assert_eq!(
            drag[..3],
            [
                Inject::Pointer(0.0, 0.0),
                hold("alt", true),
                Inject::Button { button: crate::inject::BTN_MIDDLE, pressed: true },
            ]
        );
        assert_eq!(
            drag[drag.len() - 2..],
            [Inject::Button { button: crate::inject::BTN_MIDDLE, pressed: false }, hold("alt", false),]
        );
        let unknown = parse(r#"act {"actions": [{"click": {"x": 1, "y": 1, "modifiers": ["hyper"]}}]}"#);
        assert!(unknown.unwrap_err().contains("not a modifier"));
    }

    #[test]
    fn clicks_count_and_take_any_button() {
        let ComputerCommand::Call(_, Call::Act(steps, _)) = parse(
            r#"act {"actions": [{"triple_click": {"x": 1, "y": 2}},
                {"double_click": {"x": 1, "y": 2, "button": "right"}}]}"#,
        )
        .unwrap() else {
            panic!("not act")
        };
        let clicks = |inputs: Vec<Inject>, button| {
            inputs.iter().filter(|input| **input == Inject::Click { position: None, button }).count()
        };
        assert_eq!(clicks(steps[0].inputs(), crate::inject::BTN_LEFT), 3);
        assert_eq!(clicks(steps[1].inputs(), crate::inject::BTN_RIGHT), 2);
    }

    #[test]
    fn a_button_and_a_key_can_be_held() {
        let ComputerCommand::Call(_, Call::Act(steps, _)) = parse(
            r#"act {"actions": [{"mouse_down": {"x": 1, "y": 2, "modifiers": ["alt"]}}, {"move": {"x": 50, "y": 2}},
                {"mouse_up": {}}, {"hold_key": {"key": "super+d", "ms": 600}},
                {"scroll": {"x": 1, "y": 2, "notches": 3, "horizontal": true}}]}"#,
        )
        .unwrap() else {
            panic!("not act")
        };
        assert_eq!(steps[0].inputs().last(), Some(&Inject::Button { button: crate::inject::BTN_LEFT, pressed: true }));
        // `computer_next` releases the modifiers recorded for the held button.
        assert_eq!(steps[2].inputs(), vec![Inject::Button { button: crate::inject::BTN_LEFT, pressed: false }]);
        assert_eq!(steps[3].inputs(), vec![Inject::Key { combo: "super+d".into(), hold: Some(600) }]);
        assert_eq!(steps[3].longest(), 600);
        assert_eq!(steps[4].inputs()[1], Inject::Scroll { notches: 3.0, horizontal: true });
        assert!(parse(r#"act {"actions": [{"hold_key": {"key": "a", "ms": 99000}}]}"#).unwrap_err().contains("longer"));
    }

    #[test]
    fn pictures_fit_without_growing() {
        assert_eq!(fit((2560, 1600), (1280, 800)), (1280, 800));
        assert_eq!(fit((1920, 1080), (1280, 800)), (1280, 720));
        assert_eq!(fit((800, 600), (1280, 800)), (800, 600));
    }

    #[test]
    fn an_encoded_picture_is_a_png_of_the_fitted_size() {
        let picture = encode(vec![90; 1920 * 1080 * 4], 1920, 1080, (1280, 800)).unwrap();
        assert_eq!((picture["width"].as_u64(), picture["height"].as_u64()), (Some(1280), Some(720)));
        let png = base64::engine::general_purpose::STANDARD.decode(picture["data"].as_str().unwrap()).unwrap();
        assert!(png.starts_with(b"\x89PNG"));
    }
}
