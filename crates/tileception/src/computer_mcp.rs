//! `tileception computer-mcp`: computer use for any agent, as an MCP server
//! over stdio. It holds no state of the screen; it asks the compositor
//! (`tileception msg computer`, see `computer.rs`) and gives the agent a
//! picture and a short description of the windows.
//!
//! The agent works in the pixels of the last full screenshot it was given;
//! this server converts them to screen coordinates, so a screen scaled for
//! HiDPI or a picture made smaller to save tokens does not change what the
//! agent has to do.
//!
//! It registers as an agent of its own with a name, so the person allows and
//! stops it apart from others, and keeps that connection open as long as it
//! runs ([`Registration`]).

use std::io::{BufRead, Write};

use serde_json::{Value, json};

use crate::computer_atspi::Element;

/// MCP versions this server speaks, newest first.
const PROTOCOLS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];
/// The command socket reads lines of up to 64 KiB.
const LINE_LIMIT: usize = 60 * 1024;
/// The environment variable with the agent's name, for a program that starts
/// this server and knows better than the MCP client what to call it.
pub(crate) const NAME: &str = "TILECEPTION_AGENT_NAME";
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;

const INSTRUCTIONS: &str = "Computer use on a Tileception desktop. Call observe to see the screen, then act with \
every action you can predict in one call: for example click a field, type, press Return, in one act. act waits \
for the screen to settle after each action and answers with a fresh screenshot, so you don't need to observe \
in between. A window opening stops the actions unless the next one is wait_for, so after opening a program \
add wait_for with part of its title and carry on in the same call. Screenshots come with a list of the buttons, \
fields and links on screen, by id: click or press them by id rather than by pixels when you can. A window that \
opens while you act gets your keyboard. Call stop when you are done, or when the person asks you to stop. Coordinates are always pixels of the last full screenshot you were given. Use zoom for a closer \
look at small text; its picture is only for reading.";

/// Where the last full screenshot's pixels are on the screen.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Frame {
    /// Image pixels per screen coordinate.
    scale: f64,
    /// The screen coordinate of the image's top left.
    origin: (f64, f64),
}

impl Frame {
    fn from_report(report: &Value) -> Option<Frame> {
        let scale = report["image_scale"].as_f64().filter(|scale| *scale > 0.0)?;
        let origin = (report["image_origin"][0].as_f64()?, report["image_origin"][1].as_f64()?);
        Some(Frame { scale, origin })
    }

    fn to_screen(self, (x_pos, y_pos): (f64, f64)) -> (f64, f64) {
        (self.origin.0 + x_pos / self.scale, self.origin.1 + y_pos / self.scale)
    }

    fn to_image(self, (x_pos, y_pos): (f64, f64)) -> (f64, f64) {
        ((x_pos - self.origin.0) * self.scale, (y_pos - self.origin.1) * self.scale)
    }
}

