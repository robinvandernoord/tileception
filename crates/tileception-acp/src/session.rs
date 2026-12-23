//! One running agent: newline-delimited JSON-RPC over the child's stdio.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, PipeReader, PipeWriter, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::thread;
use std::time::Duration;

use base64::Engine as _;
use serde_json::{Value, json};

use crate::{
    Action, Agent, AgentCommand, Choice, Emit, Env, EnvVar, Event, FieldKind, FileOp, FormChoice, FormField, Image,
    Login, LoginHow, McpServer, OptionValue, Request, SessionOption, Status, install, pipe::Pipe,
};

/// The protocol version spoken here.
const PROTOCOL_VERSION: u64 = 1;
/// The agent wants a login first.
const AUTH_REQUIRED: i64 = -32000;
const METHOD_NOT_FOUND: i64 = -32601;
const INTERNAL_ERROR: i64 = -32603;
/// The id given to an agent's model list from before session options.
const LEGACY_MODEL: &str = "model";
/// The id given to the mode list from before session options.
const LEGACY_MODE: &str = "mode";

enum Msg {
    User(Request),
    /// A message from the agent program started as this generation.
    Line(u64, Value),
    Closed(u64),
    Stop,
}

/// The agent program while it runs, for the session to kill and the worker to
/// reap. Lock it only briefly: dropping the session takes it on the main thread.
type Running = Arc<Mutex<Option<Child>>>;

/// How often to look whether an agent that closed its output has exited.
const EXIT_POLL: Duration = Duration::from_millis(20);

/// Talks to the agent through a worker thread; dropping it stops the agent.
pub struct Session {
    messages: mpsc::Sender<Msg>,
    child: Running,
    /// Cleared on drop, so a stopping worker reports nothing more.
    alive: Arc<AtomicBool>,
    /// Closes with the session, which ends what its threads wait for.
    _open: Option<PipeWriter>,
}

impl Session {
    /// Starts `agent` in `cwd`. `context` goes along with the first prompt,
    /// telling the agent what it is helping with.
    /// `env` is set for the agent program on top of the compositor's own,
    /// such as the session's `TILECEPTION_SOCKET`. `servers` are the tool
    /// servers every conversation gets.
    pub fn start(
        agent: Agent,
        cwd: PathBuf,
        context: String,
        env: Env,
        servers: Vec<McpServer>,
        emit: Emit,
    ) -> Session {
        Self::launch(agent.name.clone(), Source::Registry(Box::new(agent)), cwd, context, env, servers, emit)
    }

    /// Starts an agent program directly (tests, and agents already installed).
    pub fn start_program(
        name: String,
        program: install::Program,
        cwd: PathBuf,
        context: String,
        env: Env,
        servers: Vec<McpServer>,
        emit: Emit,
    ) -> Session {
        Self::launch(name, Source::Program(program), cwd, context, env, servers, emit)
    }

    fn launch(
        name: String,
        source: Source,
        cwd: PathBuf,
        context: String,
        env: Env,
        servers: Vec<McpServer>,
        emit: Emit,
    ) -> Session {
        let (messages, incoming) = mpsc::channel();
        let sender = messages.clone();
        let child = Running::default();
        let alive = Arc::new(AtomicBool::new(true));
        let emit: Emit = {
            let alive = alive.clone();
            Arc::new(move |event| {
                if alive.load(Ordering::Acquire) {
                    emit(event);
                }
            })
        };
        let (running, working) = (child.clone(), alive.clone());
        // Without it the worker reports that the agent cannot start.
        let (session, open) = std::io::pipe().ok().unzip();
        let started = thread::Builder::new().name("tileception-acp".into()).spawn(move || {
            let mut worker = Worker::new(name, source, cwd, context, env, emit.clone(), working);
            worker.child = running;
            worker.session_open = session.map(Arc::new);
            worker.servers = servers;
            if let Err(error) = worker.run(&sender, &incoming) {
                emit(Event::Status(Status::Failed(error)));
            }
            worker.stop();
        });
        if let Err(error) = started {
            tracing::error!("could not start the agent thread: {error}");
        }
        Session { messages, child, alive, _open: open }
    }

    pub fn send(&self, request: Request) {
        let _ = self.messages.send(Msg::User(request));
    }
}

impl Drop for Session {
    /// Kills the agent without waiting for the worker: it may be downloading
    /// for minutes or writing to an agent that no longer reads, and the
    /// compositor must not stall meanwhile. Such a write ends as `_open` closes,
    /// even if a program behind the agent still holds the pipe; the worker
    /// then reaps the agent.
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Release);
        let _ = self.messages.send(Msg::Stop);
        if let Some(child) = lock(&self.child).as_mut() {
            let _ = child.kill();
        }
    }
}

fn lock(child: &Mutex<Option<Child>>) -> std::sync::MutexGuard<'_, Option<Child>> {
    child.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What a response we wait for belongs to.
#[allow(clippy::min_ident_chars, reason = "preserve existing enum fields")]
enum Pending {
    Initialize,
    NewSession,
    Authenticate,
    Prompt,
    SetOption { id: String, value: String },
}

/// Where the agent program comes from.
enum Source {
    Registry(Box<Agent>),
    Program(install::Program),
}

struct Worker {
    name: String,
    source: Option<Source>,
    cwd: PathBuf,
    context: Option<String>,
    emit: Emit,
    child: Running,
    /// Cleared once the session is dropped.
    alive: Arc<AtomicBool>,
    /// Hangs up once the session is dropped.
    session_open: Option<Arc<PipeReader>>,
    stdin: Option<Pipe<ChildStdin>>,
    program: Option<install::Program>,
    /// Counts restarts, so a stopped program's last words are not mistaken
    /// for the new one's.
    generation: u64,
    /// Variables from an environment login, for every start from then on.
    login_env: std::collections::BTreeMap<String, String>,
    /// Variables from the compositor for every start of the agent.
    session_env: Env,
    /// Tool servers for every new session.
    servers: Vec<McpServer>,
    sender: Option<mpsc::Sender<Msg>>,
    /// Sent along with the first prompt of every session.
    context_text: Option<String>,
    /// The agent lists its models the old way (`session/set_model`).
    legacy_model: bool,
    legacy_mode: bool,
    failed_settings: std::collections::HashSet<String>,
    required_mode: Option<(String, String)>,
    options: Vec<SessionOption>,
    next_id: u64,
    pending: HashMap<u64, Pending>,
    logins: Vec<Login>,
    session: Option<String>,
    /// A prompt typed before the session was ready.
    queued: Option<(String, Vec<Image>)>,
    /// Permission requests not yet answered, to cancel on Cancel.
    asking: Vec<Value>,
    /// Forms not yet answered, to cancel on Cancel.
    forms: Vec<Value>,
    /// The agent's message being written now, when it names them: the next
    /// one starts a new paragraph instead of running on.
    message_id: Option<String>,
    /// The last lines the agent wrote to stderr, for errors.
    stderr: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
}

