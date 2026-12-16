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

use std::{
    collections::{BTreeSet, VecDeque},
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
    utils::{Buffer, Rectangle},
    wayland::compositor::{BufferAssignment, Damage, SurfaceAttributes, with_states},
};

use crate::{Tileception, inject::Inject};

/// How long nothing may change before the screen counts as settled.
const QUIET: Duration = Duration::from_millis(150);
/// The least time given to a program to start answering an action.
const FIRST_LOOK: Duration = Duration::from_millis(60);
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

/// The `[computer]` section of the config.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ComputerConfig {
    /// Make the agent's pointer and keyboard at login, not when an agent
    /// first acts: programs only take them if they start after they exist.
    pub seat: bool,
}

/// `tileception msg computer ...`.
#[derive(Debug, Clone, PartialEq)]
pub enum ComputerCommand {
    Observe(Look),
    Act(Vec<Step>, Look),
    /// Whether an agent may act now, for what it does outside the
    /// compositor: asks the person like any other command, and fails while
    /// the screen is locked.
    Check,
    /// Stops the actions running and takes the permission back.
    Stop,
    /// The person's answer to computer use, from its notification's buttons
    /// (not available as text, so an agent cannot give it itself).
    Consent(bool),
}

/// Whether the person lets agents use this session.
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

/// One action, in screen coordinates (logical pixels).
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
    },
    DoubleClick {
        #[serde(rename = "x")]
        x_pos: f64,
        #[serde(rename = "y")]
        y_pos: f64,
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
    },
    Scroll {
        #[serde(rename = "x")]
        x_pos: f64,
        #[serde(rename = "y")]
        y_pos: f64,
        notches: f64,
    },
    /// Text typed as keys.
    Type(String),
    /// A key or combination such as `Return` or `ctrl+s`.
    Key(String),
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
    fn code(self) -> u32 {
        match self {
            Button::Left => crate::inject::BTN_LEFT,
            Button::Right => crate::inject::BTN_RIGHT,
            Button::Middle => crate::inject::BTN_MIDDLE,
        }
    }
}

/// `computer observe [JSON]` or `computer act JSON`.
pub fn parse(rest: &str) -> Result<ComputerCommand, String> {
    let (verb, json) = rest.trim().split_once(char::is_whitespace).unwrap_or((rest.trim(), ""));
    let json = json.trim();
    match verb {
        "observe" => {
            let look = if json.is_empty() { Look::default() } else { look_from(json)? };
            Ok(ComputerCommand::Observe(look))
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
            Ok(ComputerCommand::Act(act.actions, act.look))
        }
        "check" if json.is_empty() => Ok(ComputerCommand::Check),
        "stop" if json.is_empty() => Ok(ComputerCommand::Stop),
        _ => Err("computer takes \"observe [JSON]\", \"act JSON\", \"check\" or \"stop\"".into()),
    }
}

fn look_from(json: &str) -> Result<Look, String> {
    let look: Look = serde_json::from_str(json).map_err(|error| format!("computer observe: {error}"))?;
    if look.max.0 < 64 || look.max.1 < 64 {
        return Err("computer observe: max must be at least 64x64".into());
    }
    Ok(look)
}

impl Step {
    /// The pretend input this step is, in order; `Wait` is none.
    fn inputs(&self) -> Vec<Inject> {
        let click = |position, button: Button| Inject::Click { position, button: button.code() };
        match self {
            Step::Click { x_pos, y_pos, button } => vec![click(Some((*x_pos, *y_pos)), *button)],
            Step::DoubleClick { x_pos, y_pos } => {
                vec![click(Some((*x_pos, *y_pos)), Button::Left), click(None, Button::Left)]
            }
            Step::Move { x_pos, y_pos } => vec![Inject::Pointer(*x_pos, *y_pos)],
            Step::Drag { from, target } => {
                let mut inputs = vec![
                    Inject::Pointer(from.0, from.1),
                    Inject::Button { button: crate::inject::BTN_LEFT, pressed: true },
                ];
                // In steps, as a hand moves: programs start a drag past a threshold.
                for step in 1..=8 {
                    let along = f64::from(step) / 8.0;
                    inputs.push(Inject::Pointer(
                        from.0 + (target.0 - from.0) * along,
                        from.1 + (target.1 - from.1) * along,
                    ));
                }
                inputs.push(Inject::Button { button: crate::inject::BTN_LEFT, pressed: false });
                inputs
            }
            Step::Scroll { x_pos, y_pos, notches } => vec![Inject::Pointer(*x_pos, *y_pos), Inject::Scroll(*notches)],
            Step::Type(text) => vec![Inject::Type(text.clone())],
            Step::Key(combo) => vec![Inject::Key { combo: combo.replace(' ', ""), hold: None }],
            Step::Wait(_) | Step::WaitFor { .. } | Step::Settle(_) => Vec::new(),
        }
    }