fn tools() -> Value {
    let element = json!({ "type": "string", "description": "An element id from the last list, such as e3" });
    let button = json!({ "enum": ["left", "right", "middle"], "description": "Default left" });
    let modifiers = json!({ "type": "array", "description": "Keys held during the action, such as [\"shift\"] \
        for a Shift+click", "items": { "enum": ["shift", "ctrl", "alt", "super"] } });
    let point = json!({ "type": "object", "description": "x and y, or an element",
        "properties": { "x": { "type": "number" }, "y": { "type": "number" }, "element": element } });
    let clicking = |description: &str| {
        json!({ "type": "object", "description": description,
        "properties": { "x": { "type": "number" }, "y": { "type": "number" }, "element": element,
            "button": button, "modifiers": modifiers } })
    };
    let pair = json!({ "type": "array", "items": { "type": "number" }, "minItems": 2, "maxItems": 2 });
    let action = json!({
        "description": "One action. Exactly one key per object.",
        "type": "object",
        "properties": {
            "click": clicking("x and y, or an element"),
            "press": { "type": "string", "description": "Presses an element by id without any pointer, so the \
                person's focus stays put even in programs that only listen to their pointer, such as \
                Chromium-based ones" },
            "fill": { "type": "object", "description": "Replaces the text of a field by element id, without typing",
                "properties": { "element": element, "text": { "type": "string" } }, "required": ["element", "text"] },
            "double_click": clicking("x and y, or an element"),
            "triple_click": clicking("x and y, or an element: selects a line or paragraph in most programs"),
            "move": point,
            "drag": { "type": "object", "properties": { "from": pair, "to": pair, "button": button,
                "modifiers": modifiers }, "required": ["from", "to"] },
            "mouse_down": clicking("Presses a button at x and y, or an element, and holds it (with its \
                modifiers) until mouse_up: move in between to drag along a path or to look at a drag midway. \
                Whatever is still held when the actions end is let go."),
            "mouse_up": { "type": "object", "description": "Lets go of a held button and its modifiers, after \
                moving to x and y or an element when given",
                "properties": { "x": { "type": "number" }, "y": { "type": "number" }, "element": element,
                    "button": button } },
            "scroll": { "type": "object", "properties": { "x": { "type": "number" }, "y": { "type": "number" },
                "element": element,
                "notches": { "type": "number", "description": "Wheel notches, positive scrolls down (or right)" },
                "horizontal": { "type": "boolean", "description": "Scroll sideways" },
                "modifiers": modifiers },
                "required": ["notches"] },
            "type": { "type": "string", "description": "Text to type" },
            "key": { "type": "string", "description": "A key or combination: Return, Escape, Tab, ctrl+s, \
                ctrl+shift+t, alt+F4" },
            "hold_key": { "type": "object", "description": "Holds a key or combination down for ms \
                milliseconds, to make it repeat or for a shortcut that acts while held",
                "properties": { "key": { "type": "string" },
                    "ms": { "type": "integer", "description": "At most 30000" } },
                "required": ["key", "ms"] },
            "wait": { "type": "integer", "description": "Milliseconds to wait, at most 30000" },
            "wait_for": { "type": "object", "description": "Wait until a window whose title or app contains this text is open",
                "properties": { "window": { "type": "string" },
                    "timeout": { "type": "integer", "description": "Milliseconds, default 10000, at most 30000" } },
                "required": ["window"] },
        },
        "minProperties": 1,
        "maxProperties": 1,
    });
    json!([
        {
            "name": "observe",
            "description": "A screenshot of the screen and the open windows with their titles and places.",
            "inputSchema": { "type": "object", "properties": {} },
        },
        {
            "name": "act",
            "description": "Runs actions in order, waiting for the screen to settle after each, then returns a \
                screenshot. Put every action you can predict in one call. It stops early if a window opens or \
                closes (unless the next action is wait_for), or if an action cannot be done, and says how many \
                ran.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "actions": { "type": "array", "items": action, "minItems": 1 },
                    "screenshot": { "type": "boolean", "description": "Return a screenshot at the end (default true)" },
                },
                "required": ["actions"],
            },
        },
        {
            "name": "stop",
            "description": "Ends your computer use, when the person asks or you are done: takes your pointer off \
                the screen. Other agents keep theirs. The person is asked again before you next use it.",
            "inputSchema": { "type": "object", "properties": {} },
        },
        {
            "name": "zoom",
            "description": "A part of the screen at full resolution, for reading small text. The region is in \
                pixels of the last full screenshot; keep using those for actions.",
            "inputSchema": {
                "type": "object",
                "properties": { "region": { "description": "[x0, y0, x1, y1]", "type": "array",
                    "items": { "type": "number" }, "minItems": 4, "maxItems": 4 } },
                "required": ["region"],
            },
        },
    ])
}

/// Asks the compositor as the agent with this name; its error as text.
type Ask = dyn FnMut(&str, &[String]) -> Result<String, String>;

/// The compositor's reply, or its error.
fn answered(reply: std::io::Result<String>) -> Result<String, String> {
    let reply = reply.map_err(|error| format!("Tileception: {error}"))?;
    match reply.strip_prefix("error: ") {
        Some(error) => Err(error.trim().to_string()),
        None => Ok(reply),
    }
}

/// This process as an agent the compositor knows: its id, and the connection
/// by which the compositor sees that it still runs.
struct Registration {
    agent: String,
    connection: crate::ipc::Kept,
}

/// Registers with the compositor; `None` for one from before agents had ids,
/// still running after an update.
fn register(name: &str) -> Result<Option<Registration>, String> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|error| format!("no randomness: {error}"))?;
    let agent = format!("{:032x}", u128::from_ne_bytes(bytes));
    let about = json!({ "id": agent, "name": name }).to_string();
    let (connection, reply) = crate::ipc::request_kept(&["computer".into(), "register".into(), about])
        .map_err(|error| format!("Tileception: {error}"))?;
    Ok(registered(reply)?.then_some(Registration { agent, connection }))
}

/// Whether the compositor took the registration, or does not know how to.
fn registered(reply: String) -> Result<bool, String> {
    match answered(Ok(reply)) {
        Ok(reply) if reply.trim() == "registered" => Ok(true),
        Ok(_) => Err("Tileception closed the connection.".into()),
        // What an older one says to any command it does not know.
        Err(error) if error.starts_with("computer takes ") => Ok(false),
        Err(error) => Err(error),
    }
}

/// The command's words with the agent's id in them.
fn as_agent(agent: Option<&str>, words: &[String]) -> Vec<String> {
    let mut words = words.to_vec();
    if let Some(agent) = agent {
        words.splice(1..1, ["as".to_string(), agent.to_string()]);
    }
    words
}

/// Asks the running compositor, registering first and again when the
/// connection was lost, such as after it restarted.
fn ask_compositor() -> Box<Ask> {
    let mut registration: Option<Registration> = None;
    Box::new(move |name, words| {
        if !registration.as_ref().is_some_and(|known| known.connection.is_open()) {
            registration = register(name)?;
        }
        let agent = registration.as_ref().map(|known| known.agent.as_str());
        answered(crate::ipc::request(&as_agent(agent, words)))
    })
}