impl Worker {
    fn new(
        name: String,
        source: Source,
        cwd: PathBuf,
        context: String,
        session_env: Env,
        emit: Emit,
        alive: Arc<AtomicBool>,
    ) -> Self {
        Self {
            session_env,
            servers: Vec::new(),
            name,
            source: Some(source),
            cwd,
            context: Some(context.clone()).filter(|context| !context.is_empty()),
            context_text: Some(context).filter(|context| !context.is_empty()),
            emit,
            child: Running::default(),
            alive,
            session_open: None,
            stdin: None,
            program: None,
            generation: 0,
            login_env: Default::default(),
            sender: None,
            legacy_model: false,
            legacy_mode: false,
            failed_settings: Default::default(),
            required_mode: None,
            options: Vec::new(),
            next_id: 1,
            pending: HashMap::new(),
            logins: Vec::new(),
            session: None,
            queued: None,
            asking: Vec::new(),
            forms: Vec::new(),
            message_id: None,
            stderr: Default::default(),
        }
    }

    /// The session was dropped: no agent may start or keep running.
    fn dropped(&self) -> bool {
        !self.alive.load(Ordering::Acquire)
    }

    fn status(&self, status: Status) {
        (self.emit)(Event::Status(status));
    }

    fn run(&mut self, sender: &mpsc::Sender<Msg>, incoming: &mpsc::Receiver<Msg>) -> Result<(), String> {
        self.status(Status::Starting(format!("Starting {}...", self.name)));
        let emit = self.emit.clone();
        let program = match self.source.take() {
            Some(Source::Registry(agent)) => {
                install::program(&agent, &move |text| emit(Event::Status(Status::Starting(text.into()))))?
            }
            Some(Source::Program(program)) => program,
            None => return Err("the agent was already started".into()),
        };
        if self.dropped() {
            return Ok(());
        }
        self.sender = Some(sender.clone());
        self.spawn(&program)?;
        self.program = Some(program);
        self.initialize()?;
        loop {
            let msg = incoming.recv();
            // Stop may be queued behind a lot of the agent's output.
            if self.dropped() {
                return Ok(());
            }
            match msg {
                Ok(Msg::Stop) | Err(_) => return Ok(()),
                Ok(Msg::Closed(generation)) if generation == self.generation => return Err(self.exit_reason()),
                Ok(Msg::Line(generation, message)) if generation == self.generation => self.message(message)?,
                Ok(Msg::Closed(_) | Msg::Line(..)) => {}
                Ok(Msg::User(request)) => self.user(request)?,
            }
        }
    }