    /// The longest this step may wait, in milliseconds.
    fn longest(&self) -> u64 {
        match self {
            Step::Wait(millis) | Step::WaitFor { timeout: millis, .. } => *millis,
            _ => 0,
        }
    }
}

/// Computer use's part of the compositor's state.
pub struct Computer {
    /// When a window last drew more than [`SMALL_CHANGE`].
    changed: Instant,
    run: Option<Run>,
    /// Observations whose picture is not sent yet. One taken out of here,
    /// as the screen locks or the person stops the agent, is never sent.
    observing: BTreeSet<u64>,
    /// Pictures encoded off the compositor thread come back here.
    encoded: Option<(channel::Sender<Encoded>, RegistrationToken)>,
    /// The agent's own pointer and keyboard (`computer_seat.rs`).
    pub(crate) seat: Option<crate::computer_seat::AgentSeat>,
    consent: Consent,
    /// Calls waiting for the person's answer.
    waiting: Vec<(u64, ComputerCommand)>,
}

impl Default for Computer {
    fn default() -> Self {
        Computer {
            changed: Instant::now(),
            run: None,
            observing: BTreeSet::new(),
            encoded: None,
            seat: None,
            consent: Consent::default(),
            waiting: Vec::new(),
        }
    }
}

/// An `act` being carried out.
struct Run {
    request: u64,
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
            ComputerCommand::Stop => {
                self.computer_cancel("stopped by the person");
                for (request, _) in std::mem::take(&mut self.computer.waiting) {
                    self.reply_later(request, Err("stopped by the person".into()));
                }
                if let Consent::Asking(notification) = self.computer.consent {
                    self.close_local_notification(notification);
                }
                // Asked again next time.
                self.computer.consent = Consent::Unasked;
                self.schedule_render();
                Ok("stopped\n".into())
            }
            ComputerCommand::Consent(allowed) => {
                self.computer.consent = if allowed { Consent::Allowed } else { Consent::Refused(Instant::now()) };
                // The bar shows the agent may use the screen.
                self.schedule_render();
                for (request, waiting) in std::mem::take(&mut self.computer.waiting) {
                    if !self.reply_awaited(request) {
                        continue;
                    }
                    if allowed {
                        let _ = self.computer_start(request, waiting, false);
                    } else {
                        self.reply_later(request, Err("the person did not allow computer use".into()));
                    }
                }
                Ok(String::new())
            }
            command => {
                let request = self.ipc.next_request();
                let real = self.computer_real();
                match self.computer.consent {
                    _ if !real => {}
                    Consent::Allowed => {}
                    Consent::Refused(when) if when.elapsed() < REFUSED_FOR => {
                        return Err("the person did not allow computer use; try again later".into());
                    }
                    asked => {
                        // Asked once, for as long as the notification shows.
                        let showing = matches!(asked, Consent::Asking(shown) if self.local_notification_shows(shown));
                        if !showing {
                            self.ask_consent();
                        }
                        // Those that timed out wait no longer.
                        let mut waiting = std::mem::take(&mut self.computer.waiting);
                        waiting.retain(|(request, _)| self.reply_awaited(*request));
                        waiting.push((request, command.clone()));
                        self.computer.waiting = waiting;
                        self.defer_reply_for(request, CONSENT_WAIT + budget(&command), "the person did not answer");
                        return Ok(String::new());
                    }
                }
                self.computer_start(request, command, true)
            }
        }
    }

    /// Ends the actions running and the observations not sent yet.
    fn computer_cancel(&mut self, reason: &str) {
        if let Some(run) = self.computer.run.take() {
            let (done, total) = (run.done, run.total);
            self.reply_later(run.request, Err(format!("{reason}, after {done} of {total} actions")));
        }
        for request in std::mem::take(&mut self.computer.observing) {
            self.reply_later(request, Err(reason.into()));
        }
    }

    /// The screen locked: it is the person's, so an agent sees none of it,
    /// not even in an answer already on its way.
    pub(crate) fn computer_lock_changed(&mut self) {
        if self.is_locked() {
            self.computer_cancel("the screen locked");
        }
    }

    /// The person closed a notification without choosing: closing the
    /// question about computer use refuses it, so nothing keeps waiting.
    pub(crate) fn computer_prompt_closed(&mut self, notification: u32) {
        if self.computer.consent == Consent::Asking(notification) {
            let _ = self.computer(ComputerCommand::Consent(false));
        }
    }

    /// Whether a person may be at this screen: a real session, or an
    /// instance started with `TILECEPTION_COMPUTER_ASK=1`. Only then is the
    /// person asked first, and only then do refused actions (`Reach::Not`)
    /// stop instead of falling back to `inject`.
    fn computer_real(&self) -> bool {
        (self.headless.is_none() && !self.nested) || std::env::var_os("TILECEPTION_COMPUTER_ASK").is_some()
    }

    /// Whether an agent may use the screen now, or is using it: the bar
    /// then offers to stop it.
    pub(crate) fn computer_in_control(&self) -> bool {
        self.computer.consent == Consent::Allowed || self.computer.run.is_some()
    }

    /// Asks the person, in a notification, whether an agent may use the session.
    fn ask_consent(&mut self) {
        use crate::commands::Command;
        let notification = self.notify_locally_with(
            "An agent wants to use your computer",
            "It can see your screen and click and type anywhere. In your windows it has its own \
             pointer and keyboard; in Tileception's panels and shortcuts, and in apps that only take \
             one mouse and keyboard, it uses yours. This lasts until you log out or click Stop agent \
             in the bar.",
            tileception_notify::Urgency::Critical,
            vec![
                ("Allow", Some(Command::Computer(ComputerCommand::Consent(true)))),
                ("Don't allow", Some(Command::Computer(ComputerCommand::Consent(false)))),
            ],
        );
        self.computer.consent = Consent::Asking(notification);
    }

    /// Starts an observation or actions for `request`. `now` while the
    /// command is being handled: then the answer is returned, and a later
    /// one is deferred; otherwise it is sent.
    fn computer_start(&mut self, request: u64, command: ComputerCommand, now: bool) -> Result<String, String> {
        let answer = |state: &mut Self, answer: Result<String, String>| {
            if now {
                answer
            } else {
                state.reply_later(request, answer);
                Ok(String::new())
            }
        };
        match command {
            ComputerCommand::Observe(look) => {
                if let Some(observed) = self.observe(request, &look, json!({})) {
                    return answer(self, observed);
                }
                if now {
                    self.defer_reply_for(request, crate::capture::SCREENSHOT_WAIT, "the screen was not drawn in time");
                }
                Ok(String::new())
            }
            ComputerCommand::Act(steps, look) => {
                if self.computer.run.as_ref().is_some_and(|run| self.reply_awaited(run.request)) {
                    return answer(self, Err("computer act: the actions before these are still running".into()));
                }
                let budget = budget(&ComputerCommand::Act(steps.clone(), look.clone()));
                let started = Instant::now();
                self.computer.run = Some(Run {
                    request,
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
                });
                // From the event loop: the reply can only be sent once this
                // command has returned, and the first action may fail.
                let inserted = self.loop_handle.insert_source(Timer::immediate(), |_, _, state| {
                    state.computer_next();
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
            ComputerCommand::Check => {
                let allowed = if self.is_locked() { Err("the screen is locked".into()) } else { Ok("ok\n".into()) };
                answer(self, allowed)
            }
            ComputerCommand::Stop | ComputerCommand::Consent(_) => Ok(String::new()),
        }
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
            let run = self.computer.run.take().expect("checked above");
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
            if let Some(answer) = self.observe(run.request, &run.look, report) {
                self.reply_later(run.request, answer);
            }
            return;
        };
        let now = Instant::now();
        run.acted = now;
        run.earliest = now + FIRST_LOOK;
        if let Step::Wait(millis) = step {
            run.earliest = now + Duration::from_millis(millis);
        }
        run.current = Some(step.clone());
        let pretend = !self.computer_real();
        for input in step.inputs() {
            let reached = self.computer_input(&input);
            let failed = match reached {
                crate::computer_seat::Reach::Done => None,
                crate::computer_seat::Reach::Shared => {
                    if let Some(run) = self.computer.run.as_mut() {
                        run.shared += 1;
                    }
                    None
                }
                // Headless or nested, nobody else uses the person's seat.
                crate::computer_seat::Reach::Not(_) if pretend => self.inject(input).err(),
                crate::computer_seat::Reach::Not(why) => Some(why),
            };
            if let Some(why) = failed {
                if let Some(run) = self.computer.run.as_mut() {
                    run.stopped = Some(format!("the next action was not done: {why}"));
                    run.steps.clear();
                }
                // Straight on to the observation, without waiting.
                self.computer_next();
                return;
            }
        }
        let watch = self.computer_watch();
        if let Some(run) = self.computer.run.as_mut() {
            run.watch = watch;
        }
        self.schedule_render();
        let timer = Timer::from_duration(POLL);
        let inserted = self.loop_handle.insert_source(timer, |_, _, state| {
            if state.computer_waited() { TimeoutAction::Drop } else { TimeoutAction::ToDuration(POLL) }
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
            self.computer.run = None;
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
    fn observe(&mut self, request: u64, look: &Look, mut report: Value) -> Option<Result<String, String>> {
        if self.is_locked() {
            return Some(Err("the screen is locked".into()));
        }
        let screen = self.output_rect();
        report["screen"] = json!({ "width": screen.w.round(), "height": screen.h.round() });
        let pointer = self.computer_pointer().unwrap_or(self.pointer);
        report["pointer"] = json!([pointer.x.round(), pointer.y.round()]);
        report["windows"] = self.window_report();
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
        observing.retain(|request| self.reply_awaited(*request));
        observing.insert(request);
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
        if !self.computer.observing.contains(&capture.request) {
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
                        && state.computer.observing.remove(&request)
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
fn budget(command: &ComputerCommand) -> Duration {
    match command {
        ComputerCommand::Act(steps, _) => {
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
        let ComputerCommand::Act(steps, look) = command else { panic!("not act") };
        assert_eq!(steps.len(), 6);
        assert_eq!(steps[0], Step::Click { x_pos: 10.0, y_pos: 20.0, button: Button::Left });
        assert_eq!(steps[1], Step::Type("hello".into()));
        assert_eq!(steps[3], Step::Wait(500));
        assert_eq!(steps[4], Step::Click { x_pos: 1.0, y_pos: 2.0, button: Button::Right });
        assert_eq!(look.max, (1024, 768));
        assert!(look.image);
    }

    #[test]
    fn observe_defaults_to_a_picture_that_fits_agents() {
        assert_eq!(parse("observe"), Ok(ComputerCommand::Observe(Look::default())));
        let ComputerCommand::Observe(look) = parse(r#"observe {"region": [0, 0, 200, 100], "image": false}"#).unwrap()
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
        let ComputerCommand::Act(steps, _) =
            parse(r#"act {"actions": [{"key": "Super+T"}, {"wait_for": {"window": "foot"}}]}"#).unwrap()
        else {
            panic!("not act")
        };
        assert_eq!(steps[1], Step::WaitFor { window: "foot".into(), timeout: 10_000 });
        assert!(parse(r#"act {"actions": [{"wait_for": {"window": "x", "timeout": 99000}}]}"#).is_err());
    }

    #[test]
    fn stop_is_text_but_consent_is_not() {
        assert_eq!(parse("stop"), Ok(ComputerCommand::Stop));
        assert_eq!(parse("check"), Ok(ComputerCommand::Check));
        assert!(parse("stop now").is_err());
        // Only the notification's buttons give consent: an agent cannot.
        assert!(parse("consent").is_err());
        assert!(parse("allow").is_err());
    }

    #[test]
    fn the_seat_is_made_on_demand_unless_configured() {
        assert!(!ComputerConfig::default().seat);
        let config: ComputerConfig = toml::from_str("seat = true").unwrap();
        assert!(config.seat);
    }

    #[test]
    fn a_drag_moves_in_steps_between_press_and_release() {
        let inputs = Step::Drag { from: (0.0, 0.0), target: (80.0, 0.0) }.inputs();
        assert_eq!(inputs.first(), Some(&Inject::Pointer(0.0, 0.0)));
        assert_eq!(inputs[1], Inject::Button { button: crate::inject::BTN_LEFT, pressed: true });
        assert_eq!(inputs[2], Inject::Pointer(10.0, 0.0));
        assert_eq!(inputs.last(), Some(&Inject::Button { button: crate::inject::BTN_LEFT, pressed: false }));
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