/// What to call the agent: the name Tileception or another program that
/// started this server gave it, else what the MCP client calls itself. The
/// compositor names one without any.
fn agent_name(given: Option<String>, client: &Value) -> String {
    let named = |name: &str| !name.trim().is_empty();
    given
        .filter(|name| named(name))
        .or_else(|| {
            let names = [&client["title"], &client["name"]];
            names.into_iter().filter_map(Value::as_str).find(|name| named(name)).map(str::to_string)
        })
        // Only its start is shown, and a command has to fit a line.
        .map(|name| name.chars().take(200).collect())
        .unwrap_or_default()
}

/// The controls on screen, from accessibility (`computer_atspi.rs`).
trait Controls {
    fn elements(&self, windows: &[Value]) -> Vec<Element>;
    fn press(&self, element: &Element) -> Result<(), String>;
    fn fill(&self, element: &Element, text: &str) -> Result<(), String>;
}

impl Controls for crate::computer_atspi::Atspi {
    fn elements(&self, windows: &[Value]) -> Vec<Element> {
        crate::computer_atspi::Atspi::elements(self, windows)
    }

    fn press(&self, element: &Element) -> Result<(), String> {
        crate::computer_atspi::Atspi::press(self, element)
    }

    fn fill(&self, element: &Element, text: &str) -> Result<(), String> {
        crate::computer_atspi::Atspi::fill(self, element, text)
    }
}

struct Server {
    frame: Option<Frame>,
    ask: Box<Ask>,
    /// What the agent is called, known once the client introduced itself.
    name: String,
    controls: Option<Box<dyn Controls>>,
    /// The elements of the last list given, by position: `e1` is the first.
    elements: Vec<Element>,
}

/// Something done through accessibility before a part of an act.
enum Through {
    Press(usize),
    Fill(usize, String),
}

impl Server {
    fn computer(&mut self, verb: &str, arguments: &Value) -> Result<Value, String> {
        let line = arguments.to_string();
        if line.len() > LINE_LIMIT {
            return Err("Too many actions for one call.".into());
        }
        let reply = (self.ask)(&self.name, &["computer".into(), verb.into(), line])?;
        serde_json::from_str(&reply).map_err(|error| format!("Unexpected response from Tileception: {error}"))
    }

    /// The frame actions are converted with, asking for one if there is none.
    fn frame(&mut self) -> Result<Frame, String> {
        if let Some(frame) = self.frame {
            return Ok(frame);
        }
        let report = self.computer("observe", &json!({ "image": false }))?;
        let frame = Frame::from_report(&report).ok_or("Tileception gave no image scale.")?;
        self.frame = Some(frame);
        Ok(frame)
    }

    /// The controls on screen in a full observation, kept for their ids.
    fn read_elements(&mut self, report: &Value) {
        self.elements = match (&self.controls, report["windows"].as_array()) {
            (Some(controls), Some(windows)) => controls.elements(windows),
            _ => Vec::new(),
        };
    }

    fn element(&self, given: &Value) -> Result<usize, String> {
        let name = given.as_str().ok_or("An element is an id such as e3.")?;
        name.strip_prefix('e')
            .and_then(|number| number.parse::<usize>().ok())
            .and_then(|number| number.checked_sub(1))
            .filter(|index| *index < self.elements.len())
            .ok_or_else(|| format!("There is no element {name} in the last list; observe again."))
    }

    fn call(&mut self, name: &str, arguments: &Value) -> Result<Value, String> {
        match name {
            "observe" => {
                let report = self.computer("observe", &json!({}))?;
                self.frame = Frame::from_report(&report);
                self.read_elements(&report);
                Ok(result(&report, self.frame, None, &self.elements))
            }
            "act" => self.act(arguments),
            "stop" => {
                (self.ask)(&self.name, &["computer".into(), "stop".into()])?;
                self.frame = None;
                self.elements.clear();
                Ok(
                    json!({ "content": [{ "type": "text", "text": "Stopped. The person will be asked again before you next use the screen." }] }),
                )
            }
            "zoom" => {
                let frame = self.frame()?;
                let corners: Vec<f64> =
                    arguments["region"].as_array().into_iter().flatten().filter_map(Value::as_f64).collect();
                let [from_x, from_y, to_x, to_y] = corners[..] else {
                    return Err("region must be [x0, y0, x1, y1].".into());
                };
                let (left, top) = frame.to_screen((from_x.min(to_x), from_y.min(to_y)));
                let (right, bottom) = frame.to_screen((from_x.max(to_x), from_y.max(to_y)));
                let look = json!({ "region": [left, top, right - left, bottom - top], "max": [1600, 1600] });
                let report = self.computer("observe", &look)?;
                let note = "A closer look; keep using the full screenshot's pixels.";
                Ok(result(&report, Some(frame), Some(note), &[]))
            }
            _ => Err(format!("Unknown tool {name}.")),
        }
    }