    fn initialize(&mut self) -> Result<(), String> {
        self.request(
            "initialize",
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "clientCapabilities": {
                    // Files go through Tileception: it shows diffs, keeps
                    // backups and applies the doctor's permission mode.
                    "fs": { "readTextFile": true, "writeTextFile": true },
                    // The agent's questions show as choices in the panel.
                    "elicitation": { "form": {} },
                    "terminal": false,
                    "auth": { "terminal": true },
                },
                "clientInfo": { "name": "tileception", "title": "Tileception", "version": env!("CARGO_PKG_VERSION") },
            }),
            Pending::Initialize,
        )
    }

    /// Stops the agent program and starts it again, as after a login that
    /// only a fresh start notices.
    fn restart(&mut self) -> Result<(), String> {
        let program = self.program.clone().ok_or("the agent is not running")?;
        self.status(Status::Starting(format!("Restarting {}...", self.name)));
        self.stop();
        self.generation += 1;
        self.pending.clear();
        self.asking.clear();
        self.forms.clear();
        self.failed_settings.clear();
        self.required_mode = None;
        self.queued = None;
        self.session = None;
        self.spawn(&program)?;
        self.initialize()
    }

    fn spawn(&mut self, program: &install::Program) -> Result<(), String> {
        let mut command = Command::new(&program.command);
        command.args(&program.args).current_dir(&self.cwd);
        // What the agent runs is found where the user's shell finds it.
        if let Some(path) = crate::local::path_var() {
            command.env("PATH", path);
        }
        crate::with_env(&mut command, &program.env);
        crate::with_env(&mut command, &self.session_env);
        crate::with_env(&mut command, &self.login_env);
        let session = self.session_open.clone().ok_or("could not open a pipe for the agent")?;
        // Finding the PATH may have taken a while.
        if self.dropped() {
            return Err("the session ended".into());
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| format!("{} could not start: {error}", self.name))?;
        let stdout = child.stdout.take().ok_or("no agent output")?;
        let stderr = child.stderr.take().ok_or("no agent errors")?;
        let stdin = child.stdin.take().ok_or("no agent input")?;
        *lock(&self.child) = Some(child);
        // Dropped while the agent started: there was nothing to kill yet.
        if self.dropped() {
            self.stop();
            return Err("the session ended".into());
        }
        self.stdin = Some(Pipe::to_agent(stdin, session.clone()).map_err(|error| error.to_string())?);
        let stdout = Pipe::from_agent(stdout, session.clone());
        let stderr = Pipe::from_agent(stderr, session);

        let lines = self.sender.clone().ok_or("the agent has no way to answer")?;
        let generation = self.generation;
        thread::Builder::new()
            .name("tileception-acp-read".into())
            .spawn(move || {
                for line in BufReader::new(stdout).lines() {
                    let Ok(line) = line else { break };
                    if line.trim().is_empty() {
                        continue;
                    }
                    match serde_json::from_str::<Value>(&line) {
                        Ok(value) => {
                            if lines.send(Msg::Line(generation, value)).is_err() {
                                return;
                            }
                        }
                        Err(_) => tracing::debug!("agent wrote something that is not JSON: {line}"),
                    }
                }
                let _ = lines.send(Msg::Closed(generation));
            })
            .map_err(|error| error.to_string())?;
        let log = self.stderr.clone();
        let name = self.name.clone();
        thread::Builder::new()
            .name("tileception-acp-log".into())
            .spawn(move || {
                for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                    tracing::debug!("{name}: {line}");
                    let mut log = log.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                    log.push(line);
                    if log.len() > 20 {
                        log.remove(0);
                    }
                }
            })
            .map_err(|error| error.to_string())?;
        Ok(())
    }

    /// Waits for the agent to exit. It may have closed its output and still
    /// run on, so the child stays where a dropped session can kill it.
    fn exit_code(&self) -> Option<i32> {
        while !self.dropped() {
            match lock(&self.child).as_mut()?.try_wait() {
                Ok(Some(status)) => return status.code(),
                Ok(None) => {}
                Err(_) => return None,
            }
            thread::sleep(EXIT_POLL);
        }
        None
    }

    fn exit_reason(&mut self) -> String {
        let code = self.exit_code();
        let log = self.stderr.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let last = log.iter().rev().find(|line| !line.trim().is_empty()).cloned().unwrap_or_default();
        match code {
            Some(code) if !last.is_empty() => format!("{} stopped ({code}): {last}", self.name),
            Some(code) => format!("{} stopped ({code})", self.name),
            None => format!("{} stopped", self.name),
        }
    }

    fn stop(&mut self) {
        self.stdin = None;
        // Taken out first, so the lock is not held while waiting.
        let child = lock(&self.child).take();
        if let Some(mut child) = child {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn write(&mut self, message: &Value) -> Result<(), String> {
        let stdin = self.stdin.as_mut().ok_or("the agent is not running")?;
        let mut line = serde_json::to_string(message).map_err(|error| error.to_string())?;
        line.push('\n');
        stdin
            .write_all(line.as_bytes())
            .and_then(|_| stdin.flush())
            .map_err(|error| format!("the agent stopped listening: {error}"))
    }

    fn request(&mut self, method: &str, params: Value, purpose: Pending) -> Result<(), String> {
        let request_id = self.next_id;
        self.next_id += 1;
        self.pending.insert(request_id, purpose);
        self.write(&json!({ "jsonrpc": "2.0", "id": request_id, "method": method, "params": params }))
    }

    fn notify(&mut self, method: &str, params: Value) -> Result<(), String> {
        self.write(&json!({ "jsonrpc": "2.0", "method": method, "params": params }))
    }

    fn respond(&mut self, request_id: Value, result: Value) -> Result<(), String> {
        self.write(&json!({ "jsonrpc": "2.0", "id": request_id, "result": result }))
    }

    fn respond_error(&mut self, request_id: Value, code: i64, message: &str) -> Result<(), String> {
        self.write(&json!({ "jsonrpc": "2.0", "id": request_id, "error": { "code": code, "message": message } }))
    }

    fn new_session(&mut self) -> Result<(), String> {
        // Every conversation starts by saying what the agent helps with.
        self.context.clone_from(&self.context_text);
        let params = new_session_params(&self.cwd, &self.servers);
        self.request("session/new", params, Pending::NewSession)
    }

    fn prompt(&mut self, text: String, images: Vec<Image>) -> Result<(), String> {
        self.message_id = None;
        // A prompt must use the acknowledged settings, especially permissions.
        if self.pending.values().any(|pending| matches!(pending, Pending::SetOption { .. })) {
            self.queued = Some((text, images));
            return Ok(());
        }
        if self.required_mode.as_ref().is_some_and(|(option_id, _)| self.failed_settings.contains(option_id)) {
            (self.emit)(Event::Note(
                "Message not sent. The agent rejected the permission mode. Resend your message or restart the agent."
                    .into(),
            ));
            (self.emit)(Event::TurnEnded("error".into()));
            return Ok(());
        }
        if let Some((mode_id, wanted)) = &self.required_mode
            && !self.options.iter().any(|option| option.option_id == *mode_id && option.current == *wanted)
        {
            (self.emit)(Event::Note(
                "Message not sent: the agent's permission mode changed or was not confirmed. Retry the message to sync it again, or restart the agent.".into(),
            ));
            (self.emit)(Event::TurnEnded("error".into()));
            return Ok(());
        }
        let Some(session) = self.session.clone() else {
            self.queued = Some((text, images));
            return Ok(());
        };
        let mut blocks = Vec::new();
        if let Some(context) = self.context.take() {
            blocks.push(json!({ "type": "text", "text": context }));
        }
        for image in images {
            let data = base64::engine::general_purpose::STANDARD.encode(&image.data);
            blocks.push(json!({ "type": "image", "mimeType": image.mime, "data": data }));
        }
        blocks.push(json!({ "type": "text", "text": text }));
        self.request("session/prompt", json!({ "sessionId": session, "prompt": blocks }), Pending::Prompt)
    }

    fn user(&mut self, request: Request) -> Result<(), String> {
        match request {
            Request::Context(text) => {
                let context = self.context.get_or_insert_with(String::new);
                if !context.is_empty() {
                    context.push_str("\n\n");
                }
                context.push_str(&text);
            }
            Request::Prompt { text, images } => self.prompt(text, images)?,
            Request::Cancel => {
                // A prompt not sent yet ends here; a sent one when the agent says.
                if self.queued.take().is_some() {
                    (self.emit)(Event::TurnEnded("cancelled".into()));
                }
                if let Some(session) = self.session.clone() {
                    self.notify("session/cancel", json!({ "sessionId": session }))?;
                }
                for request_id in std::mem::take(&mut self.asking) {
                    self.respond(request_id, json!({ "outcome": { "outcome": "cancelled" } }))?;
                }
                for request_id in std::mem::take(&mut self.forms) {
                    self.respond(request_id, json!({ "action": "cancel" }))?;
                }
            }
            Request::Permission { id: request_id, choice } => {
                self.asking.retain(|asked_id| *asked_id != request_id);
                let outcome = match choice {
                    Some(choice) => json!({ "outcome": "selected", "optionId": choice }),
                    None => json!({ "outcome": "cancelled" }),
                };
                self.respond(request_id, json!({ "outcome": outcome }))?;
            }
            Request::Form { id: request_id, answers } => {
                self.forms.retain(|asked_id| *asked_id != request_id);
                let result = match answers {
                    Some(answers) => json!({
                        "action": "accept",
                        "content": answers.into_iter().collect::<serde_json::Map<String, Value>>(),
                    }),
                    None => json!({ "action": "decline" }),
                };
                self.respond(request_id, result)?;
            }
            Request::Login { method, secrets } => {
                match self.logins.iter().find(|login| login.method_id == method).cloned() {
                    Some(Login { how: LoginHow::Terminal(program), .. }) => {
                        self.status(Status::LoggingIn { terminal: true });
                        (self.emit)(Event::Terminal(program));
                    }
                    Some(Login { how: LoginHow::Env(vars), .. }) => {
                        for (var, value) in vars.iter().zip(secrets) {
                            self.login_env.insert(var.name.clone(), value);
                        }
                        self.restart()?;
                    }
                    Some(Login { how, .. }) => {
                        self.status(Status::LoggingIn { terminal: false });
                        let mut params = json!({ "methodId": method });
                        if let (LoginHow::Key, Some(key)) = (how, secrets.into_iter().next()) {
                            params["_meta"] = json!({ "api-key": key });
                        }
                        self.request("authenticate", params, Pending::Authenticate)?;
                    }
                    None => (self.emit)(Event::Note(format!("{method} is not one of the agent's logins"))),
                }
            }
            Request::Retry => self.restart()?,
            Request::RestartEnv(env) => {
                self.session_env.extend(env);
                self.restart()?;
            }
            Request::NewSession => {
                if let Some(session) = self.session.take() {
                    self.notify("session/cancel", json!({ "sessionId": session }))?;
                }
                for request_id in std::mem::take(&mut self.asking) {
                    self.respond(request_id, json!({ "outcome": { "outcome": "cancelled" } }))?;
                }
                for request_id in std::mem::take(&mut self.forms) {
                    self.respond(request_id, json!({ "action": "cancel" }))?;
                }
                self.queued = None;
                self.new_session()?;
            }
            Request::McpServers(servers) => self.servers = servers,
            Request::SetOption { id: option_id, value } => {
                let Some(session) = self.session.clone() else {
                    (self.emit)(Event::Note("The agent is not ready yet.".into()));
                    return Ok(());
                };
                if self
                    .options
                    .iter()
                    .any(|option| option.option_id == option_id && option.category.as_deref() == Some("mode"))
                {
                    self.required_mode = Some((option_id.clone(), value.clone()));
                }
                let pending = Pending::SetOption { id: option_id.clone(), value: value.clone() };
                if self.legacy_model && option_id == LEGACY_MODEL {
                    self.request("session/set_model", json!({ "sessionId": session, "modelId": value }), pending)?;
                } else if self.legacy_mode && option_id == LEGACY_MODE {
                    self.request("session/set_mode", json!({ "sessionId": session, "modeId": value }), pending)?;
                } else {
                    let params = json!({ "sessionId": session, "configId": option_id, "value": value });
                    self.request("session/set_config_option", params, pending)?;
                }
            }
            Request::Reply { id: request_id, result } => match result {
                Ok(value) => self.respond(request_id, value)?,
                Err(message) => self.respond_error(request_id, INTERNAL_ERROR, &message)?,
            },
        }
        Ok(())
    }

    fn message(&mut self, message: Value) -> Result<(), String> {
        let method = message.get("method").and_then(Value::as_str).map(str::to_string);
        let message_id = message.get("id").cloned();
        match (method, message_id) {
            (Some(method), Some(request_id)) => {
                self.agent_request(&method, request_id, message.get("params").cloned().unwrap_or(Value::Null))
            }
            (Some(method), None) => {
                if method == "session/update"
                    && let Some(update) = message.get("params").and_then(|params| params.get("update"))
                {
                    self.update(update);
                }
                Ok(())
            }
            (None, Some(response_id)) => {
                let Some(purpose) = response_id.as_u64().and_then(|request_id| self.pending.remove(&request_id)) else {
                    return Ok(());
                };
                match message.get("error") {
                    Some(error) => self.failed(purpose, error),
                    None => self.answered(purpose, message.get("result").cloned().unwrap_or(Value::Null)),
                }
            }
            (None, None) => Ok(()),
        }
    }

    fn answered(&mut self, purpose: Pending, result: Value) -> Result<(), String> {
        match purpose {
            Pending::Initialize => {
                let version = result.get("protocolVersion").and_then(Value::as_u64).unwrap_or(0);
                if version != PROTOCOL_VERSION {
                    return Err(format!(
                        "{} speaks ACP version {version}; Tileception speaks {PROTOCOL_VERSION}",
                        self.name
                    ));
                }
                self.logins = logins(&result, self.program.as_ref());
                let images = result.pointer("/agentCapabilities/promptCapabilities/image").and_then(Value::as_bool);
                (self.emit)(Event::Images(images.unwrap_or(false)));
                if let Some(version) = result.pointer("/agentInfo/version").and_then(Value::as_str) {
                    (self.emit)(Event::Version(version.to_string()));
                }
                self.new_session()
            }
            Pending::NewSession => {
                let Some(session) = result.get("sessionId").and_then(Value::as_str) else {
                    return Err("the agent started no session".into());
                };
                self.session = Some(session.to_string());
                self.status(Status::Ready);
                let (options, legacy) = session_options(&result);
                self.legacy_model = legacy;
                self.legacy_mode = result.get("modes").is_some()
                    && !result.get("configOptions").and_then(Value::as_array).is_some_and(|options| {
                        options.iter().any(|option| option.get("category").and_then(Value::as_str) == Some("mode"))
                    });
                self.options.clear();
                self.failed_settings.clear();
                self.required_mode = None;
                self.set_options(options);
                if let Some((text, images)) = self.queued.take() {
                    self.prompt(text, images)?;
                }
                Ok(())
            }
            Pending::Authenticate => self.new_session(),
            Pending::Prompt => {
                let reason = result.get("stopReason").and_then(Value::as_str).unwrap_or("end_turn");
                (self.emit)(Event::TurnEnded(reason.to_string()));
                Ok(())
            }
            Pending::SetOption { id: option_id, value } => {
                self.failed_settings.remove(&option_id);
                // Options come back whole; the old way, only the change.
                if result.get("configOptions").is_some() {
                    self.set_options(session_options(&result).0);
                } else {
                    self.options_changed(&option_id, &value);
                }
                if !self.options.iter().any(|option| option.option_id == option_id && option.current == value) {
                    self.failed_settings.insert(option_id);
                    (self.emit)(Event::Note(
                        "The agent did not confirm the requested setting. A permission-mode failure blocks messages; retry the message or restart the agent.".into(),
                    ));
                }
                if let Some((text, images)) = self.queued.take() {
                    self.prompt(text, images)?;
                }
                Ok(())
            }
        }
    }

    /// Reports one option's new value, keeping the others.
    fn options_changed(&mut self, option_id: &str, value: &str) {
        let mut options = self.options.clone();
        if let Some(option) = options.iter_mut().find(|option| option.option_id == option_id) {
            option.current = value.to_string();
        }
        self.set_options(options);
    }

    fn set_options(&mut self, mut options: Vec<SessionOption>) {
        // A modern config update need not repeat the separate legacy lists.
        for previous in &self.options {
            if ((self.legacy_mode && previous.option_id == LEGACY_MODE)
                || (self.legacy_model && previous.option_id == LEGACY_MODEL))
                && !options.iter().any(|option| option.option_id == previous.option_id)
            {
                options.push(previous.clone());
            }
        }
        self.options.clone_from(&options);
        (self.emit)(Event::Options(options));
    }

    fn failed(&mut self, purpose: Pending, error: &Value) -> Result<(), String> {
        let code = error.get("code").and_then(Value::as_i64).unwrap_or(0);
        let mut text = error.get("message").and_then(Value::as_str).unwrap_or("unknown error").to_string();
        // The details often say what is really wrong ("no provider configured").
        if let Some(data) = error.get("data").and_then(Value::as_str).filter(|data| !data.is_empty()) {
            text = format!("{text}: {data}");
        }
        let needs_login = code == AUTH_REQUIRED && !self.logins.is_empty();
        match purpose {
            // Agents that are not set up yet often fail here in their own way;
            // their login is the way out.
            Pending::NewSession if !self.logins.is_empty() => {
                (self.emit)(Event::Note(format!("{} is not ready: {text}", self.name)));
                self.session = None;
                self.status(Status::NeedsLogin(self.logins.clone()));
                Ok(())
            }
            Pending::NewSession | Pending::Authenticate | Pending::Prompt if needs_login => {
                if matches!(purpose, Pending::Prompt) {
                    (self.emit)(Event::TurnEnded("auth_required".into()));
                }
                if matches!(purpose, Pending::Authenticate) {
                    (self.emit)(Event::Note(format!("Logging in did not work: {text}")));
                }
                self.session = None;
                self.status(Status::NeedsLogin(self.logins.clone()));
                Ok(())
            }
            // A login that did not work (a wrong key, a closed browser) is
            // no reason to stop the agent: offer the logins again.
            Pending::Authenticate if !self.logins.is_empty() => {
                (self.emit)(Event::Note(format!("Logging in did not work: {text}")));
                self.status(Status::NeedsLogin(self.logins.clone()));
                Ok(())
            }
            Pending::Prompt => {
                (self.emit)(Event::Note(format!("The agent could not answer: {text}")));
                (self.emit)(Event::TurnEnded("error".into()));
                Ok(())
            }
            Pending::SetOption { id: option_id, .. } => {
                self.failed_settings.insert(option_id);
                (self.emit)(Event::Note(format!("The agent kept its setting: {text}")));
                if let Some((text, images)) = self.queued.take() {
                    self.prompt(text, images)?;
                }
                Ok(())
            }
            _ => Err(format!("{}: {text}", self.name)),
        }
    }

    fn agent_request(&mut self, method: &str, request_id: Value, params: Value) -> Result<(), String> {
        let path = |key: &str| params.get(key).and_then(Value::as_str).map(PathBuf::from);
        match method {
            "fs/read_text_file" | "fs/write_text_file" => {
                let Some(file) = path("path") else {
                    return self.respond_error(request_id, INTERNAL_ERROR, "no path given");
                };
                let operation = if method == "fs/read_text_file" {
                    FileOp::Read {
                        path: file,
                        line: params.get("line").and_then(Value::as_u64),
                        limit: params.get("limit").and_then(Value::as_u64),
                    }
                } else {
                    let content = params.get("content").and_then(Value::as_str).unwrap_or("").to_string();
                    FileOp::Write { path: file, content }
                };
                (self.emit)(Event::File { id: request_id, op: operation });
                return Ok(());
            }
            "session/request_permission" => {}
            "elicitation/create" => {
                if params.get("mode").and_then(Value::as_str) != Some("form") {
                    return self.respond(request_id, json!({ "action": "decline" }));
                }
                let message = params.get("message").and_then(Value::as_str).unwrap_or("").to_string();
                let fields = form_fields(params.get("requestedSchema").unwrap_or(&Value::Null));
                self.forms.push(request_id.clone());
                (self.emit)(Event::Form { id: request_id, message, fields });
                return Ok(());
            }
            // Terminals stay with the agent's own tools.
            _ => return self.respond_error(request_id, METHOD_NOT_FOUND, "not offered by Tileception"),
        }
        let call = params.get("toolCall");
        let title = call
            .and_then(|call| call.get("title"))
            .and_then(Value::as_str)
            .unwrap_or("The agent wants to go ahead")
            .to_string();
        let choices = params
            .get("options")
            .and_then(Value::as_array)
            .map(|options| {
                options
                    .iter()
                    .filter_map(|option| {
                        Some(Choice {
                            choice_id: option.get("optionId")?.as_str()?.to_string(),
                            name: option.get("name")?.as_str()?.to_string(),
                            kind: option.get("kind").and_then(Value::as_str).unwrap_or("allow_once").to_string(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        self.asking.push(request_id.clone());
        let action = call.map(action_of).unwrap_or_default();
        (self.emit)(Event::Permission { id: request_id, title, choices, action });
        Ok(())
    }

    fn update(&mut self, update: &Value) {
        let kind = update.get("sessionUpdate").and_then(Value::as_str).unwrap_or("");
        match kind {
            "config_option_update" => return self.set_options(session_options(update).0),
            "current_model_update" if self.legacy_model => {
                if let Some(model) = update.get("currentModelId").and_then(Value::as_str) {
                    self.options_changed(LEGACY_MODEL, model);
                }
                return;
            }
            "current_mode_update" if self.legacy_mode => {
                if let Some(mode) = update.get("currentModeId").and_then(Value::as_str) {
                    self.options_changed(LEGACY_MODE, mode);
                }
                return;
            }
            "available_commands_update" => {
                let commands = update
                    .get("availableCommands")
                    .and_then(Value::as_array)
                    .map(|list| {
                        list.iter()
                            .filter_map(|command| {
                                Some(AgentCommand {
                                    name: command.get("name")?.as_str()?.trim_start_matches('/').to_string(),
                                    description: command
                                        .get("description")
                                        .and_then(Value::as_str)
                                        .unwrap_or("")
                                        .into(),
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                return (self.emit)(Event::Commands(commands));
            }
            _ => {}
        }
        let text = || {
            let content = update.get("content")?;
            (content.get("type").and_then(Value::as_str) == Some("text"))
                .then(|| content.get("text").and_then(Value::as_str).map(str::to_string))
                .flatten()
        };
        let field = |name: &str| update.get(name).and_then(Value::as_str).map(str::to_string);
        let event = match kind {
            "agent_message_chunk" => text().map(|text| {
                // A new message from the agent is a new paragraph.
                let message_id = field("messageId");
                let next = message_id.is_some() && self.message_id.is_some() && message_id != self.message_id;
                if message_id.is_some() {
                    self.message_id = message_id;
                }
                Event::Text(if next { format!("\n\n{text}") } else { text })
            }),
            "agent_thought_chunk" => text().map(Event::Thought),
            "tool_call" | "tool_call_update" => field("toolCallId").map(|call_id| Event::Tool {
                id: call_id,
                title: field("title"),
                kind: field("kind"),
                status: field("status"),
            }),
            _ => None,
        };
        if let Some(event) = event {
            (self.emit)(event);
        }
    }
}

/// `session/new`'s parameters: where the agent works and its tool servers.
fn new_session_params(cwd: &std::path::Path, servers: &[McpServer]) -> Value {
    let servers: Vec<Value> = servers.iter().map(McpServer::to_json).collect();
    json!({ "cwd": cwd.display().to_string(), "mcpServers": servers })
}

/// What a tool call is about: its kind, files, command and edits.
/// The questions of a form's JSON schema, in the order the schema requires
/// them (JSON objects have none of their own here), then the rest by name.
fn form_fields(schema: &Value) -> Vec<FormField> {
    let Some(properties) = schema.get("properties").and_then(Value::as_object) else { return Vec::new() };
    let required: Vec<&str> = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|names| names.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let mut names: Vec<&String> = properties.keys().collect();
    names.sort_by_key(|name| required.iter().position(|wanted| wanted == name).unwrap_or(usize::MAX));
    names
        .into_iter()
        .map(|name| {
            let property = &properties[name];
            let text = |key: &str| property.get(key).and_then(Value::as_str).map(str::to_string);
            let codex = property.get("_meta").and_then(|meta| meta.get("codex"));
            let note_for = codex
                .filter(|codex| codex.get("role").and_then(Value::as_str) == Some("user_note"))
                .and_then(|codex| codex.get("questionId").and_then(Value::as_str))
                .map(str::to_string);
            let choice = |option: &Value| {
                let value = option.get("const").and_then(Value::as_str)?.to_string();
                Some(FormChoice {
                    label: option.get("title").and_then(Value::as_str).map_or_else(|| value.clone(), str::to_string),
                    description: option.get("description").and_then(Value::as_str).map(str::to_string),
                    value,
                })
            };
            let listed = property
                .get("oneOf")
                .and_then(Value::as_array)
                .map(|options| options.iter().filter_map(choice).collect::<Vec<_>>())
                .or_else(|| {
                    property.get("enum").and_then(Value::as_array).map(|values| {
                        values
                            .iter()
                            .filter_map(Value::as_str)
                            .map(|value| FormChoice { value: value.into(), label: value.into(), description: None })
                            .collect()
                    })
                });
            let kind = match (property.get("type").and_then(Value::as_str), listed) {
                (Some("string") | None, Some(choices)) if !choices.is_empty() => FieldKind::Choice(choices),
                (Some("string"), _) => FieldKind::Text,
                (Some("boolean"), _) => FieldKind::Bool,
                (Some("number"), _) => FieldKind::Number(false),
                (Some("integer"), _) => FieldKind::Number(true),
                _ => FieldKind::Other,
            };
            FormField {
                key: name.clone(),
                title: text("title").unwrap_or_else(|| name.clone()),
                description: text("description"),
                kind,
                required: required.contains(&name.as_str()),
                note_for,
            }
        })
        .collect()
}

fn action_of(call: &Value) -> Action {
    let text = |value: Option<&Value>| value.and_then(Value::as_str).map(str::to_string);
    let paths = call
        .get("locations")
        .and_then(Value::as_array)
        .map(|locations| {
            locations.iter().filter_map(|location| text(location.get("path")).map(PathBuf::from)).collect()
        })
        .unwrap_or_default();
    let raw = call.get("rawInput");
    let command = raw.and_then(|input| {
        text(input.get("command")).or_else(|| {
            input
                .get("command")
                .and_then(Value::as_array)
                .map(|parts| parts.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" "))
        })
    });
    let diffs = call
        .get("content")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter(|content| content.get("type").and_then(Value::as_str) == Some("diff"))
                .filter_map(|content| {
                    Some((
                        PathBuf::from(text(content.get("path"))?),
                        text(content.get("oldText")),
                        text(content.get("newText"))?,
                    ))
                })
                .collect()
        })
        .unwrap_or_default();
    Action { kind: text(call.get("kind")), paths, command, diffs }
}

/// The logins an agent offers, from its `initialize` answer.
fn logins(result: &Value, program: Option<&install::Program>) -> Vec<Login> {
    let methods = result.get("authMethods").and_then(Value::as_array).cloned().unwrap_or_default();
    methods
        .iter()
        .filter_map(|method| {
            let method_id = method.get("id")?.as_str()?.to_string();
            let name = method.get("name").and_then(Value::as_str).unwrap_or(&method_id).to_string();
            let description = method.get("description").and_then(Value::as_str).map(str::to_string);
            let suggested = description.as_deref().and_then(|description| suggested_command(description, program));
            let kind = method.get("type").and_then(Value::as_str);
            let meta = method.get("_meta");
            if kind == Some("env_var") {
                let vars = env_vars(method);
                return (!vars.is_empty()).then_some(Login { method_id, name, description, how: LoginHow::Env(vars) });
            }
            if meta.and_then(|metadata| metadata.get("api-key")).is_some() {
                return Some(Login { method_id, name, description, how: LoginHow::Key });
            }
            // The older way to ask for a terminal login: its own command line.
            if let Some(own) = meta.and_then(|metadata| metadata.get("terminal-auth")).and_then(terminal_auth) {
                return Some(Login { method_id, name, description, how: LoginHow::Terminal(own) });
            }
            let terminal = (kind == Some("terminal")).then(|| {
                let base = program.cloned().unwrap_or(install::Program {
                    command: PathBuf::new(),
                    args: Vec::new(),
                    env: Default::default(),
                });
                let args = method.get("args").and_then(Value::as_array).map(|arguments| {
                    arguments.iter().filter_map(Value::as_str).map(str::to_string).collect::<Vec<_>>()
                });
                let mut env = base.env.clone();
                if let Some(extra) = method.get("env").and_then(Value::as_object) {
                    for (key, value) in extra {
                        if let Some(value) = value.as_str() {
                            env.insert(key.clone(), value.to_string());
                        }
                    }
                }
                install::Program {
                    command: base.command,
                    args: base.args.into_iter().chain(args.unwrap_or_default()).collect(),
                    env,
                }
            });
            let how = terminal.or(suggested).map_or(LoginHow::Agent, LoginHow::Terminal);
            Some(Login { method_id, name, description, how })
        })
        .collect()
}

/// `_meta["terminal-auth"]`: `{ command, args, env }`.
fn terminal_auth(meta: &Value) -> Option<install::Program> {
    let command = meta.get("command")?.as_str()?;
    let strings = |value: Option<&Value>| -> Vec<String> {
        value
            .and_then(Value::as_array)
            .map(|array| array.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .unwrap_or_default()
    };
    let env = meta
        .get("env")
        .and_then(Value::as_object)
        .map(|environment| {
            environment.iter().filter_map(|(key, value)| Some((key.clone(), value.as_str()?.to_string()))).collect()
        })
        .unwrap_or_default();
    Some(install::Program { command: command.into(), args: strings(meta.get("args")), env })
}

/// The variables an `env_var` login asks for: `vars`, or a single `varName`.
fn env_vars(method: &Value) -> Vec<EnvVar> {
    let name_of = |variable: &Value| {
        variable.get("name").or_else(|| variable.get("varName")).and_then(Value::as_str).map(str::to_string)
    };
    match method.get("vars").and_then(Value::as_array) {
        Some(vars) => vars
            .iter()
            .filter(|variable| !variable.get("optional").and_then(Value::as_bool).unwrap_or(false))
            .filter_map(|variable| {
                Some(EnvVar {
                    name: name_of(variable)?,
                    label: variable.get("label").and_then(Value::as_str).map(str::to_string),
                })
            })
            .collect(),
        None => method
            .get("varName")
            .and_then(Value::as_str)
            .map(|name| vec![EnvVar { name: name.into(), label: None }])
            .unwrap_or_default(),
    }
}

/// The session's settings from `session/new` or an update: `configOptions`
/// (selects only), or else the older `models`. Says which it was.
fn session_options(result: &Value) -> (Vec<SessionOption>, bool) {
    let (mut options, legacy_model) = model_and_config_options(result);
    if !options.iter().any(|option| option.category.as_deref() == Some("mode"))
        && let Some(modes) = result.get("modes")
    {
        let values = modes
            .get("availableModes")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|mode| {
                let value = mode.get("id")?.as_str()?.to_string();
                Some(OptionValue {
                    name: mode.get("name").and_then(Value::as_str).unwrap_or(&value).to_string(),
                    description: mode.get("description").and_then(Value::as_str).map(str::to_string),
                    value,
                })
            })
            .collect();
        options.push(SessionOption {
            option_id: LEGACY_MODE.into(),
            name: "Mode".into(),
            category: Some("mode".into()),
            current: modes.get("currentModeId").and_then(Value::as_str).unwrap_or_default().into(),
            values,
        });
    }
    (options, legacy_model)
}

fn model_and_config_options(result: &Value) -> (Vec<SessionOption>, bool) {
    let text = |value: &Value, key: &str| value.get(key).and_then(Value::as_str).map(str::to_string);
    if let Some(options) = result.get("configOptions").and_then(Value::as_array) {
        let options = options
            .iter()
            .filter(|option| option.get("type").and_then(Value::as_str).is_none_or(|kind| kind == "select"))
            .filter_map(|option| {
                let values = option
                    .get("options")
                    .and_then(Value::as_array)?
                    .iter()
                    // Grouped values: flattened.
                    .flat_map(|value| match value.get("options").and_then(Value::as_array) {
                        Some(group) => group.clone(),
                        None => vec![value.clone()],
                    })
                    .filter_map(|entry| {
                        let value = text(&entry, "value")?;
                        Some(OptionValue {
                            name: text(&entry, "name").unwrap_or_else(|| value.clone()),
                            value,
                            description: text(&entry, "description"),
                        })
                    })
                    .collect();
                let option_id = text(option, "id")?;
                Some(SessionOption {
                    name: text(option, "name").unwrap_or_else(|| option_id.clone()),
                    category: text(option, "category"),
                    current: text(option, "currentValue").unwrap_or_default(),
                    values,
                    option_id,
                })
            })
            .collect();
        return (options, false);
    }
    let Some(models) = result.get("models") else { return (Vec::new(), false) };
    let values: Vec<OptionValue> = models
        .get("availableModels")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|model| {
                    let value = text(model, "modelId")?;
                    Some(OptionValue {
                        name: text(model, "name").unwrap_or_else(|| value.clone()),
                        value,
                        description: text(model, "description"),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    if values.is_empty() {
        return (Vec::new(), false);
    }
    let option = SessionOption {
        option_id: LEGACY_MODEL.into(),
        name: "Model".into(),
        category: Some("model".into()),
        current: text(models, "currentModelId").unwrap_or_default(),
        values,
    };
    (vec![option], true)
}

/// A login whose description says to run the agent's own program, like
/// "Run `goose configure` to set up your AI provider": that, in a terminal.
/// Only the agent's own program is run, with the words that follow it.
fn suggested_command(description: &str, program: Option<&install::Program>) -> Option<install::Program> {
    let program = program?;
    let own = program.command.file_name()?.to_str()?;
    let quoted = description.split('`').nth(1)?;
    let mut words = quoted.split_whitespace();
    if words.next()? != own {
        return None;
    }
    let args: Vec<String> = words.map(str::to_string).collect();
    if args.iter().any(|argument| argument.contains(['|', ';', '&', '$', '>', '<'])) {
        return None;
    }
    Some(install::Program { command: program.command.clone(), args, env: program.env.clone() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_codex_questions_as_form_fields() {
        let schema = json!({
            "type": "object",
            "properties": {
                "zz_drink": {
                    "title": "Which do you usually pick?",
                    "description": "Quick preference",
                    "type": "string",
                    "oneOf": [
                        { "const": "Tea", "title": "Tea" },
                        { "const": "Coffee", "title": "Coffee", "description": "Strong" },
                        { "const": "Other", "title": "Other" },
                    ],
                },
                "zz_drink_note": {
                    "title": "Additional answer or note",
                    "type": "string",
                    "_meta": { "codex": { "questionId": "zz_drink", "role": "user_note" } },
                },
                "aa_name": { "title": "Your name?", "type": "string" },
                "count": { "type": "integer" },
                "tags": { "type": "array", "items": { "type": "string" } },
            },
            "required": ["zz_drink", "aa_name"],
        });
        let fields = form_fields(&schema);
        let keys: Vec<&str> = fields.iter().map(|field| field.key.as_str()).collect();
        assert_eq!(keys, ["zz_drink", "aa_name", "count", "tags", "zz_drink_note"]);
        let FieldKind::Choice(choices) = &fields[0].kind else { panic!("{:?}", fields[0].kind) };
        assert_eq!(choices[1].label, "Coffee");
        assert_eq!(choices[1].description.as_deref(), Some("Strong"));
        assert!(fields[0].required && fields[1].required && !fields[2].required);
        assert_eq!(fields[0].description.as_deref(), Some("Quick preference"));
        assert_eq!(fields[1].kind, FieldKind::Text);
        assert_eq!(fields[2].kind, FieldKind::Number(true));
        assert_eq!(fields[2].title, "count");
        assert_eq!(fields[3].kind, FieldKind::Other);
        assert_eq!(fields[4].note_for.as_deref(), Some("zz_drink"));
    }

    #[test]
    fn reads_login_methods() {
        let program = install::Program {
            command: "npx".into(),
            args: vec!["-y".into(), "agent".into()],
            env: Default::default(),
        };
        let result = json!({ "protocolVersion": 1, "authMethods": [
            { "id": "claude-login", "name": "Log in with Claude", "description": "Opens a browser" },
            { "type": "terminal", "id": "cli", "name": "Log in in a terminal", "args": ["--login"], "env": { "A": "1" } }
        ]});
        let found = logins(&result, Some(&program));
        assert_eq!(found.len(), 2);
        assert_eq!((found[0].method_id.as_str(), &found[0].how), ("claude-login", &LoginHow::Agent));
        let LoginHow::Terminal(terminal) = &found[1].how else { panic!("terminal login") };
        let goose = install::Program {
            command: "/agents/goose/1/goose".into(),
            args: vec!["acp".into()],
            env: Default::default(),
        };
        let hinted = logins(
            &json!({ "authMethods": [{ "id": "goose-provider", "name": "Configure Provider",
                "description": "Run `goose configure` to set up your AI provider and API key" }] }),
            Some(&goose),
        );
        let LoginHow::Terminal(configure) = &hinted[0].how else { panic!("suggested terminal login") };
        assert_eq!(
            (configure.command.to_str(), configure.args.as_slice()),
            (Some("/agents/goose/1/goose"), &["configure".to_string()][..])
        );
        assert!(suggested_command("Run `rm -rf /` first", Some(&goose)).is_none());
        assert!(suggested_command("Run `goose x; rm -rf /`", Some(&goose)).is_none());
        assert_eq!(terminal.args, ["-y", "agent", "--login"]);
        assert_eq!(terminal.env["A"], "1");
    }

    #[test]
    fn reads_other_login_kinds() {
        let found = logins(
            &json!({ "authMethods": [
                { "id": "setup", "name": "Setup", "_meta": { "terminal-auth": { "command": "/a/amp-acp", "args": ["--setup"] } } },
                { "id": "key", "name": "API key", "_meta": { "api-key": { "provider": "google" } } },
                { "id": "env", "name": "OpenAI", "type": "env_var",
                  "vars": [{ "name": "OPENAI_API_KEY", "label": "OpenAI key" }, { "name": "OPTIONAL", "optional": true }] },
                { "id": "old-env", "name": "Old", "type": "env_var", "varName": "OLD_KEY" }
            ]}),
            None,
        );
        let LoginHow::Terminal(setup) = &found[0].how else { panic!("terminal-auth login") };
        assert_eq!((setup.command.to_str(), setup.args.as_slice()), (Some("/a/amp-acp"), &["--setup".to_string()][..]));
        assert_eq!(found[1].how, LoginHow::Key);
        assert_eq!(found[1].how.asks(), ["API key"]);
        assert_eq!(
            found[2].how,
            LoginHow::Env(vec![EnvVar { name: "OPENAI_API_KEY".into(), label: Some("OpenAI key".into()) }])
        );
        assert_eq!(found[3].how, LoginHow::Env(vec![EnvVar { name: "OLD_KEY".into(), label: None }]));
    }

    #[test]
    fn reads_session_options() {
        let (options, legacy) = session_options(&json!({ "configOptions": [
            { "id": "model", "name": "Model", "category": "model", "type": "select", "currentValue": "opus",
              "options": [{ "value": "opus", "name": "Opus" }, { "group": "Old", "options": [{ "value": "old", "name": "Old" }] }] },
            { "id": "flag", "name": "Flag", "type": "boolean", "currentValue": true }
        ]}));
        assert!(!legacy);
        assert_eq!(options.len(), 1);
        assert!(options[0].is_model());
        assert_eq!(options[0].current_name(), "Opus");
        assert_eq!(options[0].values.iter().map(|value| value.value.as_str()).collect::<Vec<_>>(), ["opus", "old"]);

        let (options, legacy) = session_options(&json!({ "models": {
            "currentModelId": "b", "availableModels": [{ "modelId": "a", "name": "A" }, { "modelId": "b", "name": "B" }] } }));
        assert!(legacy);
        assert_eq!((options[0].option_id.as_str(), options[0].current_name()), (LEGACY_MODEL, "B"));
    }
    #[test]
    fn sessions_get_their_tool_servers() {
        assert_eq!(
            new_session_params(std::path::Path::new("/home/r"), &[]),
            json!({ "cwd": "/home/r", "mcpServers": [] })
        );
        let home = McpServer {
            name: "home".into(),
            command: "/usr/bin/tileception".into(),
            args: vec!["doctor-mcp".into(), "home".into()],
            env: [("TILECEPTION_SOCKET".to_string(), "/run/user/1000/tileception-wayland-1.sock".to_string())].into(),
        };
        assert_eq!(
            new_session_params(std::path::Path::new("/home/r/.config/tileception"), &[home]),
            json!({ "cwd": "/home/r/.config/tileception", "mcpServers": [{
                "name": "home",
                "command": "/usr/bin/tileception",
                "args": ["doctor-mcp", "home"],
                "env": [{ "name": "TILECEPTION_SOCKET", "value": "/run/user/1000/tileception-wayland-1.sock" }],
            }] })
        );
    }

    #[test]
    fn stopping_an_unsent_prompt_ends_the_turn() {
        let events = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = events.clone();
        let emit: Emit = Arc::new(move |event| seen.lock().expect("events lock").push(event));
        let program = install::Program { command: "agent".into(), args: Vec::new(), env: Default::default() };
        let source = Source::Program(program);
        let mut worker = Worker::new(
            "Agent".into(),
            source,
            PathBuf::new(),
            String::new(),
            Env::default(),
            emit,
            Arc::new(AtomicBool::new(true)),
        );
        worker.queued = Some(("Why is Wi-Fi off?".into(), Vec::new()));
        worker.user(Request::Cancel).expect("cancel without a session");
        assert_eq!(*events.lock().expect("events lock"), [Event::TurnEnded("cancelled".into())]);
        // Nothing waiting: the turn ends when the agent says.
        worker.user(Request::Cancel).expect("cancel without a session");
        assert_eq!(events.lock().expect("events lock").len(), 1);
    }
}