    /// Runs the actions: those of the pointer and keyboard in the compositor,
    /// presses and fills through accessibility in between, each followed by
    /// waiting for its window to settle. One screenshot at the end.
    fn act(&mut self, arguments: &Value) -> Result<Value, String> {
        let frame = self.frame()?;
        let actions = arguments["actions"].as_array().filter(|actions| !actions.is_empty());
        let actions = actions.ok_or("actions must be a list of at least one action.")?;
        let mut parts: Vec<(Option<Through>, Vec<Value>)> = vec![(None, Vec::new())];
        for action in actions {
            let object = action.as_object().filter(|object| object.len() == 1);
            let (kind, body) =
                object.and_then(|object| object.iter().next()).ok_or("Each action is an object with one key.")?;
            let through = match kind.as_str() {
                "press" => Some(Through::Press(self.element(body)?)),
                "fill" => {
                    let text = body["text"].as_str().ok_or("fill needs text.")?.to_string();
                    Some(Through::Fill(self.element(&body["element"])?, text))
                }
                _ => None,
            };
            match through {
                Some(through) => {
                    let window = match &through {
                        Through::Press(index) | Through::Fill(index, _) => self.elements[*index].window,
                    };
                    parts.push((Some(through), vec![json!({ "settle": window })]));
                }
                None => {
                    let step = to_screen(action, frame, &self.elements)?;
                    parts.last_mut().expect("never empty").1.push(step);
                }
            }
        }
        parts.retain(|(through, steps)| through.is_some() || !steps.is_empty());
        let image = arguments["screenshot"].as_bool().unwrap_or(true);
        let (mut ran, mut shared, total) = (0, 0, actions.len());
        let last = parts.len().saturating_sub(1);
        let mut report = json!({});
        for (index, (through, steps)) in parts.into_iter().enumerate() {
            if let Some(through) = &through {
                // Accessibility goes past the compositor, so it is asked
                // first: the person may have stopped the agent, or locked
                // the screen, since the list the element is from. This also
                // keeps the turn from other agents until the act below.
                if let Err(why) = (self.ask)(&self.name, &["computer".into(), "check".into()]) {
                    if index == 0 {
                        return Err(why);
                    }
                    report["stopped"] = format!("the next action was not done: {why}").into();
                    break;
                }
                let controls = self.controls.as_ref().ok_or("Accessibility is not available.")?;
                let done = match through {
                    Through::Press(element) => controls.press(&self.elements[*element]),
                    Through::Fill(element, text) => controls.fill(&self.elements[*element], text),
                };
                if let Err(why) = done {
                    report =
                        self.computer("act", &json!({ "actions": [{ "wait": 0 }], "look": { "image": image } }))?;
                    report["stopped"] = format!("the next action was not done: {why}").into();
                    break;
                }
            }
            let look = json!({ "image": image && index == last });
            report = self.computer("act", &json!({ "actions": steps, "look": look }))?;
            // A press and its settling count as one action.
            ran += report["ran"].as_u64().unwrap_or(0) as usize;
            shared += report["shared"].as_u64().unwrap_or(0) as usize;
            if report.get("stopped").is_some() {
                if image && index != last {
                    let stopped = report["stopped"].clone();
                    report = self.computer("observe", &json!({}))?;
                    report["stopped"] = stopped;
                }
                break;
            }
        }
        report["ran"] = ran.into();
        report["of"] = total.into();
        if shared > 0 {
            report["shared"] = shared.into();
        }
        if report.get("image").is_some() {
            self.frame = Frame::from_report(&report);
            self.read_elements(&report);
        }
        let elements = if report.get("image").is_some() { self.elements.clone() } else { Vec::new() };
        Ok(result(&report, self.frame.or(Some(frame)), None, &elements))
    }
}

/// Converts an action's image coordinates or element center to screen coordinates.
fn to_screen(step: &Value, frame: Frame, elements: &[Element]) -> Result<Value, String> {
    let object = step.as_object().filter(|object| object.len() == 1).ok_or("Each action is an object with one key.")?;
    let (kind, body) = object.iter().next().ok_or("Each action is an object with one key.")?;
    let mut body = body.clone();
    // Release at the current pointer position unless mouse_up specifies a target.
    let placed = body.get("x").is_some() || body.get("element").is_some();
    match kind.as_str() {
        "click" | "double_click" | "triple_click" | "move" | "scroll" | "mouse_down" => {
            convert_point(&mut body, frame, elements)?;
        }
        "mouse_up" if placed => convert_point(&mut body, frame, elements)?,
        "drag" => {
            for end in ["from", "to"] {
                let (x_pos, y_pos) = point(&body[end][0], &body[end][1], frame)?;
                body[end] = json!([x_pos, y_pos]);
            }
        }
        _ => {}
    }
    Ok(json!({ kind.as_str(): body }))
}

/// Converts a point from image pixels to screen coordinates.
fn point(x_pos: &Value, y_pos: &Value, frame: Frame) -> Result<(f64, f64), String> {
    let x_pos = x_pos.as_f64().ok_or("x must be a number")?;
    let y_pos = y_pos.as_f64().ok_or("y must be a number")?;
    Ok(frame.to_screen((x_pos, y_pos)))
}

/// Sets an action's `x` and `y` to screen coordinates using its image
/// coordinates or element center.
fn convert_point(body: &mut Value, frame: Frame, elements: &[Element]) -> Result<(), String> {
    let (x_pos, y_pos) = match body.get("element").and_then(Value::as_str) {
        Some(name) => {
            let index = name.strip_prefix('e').and_then(|number| number.parse::<usize>().ok());
            let element = index.and_then(|index| index.checked_sub(1)).and_then(|index| elements.get(index));
            element.ok_or_else(|| format!("There is no element {name} in the last list; observe again."))?.centre()
        }
        None => point(&body["x"], &body["y"], frame)?,
    };
    if let Some(object) = body.as_object_mut() {
        object.remove("element");
    }
    body["x"] = json!(x_pos);
    body["y"] = json!(y_pos);
    Ok(())
}

/// The tool result: the picture, if any, and what to know about the windows.
fn result(report: &Value, frame: Option<Frame>, note: Option<&str>, elements: &[Element]) -> Value {
    let mut lines = Vec::new();
    if let (Some(ran), Some(total)) = (report["ran"].as_u64(), report["of"].as_u64()) {
        let mut line = format!("Ran {ran} of {total} actions.");
        if let Some(stopped) = report["stopped"].as_str() {
            line.push_str(&format!(" Stopped: {stopped}."));
        }
        if let Some(shared) = report["shared"].as_u64() {
            line.push_str(&format!(
                " {shared} went through the person's pointer and keyboard (used for Tileception's \
                 panels, shortcuts and single-seat programs)."
            ));
        }
        if let Some(unsettled) = report["unsettled"].as_u64() {
            line.push_str(&format!(" The screen was still changing after {unsettled} of them."));
        }
        lines.push(line);
    }
    if let Some(note) = note {
        lines.push(note.into());
    }
    let image = &report["image"];
    if let (Some(width), Some(height)) = (image["width"].as_u64(), image["height"].as_u64()) {
        lines.push(format!("Screenshot {width}x{height}."));
    }
    let to_image = |point: (f64, f64)| frame.map_or(point, |frame| frame.to_image(point));
    lines.push("Windows (positions in screenshot pixels):".into());
    for window in report["windows"].as_array().into_iter().flatten() {
        let mut line = format!(
            "  {} {} {:?}",
            window["id"],
            window["app"].as_str().unwrap_or_default(),
            window["title"].as_str().unwrap_or_default()
        );
        if window["focused"].as_bool() == Some(true) {
            line.push_str(" focused");
        }
        match window["rect"].as_array().map(|rect| rect.iter().filter_map(Value::as_f64).collect::<Vec<_>>()) {
            Some(rect) if rect.len() == 4 => {
                let (left, top) = to_image((rect[0], rect[1]));
                let scale = frame.map_or(1.0, |frame| frame.scale);
                line.push_str(&format!(" at {left:.0},{top:.0} size {:.0}x{:.0}", rect[2] * scale, rect[3] * scale));
            }
            _ => line.push_str(" (not on screen)"),
        }
        lines.push(line);
    }
    if !elements.is_empty() {
        lines.push("Elements (click, press or fill them by id; positions in screenshot pixels):".into());
        for (index, element) in elements.iter().enumerate() {
            let (left, top) = to_image((element.rect.0, element.rect.1));
            let scale = frame.map_or(1.0, |frame| frame.scale);
            lines.push(format!(
                "  e{} {} {:?} in window {} at {left:.0},{top:.0} size {:.0}x{:.0}",
                index + 1,
                element.role,
                element.name,
                element.window,
                element.rect.2 * scale,
                element.rect.3 * scale
            ));
        }
    }
    if let (Some(x_pos), Some(y_pos)) = (report["pointer"][0].as_f64(), report["pointer"][1].as_f64()) {
        let (x_pos, y_pos) = to_image((x_pos, y_pos));
        lines.push(format!("Pointer at {x_pos:.0},{y_pos:.0}."));
    }
    // The person can ask which of several agents with one name this is.
    if let Some(session) = report["session"].as_str() {
        lines.push(format!("Tileception shows the person this session as {session}."));
    }
    let mut content = Vec::new();
    if let (Some(data), Some(mime)) = (image["data"].as_str(), image["mime"].as_str()) {
        content.push(json!({ "type": "image", "data": data, "mimeType": mime }));
    }
    content.push(json!({ "type": "text", "text": lines.join("\n") }));
    json!({ "content": content })
}

fn initialized(params: &Value) -> Value {
    let asked = params["protocolVersion"].as_str().unwrap_or_default();
    let version = PROTOCOLS.iter().find(|version| **version == asked).unwrap_or(&PROTOCOLS[0]);
    json!({
        "protocolVersion": version,
        "capabilities": { "tools": {} },
        "serverInfo": { "name": "tileception-computer", "version": env!("CARGO_PKG_VERSION") },
        "instructions": INSTRUCTIONS,
    })
}

impl Server {
    /// The answer to one request, or `None` for a notification.
    fn answer(&mut self, message: &Value) -> Option<Value> {
        let request_id = message.get("id")?.clone();
        let method = message["method"].as_str().unwrap_or_default();
        let params = &message["params"];
        let result = match method {
            "initialize" => {
                self.name = agent_name(std::env::var(NAME).ok(), &params["clientInfo"]);
                Ok(initialized(params))
            }
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({ "tools": tools() })),
            "tools/call" => match params["name"].as_str() {
                Some(name) => Ok(self.call(name, &params["arguments"]).unwrap_or_else(
                    |error| json!({ "content": [{ "type": "text", "text": error }], "isError": true }),
                )),
                None => Err((INVALID_PARAMS, "The call names no tool.".to_string())),
            },
            _ => Err((METHOD_NOT_FOUND, format!("Method not found: {method}"))),
        };
        Some(match result {
            Ok(result) => json!({ "jsonrpc": "2.0", "id": request_id, "result": result }),
            Err((code, message)) => {
                json!({ "jsonrpc": "2.0", "id": request_id, "error": { "code": code, "message": message } })
            }
        })
    }
}

/// `tileception computer-mcp`: serves until the agent closes stdin. Calls
/// go one at a time, in order, as actions on one screen must.
pub fn run(args: &[String]) -> Result<(), String> {
    if !args.is_empty() {
        return Err("usage: tileception computer-mcp (set TILECEPTION_SOCKET to choose the instance)".into());
    }
    // Without an accessibility bus, there are no elements, only pixels.
    let controls = match crate::computer_atspi::Atspi::connect() {
        Ok(atspi) => Some(Box::new(atspi) as Box<dyn Controls>),
        Err(error) => {
            eprintln!("tileception computer-mcp: no elements: {error}");
            None
        }
    };
    let name = agent_name(std::env::var(NAME).ok(), &Value::Null);
    let mut server = Server { frame: None, ask: ask_compositor(), name, controls, elements: Vec::new() };
    let stdout = std::io::stdout();
    for line in std::io::stdin().lock().lines() {
        let line = line.map_err(|error| error.to_string())?;
        if line.trim().is_empty() {
            continue;
        }
        let answer = match serde_json::from_str::<Value>(&line) {
            Ok(message) => server.answer(&message),
            Err(error) => {
                Some(json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": error.to_string() } }))
            }
        };
        if let Some(answer) = answer {
            let mut out = stdout.lock();
            writeln!(out, "{answer}").and_then(|()| out.flush()).map_err(|error| error.to_string())?;
        }
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test assertions should fail immediately on unexpected errors")]
mod tests {
    use std::{cell::RefCell, rc::Rc};

    use super::*;

    /// A server whose compositor answers from a list and remembers what it was asked.
    fn server(replies: Vec<Value>) -> (Server, Rc<RefCell<Vec<Vec<String>>>>) {
        let asked = Rc::new(RefCell::new(Vec::new()));
        let log = asked.clone();
        let mut replies = replies.into_iter();
        let ask = move |_: &str, words: &[String]| {
            log.borrow_mut().push(words.to_vec());
            replies.next().map(|reply| reply.to_string()).ok_or_else(|| "no reply".to_string())
        };
        (Server { frame: None, ask: Box::new(ask), name: String::new(), controls: None, elements: Vec::new() }, asked)
    }

    fn report(scale: f64) -> Value {
        json!({
            "screen": { "width": 2560, "height": 1600 }, "image_scale": scale, "image_origin": [0, 0],
            "pointer": [100, 200],
            "windows": [{ "id": 3, "app": "foot", "title": "~", "focused": true, "rect": [0, 0, 1280, 1600] },
                        { "id": 4, "app": "firefox", "title": "Docs", "focused": false }],
            "image": { "width": 1280, "height": 800, "mime": "image/png", "data": "AAAA" }, "session": "3f2a",
        })
    }

    #[test]
    fn actions_are_converted_from_screenshot_pixels() {
        let (mut server, asked) =
            server(vec![report(0.5), json!({ "ran": 2, "of": 2, "image_scale": 0.5, "image_origin": [0, 0] })]);
        server.call("observe", &json!({})).unwrap();
        let actions =
            json!({ "actions": [{ "click": { "x": 100, "y": 50 } }, { "drag": { "from": [0, 0], "to": [10, 20] } }] });
        server.call("act", &actions).unwrap();
        let sent: Value = serde_json::from_str(&asked.borrow()[1][2]).unwrap();
        assert_eq!(sent["actions"][0]["click"], json!({ "x": 200.0, "y": 100.0 }));
        assert_eq!(sent["actions"][1]["drag"]["to"], json!([20.0, 40.0]));
    }

    #[test]
    fn a_mouse_up_lets_go_where_it_is_unless_placed() {
        let frame = Frame { scale: 0.5, origin: (0.0, 0.0) };
        let release = to_screen(&json!({ "mouse_up": { "button": "right" } }), frame, &[]).unwrap();
        assert_eq!(release, json!({ "mouse_up": { "button": "right" } }));
        let release = to_screen(&json!({ "mouse_up": { "x": 5, "y": 6 } }), frame, &[]).unwrap();
        assert_eq!(release, json!({ "mouse_up": { "x": 10.0, "y": 12.0 } }));
        let down = to_screen(&json!({ "mouse_down": { "x": 5, "y": 6, "modifiers": ["alt"] } }), frame, &[]).unwrap();
        assert_eq!(down, json!({ "mouse_down": { "x": 10.0, "y": 12.0, "modifiers": ["alt"] } }));
    }

    #[test]
    fn acting_first_asks_for_the_scale_without_a_picture() {
        let (mut server, asked) = server(vec![report(0.5), json!({ "ran": 1, "of": 1 })]);
        server.call("act", &json!({ "actions": [{ "key": "Return" }], "screenshot": false })).unwrap();
        let first: Value = serde_json::from_str(&asked.borrow()[0][2]).unwrap();
        assert_eq!(first, json!({ "image": false }));
    }

    #[test]
    fn a_result_has_the_picture_and_the_windows_in_its_pixels() {
        let result = result(&report(0.5), Some(Frame { scale: 0.5, origin: (0.0, 0.0) }), None, &[]);
        assert_eq!(result["content"][0]["type"], "image");
        let text = result["content"][1]["text"].as_str().unwrap();
        assert!(text.contains("3 foot \"~\" focused at 0,0 size 640x800"), "{text}");
        assert!(text.contains("4 firefox \"Docs\" (not on screen)"), "{text}");
        assert!(text.contains("Pointer at 50,100."), "{text}");
        assert!(text.contains("this session as 3f2a."), "{text}");
    }

    #[test]
    fn an_early_stop_is_reported() {
        let report = json!({ "ran": 2, "of": 4, "stopped": "a window opened", "unsettled": 1, "shared": 1 });
        let text = result(&report, None, None, &[])["content"][0]["text"].as_str().unwrap().to_string();
        assert!(text.starts_with("Ran 2 of 4 actions. Stopped: a window opened."), "{text}");
        assert!(text.contains("1 went through the person's pointer and keyboard"), "{text}");
        assert!(text.contains("still changing after 1"), "{text}");
    }

    #[test]
    fn zoom_asks_for_the_region_on_screen() {
        let (mut server, asked) = server(vec![report(0.5), report(1.0)]);
        server.call("observe", &json!({})).unwrap();
        server.call("zoom", &json!({ "region": [10, 20, 110, 70] })).unwrap();
        let look: Value = serde_json::from_str(&asked.borrow()[1][2]).unwrap();
        assert_eq!(look["region"], json!([20.0, 40.0, 200.0, 100.0]));
    }

    /// Accessibility with one button and one field, remembering what was done.
    struct FakeControls(Rc<RefCell<Vec<String>>>);

    fn element(name: &str, role: &str, rect: (f64, f64, f64, f64)) -> Element {
        Element {
            window: 3,
            role: role.into(),
            name: name.into(),
            rect,
            bus: ":1.5".into(),
            path: zbus::zvariant::OwnedObjectPath::try_from("/org/a11y/atspi/accessible/1").unwrap(),
        }
    }

    impl Controls for FakeControls {
        fn elements(&self, _windows: &[Value]) -> Vec<Element> {
            vec![
                element("Save", "push button", (100.0, 40.0, 80.0, 30.0)),
                element("Name", "entry", (100.0, 100.0, 300.0, 30.0)),
            ]
        }

        fn press(&self, element: &Element) -> Result<(), String> {
            self.0.borrow_mut().push(format!("press {}", element.name));
            Ok(())
        }

        fn fill(&self, element: &Element, text: &str) -> Result<(), String> {
            self.0.borrow_mut().push(format!("fill {} {text}", element.name));
            Ok(())
        }
    }

    #[test]
    fn nothing_is_pressed_once_the_person_stopped_the_agent() {
        let done = Rc::new(RefCell::new(Vec::new()));
        // The compositor answers the observation, then refuses.
        let (mut server, asked) = server(vec![report(0.5)]);
        server.controls = Some(Box::new(FakeControls(done.clone())));
        server.call("observe", &json!({})).unwrap();
        for action in [json!({ "press": "e1" }), json!({ "fill": { "element": "e2", "text": "Ada" } })] {
            assert!(server.call("act", &json!({ "actions": [action] })).is_err());
            assert_eq!(asked.borrow().last().unwrap()[1], "check");
        }
        assert!(done.borrow().is_empty());
    }

    #[test]
    fn elements_are_listed_and_used_by_id() {
        let done = Rc::new(RefCell::new(Vec::new()));
        let after = json!({ "ran": 1, "of": 1, "image_scale": 0.5, "image_origin": [0, 0] });
        let (mut server, asked) =
            server(vec![report(0.5), json!({ "ran": 1, "of": 1 }), json!("ok"), after.clone(), json!("ok"), after]);
        server.controls = Some(Box::new(FakeControls(done.clone())));
        let observed = server.call("observe", &json!({})).unwrap();
        let text = observed["content"][1]["text"].as_str().unwrap();
        assert!(text.contains("e1 push button \"Save\" in window 3 at 50,20 size 40x15"), "{text}");
        assert!(text.contains("e2 entry \"Name\""), "{text}");
        let actions = json!({ "actions": [{ "click": { "element": "e2" } }, { "fill": { "element": "e2", "text": "Ada" } },
            { "press": "e1" }] });
        let acted = server.call("act", &actions).unwrap();
        assert_eq!(*done.borrow(), ["fill Name Ada", "press Save"]);
        // The click goes to the element's middle, then each accessibility
        // action waits for its window to settle.
        let calls: Vec<Value> =
            asked.borrow()[1..].iter().filter_map(|words| serde_json::from_str(words.get(2)?).ok()).collect();
        assert_eq!(calls[0]["actions"], json!([{ "click": { "x": 250.0, "y": 115.0 } }]));
        assert_eq!(calls[1]["actions"], json!([{ "settle": 3 }]));
        assert_eq!(calls[2]["actions"], json!([{ "settle": 3 }]));
        assert_eq!(calls[2]["look"]["image"], true);
        let text = acted["content"].as_array().unwrap().last().unwrap()["text"].as_str().unwrap().to_string();
        assert!(text.starts_with("Ran 3 of 3 actions."), "{text}");
    }

    #[test]
    fn stop_ends_computer_use() {
        let (mut server, asked) = server(vec![report(0.5), json!("stopped")]);
        server.call("observe", &json!({})).unwrap();
        let stopped = server.call("stop", &json!({})).unwrap();
        assert_eq!(asked.borrow()[1], ["computer", "stop"]);
        assert!(stopped["content"][0]["text"].as_str().unwrap().starts_with("Stopped."));
        // The next act starts from a fresh observation.
        assert_eq!(server.frame, None);
    }

    #[test]
    fn an_unknown_element_is_refused() {
        let (mut server, _) = server(vec![report(0.5)]);
        server.call("observe", &json!({})).unwrap();
        let error = server.call("act", &json!({ "actions": [{ "press": "e9" }] })).unwrap_err();
        assert!(error.contains("no element e9"), "{error}");
    }

    #[test]
    fn the_agent_is_called_what_its_starter_or_client_says() {
        let client = json!({ "name": "claude-code", "title": "Claude Code", "version": "2" });
        assert_eq!(agent_name(Some("Wizard".into()), &client), "Wizard");
        assert_eq!(agent_name(Some(" ".into()), &client), "Claude Code");
        assert_eq!(agent_name(None, &json!({ "name": "codex", "title": "" })), "codex");
        assert_eq!(agent_name(None, &Value::Null), "");
        assert_eq!(agent_name(None, &json!({ "name": "a".repeat(100_000) })).len(), 200);
    }

    #[test]
    fn every_command_carries_the_id_unless_the_compositor_is_older() {
        for command in ["observe", "act", "check", "stop"] {
            let words = ["computer".to_string(), command.to_string()];
            assert_eq!(as_agent(Some("abc"), &words), ["computer", "as", "abc", command]);
            assert_eq!(as_agent(None, &words), words);
        }
        assert_eq!(registered("registered\n".into()), Ok(true));
        let older = "error: computer takes \"observe [JSON]\", \"act JSON\", \"check\" or \"stop\"\n";
        assert_eq!(registered(older.into()), Ok(false));
        // Anything else is not a reason to go without an id.
        assert!(registered("error: computer: 32 agents are registered already\n".into()).is_err());
        assert!(registered(String::new()).is_err());
    }

    #[test]
    fn it_speaks_mcp() {
        let (mut server, _) = server(vec![]);
        let init = server.answer(&json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-03-26" } })).unwrap();
        assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
        let list = server.answer(&json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" })).unwrap();
        let names: Vec<&str> =
            list["result"]["tools"].as_array().unwrap().iter().filter_map(|tool| tool["name"].as_str()).collect();
        assert_eq!(names, ["observe", "act", "stop", "zoom"]);
        assert!(server.answer(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })).is_none());
        let failed = server
            .answer(&json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": { "name": "observe" } }))
            .unwrap();
        assert_eq!(failed["result"]["isError"], true);
    }
}
