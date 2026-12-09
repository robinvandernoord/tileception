//! "Send feedback": confirm an exact preview and optional system details
//! before opening a pre-filled GitHub issue in the browser. That issue is
//! filed under the user's own GitHub account; nothing is sent from here.
//!
//! An optional screenshot is picked with the area screenshot tool, which
//! can draw on it and blur what is private. A link cannot carry a picture,
//! so it goes on the clipboard and into a file when the issue opens, for
//! the user to paste or attach on GitHub themselves.
//!
//! With a relay configured (`[feedback] relay`), the review also offers to
//! send without a GitHub account: the title, text, details and screenshot
//! go to the relay, which files the issue as its GitHub App's bot. That
//! issue and its screenshot are public at once. No key ships here: the
//! relay holds it (`crates/tileception-feedback-relay`).

use std::{
    fmt::Write as _,
    ops::Range,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{element::memory::MemoryRenderBuffer, gles::GlesRenderer},
    },
    input::keyboard::keysyms,
    reexports::calloop::channel,
    utils::Transform,
};
use tileception_core::{Point, Rect};

use crate::{
    Tileception,
    config::Mods,
    render::OutputElement,
    shapes::Shape,
    ui::{Button, Look, Painter, PointerAction, PointerTarget, Style},
};

const NEW_ISSUE: &str = "https://github.com/robinvandernoord/tileception/issues/new";
static NEXT_DIALOG: AtomicU64 = AtomicU64::new(0);
/// The screenshot's thumbnail is made to fit this, in pixels, and drawn
/// smaller.
const PREVIEW: (u32, u32) = (192, 120);
/// The screenshot's row, with its thumbnail and buttons.
const SHOT_ROW: f64 = 40.0;

/// The new-issue page with `title` (may be empty) and a body holding the
/// version. The `feedback` label comes from the issue template, which GitHub
/// applies for anyone; labels in the query only stick for people who may
/// label issues.
pub fn issue_url(title: &str) -> String {
    issue_url_with_body(title, &issue_body("", None, None, None))
}

/// Where the screenshot is saved when the issue opens, for attaching it by
/// hand once the clipboard holds something else. Each opened issue replaces
/// the last one's. The temporary folder may be shared, so the name carries
/// the user id: another user's file there cannot be replaced or read.
fn screenshot_path() -> PathBuf {
    std::env::temp_dir().join(screenshot_name(crate::greeter::current_uid()))
}

fn screenshot_name(uid: u32) -> String {
    format!("tileception-feedback-screenshot-{uid}.png")
}

/// Writes `png` to `path` for this user's eyes only. It is written next to
/// it first and renamed over it, which replaces a link there rather than
/// following it, and fails on another user's file in a shared folder.
fn save_screenshot(path: &std::path::Path, png: &[u8]) -> std::io::Result<()> {
    use std::{io::Write as _, os::unix::fs::OpenOptionsExt as _};
    let temporary = path.with_extension(format!("png.{}.new", std::process::id()));
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)
        .and_then(|mut file| file.write_all(png))
        .and_then(|()| std::fs::rename(&temporary, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    written
}

/// A hidden note where the screenshot belongs: GitHub shows comments while
/// editing, not in the filed issue.
fn screenshot_note(path: &str) -> String {
    format!("<!-- Press Ctrl+V here to add the screenshot, or drag in {path} -->")
}

/// The thumbnail's size, scaled down proportionally to fit `room`.
fn fit_preview(size: (i32, i32), room: (f64, f64)) -> (f64, f64) {
    let (width, height) = (f64::from(size.0.max(1)), f64::from(size.1.max(1)));
    let scale = (room.0 / width).min(room.1 / height).clamp(0.0, 1.0);
    ((width * scale).max(1.0), (height * scale).max(1.0))
}

fn issue_body(message: &str, screenshot: Option<&str>, conversation: Option<&str>, details: Option<&str>) -> String {
    let mut body = message.trim_end().to_string();
    if let Some(screenshot) = screenshot {
        if !body.is_empty() {
            body.push_str("\n\n");
        }
        body.push_str(&screenshot_note(screenshot));
    }
    let _ = write!(body, "\n\n---\nTileception {}\n", env!("CARGO_PKG_VERSION"));
    if let Some(conversation) = conversation {
        body.push('\n');
        body.push_str(conversation);
    }
    if let Some(details) = details {
        body.push_str("\nSystem details:\n");
        body.push_str(details);
    }
    body
}

fn issue_url_with_body(title: &str, body: &str) -> String {
    format!("{NEW_ISSUE}?template=feedback.md&labels=feedback&title={}&body={}", encode(title), encode(body))
}

/// The `[feedback]` section.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct FeedbackConfig {
    /// The address of a feedback relay, which files feedback for people
    /// without a GitHub account. Empty: feedback only opens in the browser.
    pub relay: String,
}

impl FeedbackConfig {
    /// Where feedback is posted: `Ok(None)` when no relay is set, and the
    /// reason, in words for the dialog, when the address cannot be used.
    /// The screenshot, the text and the Wizard exchange go there, so only
    /// `https://` will do, except for a relay on this machine.
    fn relay_address(&self) -> Result<Option<String>, String> {
        let relay = self.relay.trim().trim_end_matches('/');
        if relay.is_empty() {
            return Ok(None);
        }
        if relay.chars().any(|character| character.is_whitespace() || character.is_control()) {
            return Err("The relay address in the [feedback] settings has spaces or control characters.".into());
        }
        let rest = if let Some(rest) = relay.strip_prefix("https://") {
            rest
        } else if let Some(rest) = relay.strip_prefix("http://") {
            if !loopback_host(rest) {
                return Err("The relay address must start with https://, or feedback would travel unencrypted. \
                            Plain http:// is only allowed for localhost."
                    .into());
            }
            rest
        } else {
            return Err("The relay address in the [feedback] settings must start with https://.".into());
        };
        if rest.is_empty() || rest.starts_with(['/', '?', '#']) {
            return Err("The relay address in the [feedback] settings has no host name.".into());
        }
        Ok(Some(if relay.ends_with(RELAY_PATH) { relay.to_string() } else { format!("{relay}{RELAY_PATH}") }))
    }

    /// Where feedback is posted, if a relay is set and its address is fine.
    fn endpoint(&self) -> Option<String> {
        self.relay_address().ok().flatten()
    }

    /// Why a relay that is set cannot be used.
    fn problem(&self) -> Option<String> {
        self.relay_address().err()
    }
}

/// Whether an address (after its scheme) names this machine: `localhost`
/// or a loopback IP address. What comes before an `@` is not the host.
fn loopback_host(address: &str) -> bool {
    let authority = address.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority.rsplit('@').next().unwrap_or_default();
    let host = match host.strip_prefix('[') {
        Some(bracketed) => bracketed.split(']').next().unwrap_or_default(),
        None => host
            .rsplit_once(':')
            .map_or(host, |(name, port)| if port.chars().all(|digit| digit.is_ascii_digit()) { name } else { host }),
    };
    host.eq_ignore_ascii_case("localhost")
        || host.parse::<std::net::IpAddr>().is_ok_and(|address| address.is_loopback())
}

const RELAY_PATH: &str = "/v1/feedback";
/// A relay that takes longer than this, screenshot included, has failed.
const RELAY_TIMEOUT: Duration = Duration::from_secs(90);

/// One submission to the relay, exactly as it is sent.
#[derive(Debug, Clone, PartialEq)]
struct Outgoing {
    endpoint: String,
    title: String,
    body: String,
    details: Option<String>,
    png: Option<Arc<[u8]>>,
}

impl Outgoing {
    /// The relay's request: text as it is, the picture in base64. The
    /// relay's trap for programs, `website`, stays empty.
    fn json(&self) -> serde_json::Value {
        let mut request = serde_json::json!({ "title": self.title, "body": self.body, "website": "" });
        if let Some(details) = &self.details {
            request["details"] = details.as_str().into();
        }
        if let Some(png) = &self.png {
            request["screenshot"] = base64::engine::general_purpose::STANDARD.encode(png).into();
        }
        request
    }

    /// Sends it and waits for the answer. Not for the compositor's thread.
    fn post(&self) -> Result<Filed, String> {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(RELAY_TIMEOUT))
            .http_status_as_error(false)
            // An answer that sends the feedback somewhere else, perhaps
            // over plain http, is not followed.
            .max_redirects(0)
            .max_redirects_will_error(false)
            .build()
            .into();
        let mut response = agent
            .post(&self.endpoint)
            .header("User-Agent", concat!("tileception/", env!("CARGO_PKG_VERSION")))
            .send_json(self.json())
            .map_err(|error| format!("The relay could not be reached ({error})."))?;
        let status = response.status().as_u16();
        let answer = response.body_mut().with_config().limit(64 * 1024).read_to_string().unwrap_or_default();
        relay_reply(status, &answer)
    }
}

/// The issue a relay filed.
#[derive(Debug, Clone, PartialEq)]
struct Filed {
    url: String,
    number: Option<u64>,
}

/// One line of a relay's words, short enough to show.
fn shown(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut line: String = line.chars().filter(|character| !character.is_control()).take(240).collect();
    if text.chars().count() > 240 {
        line.push('\u{2026}');
    }
    line
}

/// What a relay's answer means: the filed issue, or why there is none, in
/// the relay's own words where it gave any.
fn relay_reply(status: u16, answer: &str) -> Result<Filed, String> {
    let answer: serde_json::Value = serde_json::from_str(answer).unwrap_or_default();
    if (200..300).contains(&status) {
        // The address is opened and copied later: only a plain web address
        // will do.
        return match answer.get("url").and_then(serde_json::Value::as_str) {
            Some(url)
                if (url.starts_with("https://") || url.starts_with("http://"))
                    && url.len() <= 2048
                    && !url.chars().any(|character| character.is_whitespace() || character.is_control()) =>
            {
                Ok(Filed { url: url.to_string(), number: answer.get("number").and_then(serde_json::Value::as_u64) })
            }
            _ => Err("The relay did not say where the issue is.".into()),
        };
    }
    match answer.get("message").and_then(serde_json::Value::as_str).map(shown) {
        Some(message) if !message.is_empty() => Err(message),
        _ => Err(format!("The relay answered with error {status}.")),
    }
}

/// Where sending through the relay stands.
#[derive(Debug, Clone, PartialEq)]
enum Relay {
    Idle,
    Sending,
    Sent {
        filed: Filed,
        /// The link was put on the clipboard.
        copied: bool,
    },
    /// Why it was not sent. The text is kept, to try again or to open in
    /// the browser instead.
    Failed(String),
}

impl Relay {
    /// Sending or sent: nothing about the feedback can change any more.
    fn settled(&self) -> bool {
        matches!(self, Relay::Sending | Relay::Sent { .. })
    }
}

/// What the dialog says in place of the preview once the issue is filed.
fn sent_text(filed: &Filed, copied: bool) -> String {
    let issue = filed.number.map_or_else(|| "an issue".to_string(), |number| format!("issue #{number}"));
    let mut text = format!(
        "Thank you! Your feedback was filed as {issue}. It is public now, at:\n\n{}\n\nAnswers appear there; \
         keep the link to follow them.",
        filed.url
    );
    if copied {
        text.push_str("\n\nThe link is on the clipboard.");
    }
    text
}

/// The heading and the line under it. The second is a warning when sending
/// failed or the relay's address cannot be used (`problem`). Wherever
/// "Send publicly" is offered, the line says that sending is public at
/// once.
fn headings(review: bool, relay: bool, state: &Relay, problem: Option<&str>) -> (&'static str, String, bool) {
    match state {
        Relay::Idle | Relay::Failed(_) if problem.is_some() && !relay => {
            ("Send feedback", problem.unwrap_or_default().to_string(), true)
        }
        Relay::Sending => ("Sending feedback...", "Waiting for the relay to file the issue.".into(), false),
        Relay::Sent { .. } => ("Feedback sent", "Filed without a GitHub account, as a public issue.".into(), false),
        Relay::Failed(message) if review && relay => {
            ("Send feedback", format!("Sending again is public at once. Not sent: {message}"), true)
        }
        Relay::Failed(message) => ("Send feedback", format!("Not sent: {message}"), true),
        Relay::Idle if !review => {
            ("Send feedback", "Write your feedback, then review before opening GitHub.".into(), false)
        }
        Relay::Idle if relay => {
            ("Send feedback", "Send publicly: the issue and its screenshot are public at once.".into(), false)
        }
        Relay::Idle => ("Send feedback", "Review exactly what will open on GitHub.".into(), false),
    }
}

/// The buttons along the bottom with their natural widths, the step forward
/// last. `relay` says whether a relay is configured.
fn buttons(review: bool, relay: bool, state: &Relay) -> &'static [(Action, f64)] {
    match state {
        Relay::Sending => &[(Action::Cancel, 96.0)],
        Relay::Sent { .. } => &[(Action::CopyLink, 112.0), (Action::OpenIssue, 124.0), (Action::Cancel, 96.0)],
        Relay::Idle | Relay::Failed(_) if !review => &[(Action::Cancel, 96.0), (Action::Review, 148.0)],
        Relay::Idle | Relay::Failed(_) if relay => {
            &[(Action::Cancel, 96.0), (Action::Edit, 96.0), (Action::Send, 148.0), (Action::Open, 148.0)]
        }
        Relay::Idle | Relay::Failed(_) => &[(Action::Cancel, 96.0), (Action::Edit, 96.0), (Action::Open, 148.0)],
    }
}

/// A snapshot of exactly what the browser will receive. Details are only
/// collected after the user checks the option, and discarded on unchecking.
pub struct Feedback {
    title: crate::text_input::TextInput,
    message: crate::text_input::TextInput,
    details: Option<String>,
    /// None until the user adds one with the area screenshot tool.
    screenshot: Screenshot,
    /// Doctor's last question and answer, when opened from Doctor; only
    /// sent once the user checks it.
    conversation: Option<String>,
    with_conversation: bool,
    selected: Action,
    scroll: usize,
    edit_scroll: usize,
    review: bool,
    epoch: u64,
    compose: Option<smithay::input::keyboard::xkb::compose::State>,
    selecting: Option<Action>,
    edited: Instant,
    repeat_text: bool,
    relay: Relay,
}

impl Feedback {
    fn new(title: &str, conversation: Option<String>) -> Self {
        Feedback {
            title: crate::text_input::TextInput::new(title),
            message: crate::text_input::TextInput::default().multiline(4096),
            details: None,
            screenshot: Screenshot::Off,
            conversation,
            with_conversation: false,
            selected: if title.is_empty() { Action::Title } else { Action::Message },
            scroll: 0,
            edit_scroll: 0,
            review: false,
            epoch: NEXT_DIALOG.fetch_add(1, Ordering::Relaxed),
            compose: crate::ui::compose_state(),
            selecting: None,
            edited: Instant::now(),
            repeat_text: false,
            relay: Relay::Idle,
        }
    }

    /// What goes to the relay at `endpoint`, or why it cannot go yet. The
    /// relay puts the picture and the details in the issue itself, so the
    /// body carries neither.
    fn outgoing(&self, endpoint: String) -> Result<Outgoing, String> {
        if self.title.text.trim().is_empty() {
            return Err("Add a title first: choose Edit, then send again.".into());
        }
        if self.message.text.trim().is_empty() {
            return Err("Write your feedback first: choose Edit, then send again.".into());
        }
        Ok(Outgoing {
            endpoint,
            title: self.title.text.trim().to_string(),
            body: issue_body(
                &self.message.text,
                None,
                self.conversation.as_deref().filter(|_| self.with_conversation),
                None,
            ),
            details: self.details.clone(),
            png: match &self.screenshot {
                Screenshot::Attached(shot) => Some(shot.png.clone()),
                Screenshot::Off | Screenshot::Dropped => None,
            },
        })
    }

    /// Starts sending: the submission to post, unless one is on its way or
    /// filed already. What cannot be sent yet shows as a failure.
    fn start_sending(&mut self, endpoint: String) -> Option<Outgoing> {
        if self.relay.settled() {
            return None;
        }
        match self.outgoing(endpoint) {
            Ok(outgoing) => {
                self.relay = Relay::Sending;
                self.review = true;
                self.selected = Action::Cancel;
                self.selecting = None;
                Some(outgoing)
            }
            Err(message) => {
                self.relay = Relay::Failed(message);
                self.selected = Action::Edit;
                None
            }
        }
    }

    /// The relay answered. Returns false if nothing was being sent.
    fn sent(&mut self, result: Result<Filed, String>) -> bool {
        if self.relay != Relay::Sending {
            return false;
        }
        self.scroll = 0;
        match result {
            Ok(filed) => {
                self.relay = Relay::Sent { filed, copied: false };
                self.selected = Action::OpenIssue;
            }
            Err(message) => {
                self.relay = Relay::Failed(message);
                self.selected = Action::Send;
            }
        }
        true
    }

    /// The Wizard goes in the screenshot only with the conversation:
    /// it shows more than the last question and answer, so leaving the
    /// conversation out leaves the panel out too.
    pub(crate) fn shows_doctor(&self) -> bool {
        self.conversation.is_some() && self.with_conversation
    }

    fn body(&self) -> String {
        let screenshot =
            matches!(self.screenshot, Screenshot::Attached(_)).then(|| screenshot_path().display().to_string());
        issue_body(
            &self.message.text,
            screenshot.as_deref(),
            self.conversation.as_deref().filter(|_| self.with_conversation),
            self.details.as_deref(),
        )
    }
}

enum Screenshot {
    Off,
    Attached(Shot),
    /// Taken out because it showed the Wizard after the conversation
    /// was left out.
    Dropped,
}

/// The exact picture that goes with the issue, and its thumbnail.
struct Shot {
    png: Arc<[u8]>,
    size: (u32, u32),
    preview: MemoryRenderBuffer,
    preview_size: (i32, i32),
    includes_wizard: bool,
    /// The frozen screen, area and marks, for Edit.
    draft: Option<crate::shot::Draft>,
}

/// A picture from the area screenshot tool, with its marks drawn on.
pub(crate) struct Picture {
    pub png: Vec<u8>,
    /// Its opaque RGBA pixels, for the thumbnail.
    pub rgba: Vec<u8>,
    pub size: (u32, u32),
    /// The frozen screen, area and marks, for Edit.
    pub draft: Option<crate::shot::Draft>,
    pub includes_wizard: bool,
}

/// A thumbnail of opaque RGBA pixels that fits [`PREVIEW`]: its pixels,
/// width and height.
fn thumbnail(rgba: Vec<u8>, width: u32, height: u32) -> Option<(Vec<u8>, u32, u32)> {
    use image::imageops::FilterType;
    let image = image::DynamicImage::ImageRgba8(image::RgbaImage::from_raw(width, height, rgba)?);
    let preview = image.resize(PREVIEW.0, PREVIEW.1, FilterType::Triangle).to_rgba8();
    let (width, height) = (preview.width(), preview.height());
    Some((preview.into_raw(), width, height))
}

#[derive(Clone, Copy, PartialEq)]
enum Action {
    Title,
    Message,
    Conversation,
    /// Opens the area screenshot tool to pick a picture.
    AddShot,
    /// Opens it again on the attached picture.
    EditShot,
    RemoveShot,
    Details,
    Cancel,
    Review,
    Edit,
    Open,
    /// Sends through the relay, without a GitHub account.
    Send,
    /// Copies the filed issue's address.
    CopyLink,
    /// Opens the filed issue in the browser.
    OpenIssue,
}

impl PointerAction for Action {
    fn activate(&self, state: &mut Tileception, _rect: Rect, point: Point) {
        if matches!(self, Self::Title | Self::Message) {
            let extend = state.seat.get_keyboard().expect("seat has a keyboard").modifier_state().shift;
            state.feedback_cursor_at(*self, point, extend);
            if let Some(feedback) = &mut state.feedback {
                feedback.selecting = Some(*self);
                let input = if *self == Self::Title { &mut feedback.title } else { &mut feedback.message };
                input.anchor.get_or_insert(input.cursor);
            }
        } else {
            state.feedback_activate(*self);
        }
    }

    fn middle_click(&self, state: &mut Tileception, _rect: Rect, point: Point) -> bool {
        let Some(epoch) = state.feedback.as_ref().filter(|feedback| !feedback.review).map(|feedback| feedback.epoch)
        else {
            return false;
        };
        if !matches!(self, Self::Title | Self::Message) {
            return false;
        }
        state.feedback_cursor_at(*self, point, false);
        state.paste_primary(crate::launcher::Paste::Feedback(epoch, *self == Self::Title));
        true
    }
}

struct Layout {
    panel: Rect,
    preview: Rect,
    /// The screenshot's row: its label, thumbnail and buttons.
    shot: Rect,
    title: Rect,
    message: Rect,
    controls: Vec<(Action, Rect)>,
}

/// Percent-encodes everything but URL-safe characters, for a query value.
fn encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(byte as char),
            _ => {
                let _ = write!(out, "%{byte:02X}");
            }
        }
    }
    out
}

impl Tileception {
    /// Shows the confirmation without collecting optional details or opening a browser.
    pub fn send_feedback(&mut self, title: &str) {
        self.open_feedback(title, None);
    }

    /// Like [`Self::send_feedback`], offering to include `conversation`.
    pub fn open_feedback(&mut self, title: &str, conversation: Option<String>) {
        // One is open already, waiting for its screenshot.
        if self.is_locked() || self.shot.as_ref().is_some_and(|shot| shot.feedback().is_some()) {
            return;
        }
        self.launcher.open = false;
        self.tray.open = false;
        self.close_power_menu();
        self.ui_pressed = None;
        self.stop_key_repeat();
        self.feedback = Some(Feedback::new(title, conversation));
        self.force_keyboard_focus_sync();
        self.schedule_render();
    }

    fn close_feedback(&mut self) {
        self.feedback = None;
        self.ui_pressed = None;
        self.stop_key_repeat();
        self.force_keyboard_focus_sync();
        self.schedule_render();
    }

    fn feedback_activate(&mut self, action: Action) {
        match action {
            Action::Cancel => self.close_feedback(),
            Action::Open => {
                let Some(feedback) = &self.feedback else { return };
                let png = match &feedback.screenshot {
                    Screenshot::Attached(shot) => Some(shot.png.clone()),
                    Screenshot::Off | Screenshot::Dropped => None,
                };
                let url = if feedback.details.is_none()
                    && !feedback.with_conversation
                    && png.is_none()
                    && feedback.message.text.is_empty()
                {
                    issue_url(&feedback.title.text)
                } else {
                    issue_url_with_body(&feedback.title.text, &feedback.body())
                };
                self.close_feedback();
                if let Some(png) = png {
                    let path = screenshot_path();
                    if let Err(err) = save_screenshot(&path, &png) {
                        tracing::warn!("could not save {}: {err}", path.display());
                    }
                    self.lend_clipboard_png(png);
                }
                self.spawn("xdg-open", &[url]);
            }
            Action::AddShot | Action::EditShot => {
                let Some(mut feedback) = self.feedback.take() else { return };
                feedback.selected = action;
                feedback.selecting = None;
                let draft = match &feedback.screenshot {
                    Screenshot::Attached(shot) if action == Action::EditShot => shot.draft.clone(),
                    _ => None,
                };
                self.ui_pressed = None;
                self.stop_key_repeat();
                // The dialog waits in the picker, out of its picture.
                self.capture_for_feedback(feedback, draft);
            }
            Action::RemoveShot => {
                let Some(feedback) = &mut self.feedback else { return };
                // Removed: the picture is dropped, never saved or copied.
                feedback.screenshot = Screenshot::Off;
                feedback.selected = Action::AddShot;
                feedback.scroll = 0;
                self.schedule_render();
            }
            Action::Conversation => {
                let Some(feedback) = &mut self.feedback else { return };
                feedback.with_conversation = !feedback.with_conversation;
                feedback.selected = Action::Conversation;
                feedback.scroll = 0;
                // The Wizard shows more than the last question and
                // answer: a picture with it goes when the conversation does.
                if !feedback.with_conversation
                    && matches!(&feedback.screenshot, Screenshot::Attached(shot) if shot.includes_wizard)
                {
                    feedback.screenshot = Screenshot::Dropped;
                }
                self.schedule_render();
            }
            Action::Details => {
                let Some(feedback) = &self.feedback else { return };
                let details = feedback.details.is_none().then(|| self.feedback_system_details());
                if let Some(feedback) = &mut self.feedback {
                    feedback.details = details;
                    feedback.selected = Action::Details;
                    feedback.scroll = 0;
                }
                self.schedule_render();
            }
            Action::Send => self.feedback_send(),
            Action::CopyLink => {
                let Some(feedback) = &mut self.feedback else { return };
                let Relay::Sent { filed, copied } = &mut feedback.relay else { return };
                *copied = true;
                let url = filed.url.clone();
                feedback.selected = Action::CopyLink;
                self.copy_text(url);
                self.schedule_render();
            }
            Action::OpenIssue => {
                let Some(Relay::Sent { filed, .. }) = self.feedback.as_ref().map(|feedback| &feedback.relay) else {
                    return;
                };
                let url = filed.url.clone();
                self.close_feedback();
                self.spawn("xdg-open", &[url]);
            }
            Action::Review | Action::Edit => {
                if let Some(feedback) = &mut self.feedback {
                    if feedback.relay.settled() {
                        return;
                    }
                    // A failure belonged to the text as it was.
                    feedback.relay = Relay::Idle;
                    feedback.review = action == Action::Review;
                    feedback.selected = if feedback.review { Action::Open } else { Action::Message };
                    feedback.scroll = 0;
                    feedback.selecting = None;
                }
                self.schedule_render();
            }
            Action::Title | Action::Message => {}
        }
    }

    /// Posts the feedback to the relay on a thread of its own; the answer
    /// comes back through the event loop.
    fn feedback_send(&mut self) {
        let Some(endpoint) = self.config.file.feedback.endpoint() else { return };
        let Some(feedback) = &mut self.feedback else { return };
        let epoch = feedback.epoch;
        let outgoing = feedback.start_sending(endpoint);
        self.schedule_render();
        let Some(outgoing) = outgoing else { return };
        let (sender, receiver) = channel::channel();
        let mut answered = false;
        let registered = self.loop_handle.insert_source(receiver, move |event, _, state| {
            let result = match event {
                channel::Event::Msg(result) => result,
                channel::Event::Closed if answered => return,
                channel::Event::Closed => Err("Sending stopped without an answer.".into()),
            };
            answered = true;
            state.feedback_sent(epoch, result);
        });
        let started = registered.is_ok()
            && std::thread::Builder::new()
                .name("tileception-feedback".into())
                .spawn(move || {
                    let _ = sender.send(outgoing.post());
                })
                .is_ok();
        if !started {
            self.feedback_sent(epoch, Err("Tileception could not start sending.".into()));
        }
    }

    /// The relay's answer for the dialog that sent it. If that dialog was
    /// closed meanwhile, a notification says how it went.
    fn feedback_sent(&mut self, epoch: u64, result: Result<Filed, String>) {
        if let Err(error) = &result {
            tracing::warn!("feedback relay: {error}");
        }
        match &mut self.feedback {
            Some(feedback) if feedback.epoch == epoch => {
                feedback.sent(result);
            }
            _ => match result {
                Ok(filed) => {
                    self.notify_locally("Feedback sent", &filed.url, tileception_notify::Urgency::Normal);
                }
                Err(error) => {
                    self.notify_locally("Feedback not sent", &error, tileception_notify::Urgency::Normal);
                }
            },
        }
        self.schedule_render();
    }

    /// Open and drawn: not waiting in the screenshot tool.
    pub(crate) fn feedback_visible(&self) -> bool {
        self.feedback.is_some()
    }

    /// The screenshot tool is done with `feedback`: the dialog comes back,
    /// with the picture attached, or as it was if it could not be made.
    pub(crate) fn feedback_attach(&mut self, mut feedback: Feedback, picture: Result<Picture, String>) {
        match picture {
            Ok(Picture { png, rgba, size, draft, includes_wizard }) => match thumbnail(rgba, size.0, size.1) {
                Some((pixels, width, height)) => {
                    let preview_size = (width as i32, height as i32);
                    let preview = MemoryRenderBuffer::from_slice(
                        &pixels,
                        Fourcc::Abgr8888,
                        preview_size,
                        1,
                        Transform::Normal,
                        None,
                    );
                    feedback.screenshot = Screenshot::Attached(Shot {
                        png: png.into(),
                        size,
                        preview,
                        preview_size,
                        includes_wizard,
                        draft,
                    });
                    feedback.selected = Action::EditShot;
                }
                None => tracing::warn!("feedback screenshot: no thumbnail"),
            },
            Err(error) => {
                tracing::warn!("feedback screenshot: {error}");
                self.notify_locally("Screenshot not attached", &error, tileception_notify::Urgency::Normal);
            }
        }
        self.feedback = Some(feedback);
        self.force_keyboard_focus_sync();
        self.schedule_render();
    }

    fn feedback_system_details(&self) -> String {
        // Read only standardized OS identity fields. Never include arbitrary
        // os-release values, output names, configuration or process environment.
        let release = std::fs::read_to_string("/etc/os-release").unwrap_or_default();
        let value = |key: &str| {
            release.lines().find_map(|line| {
                line.strip_prefix(key).and_then(|line| line.strip_prefix('=')).map(|value| {
                    value
                        .trim_matches(['\'', '"'])
                        .chars()
                        .filter(|character| !character.is_control())
                        .take(120)
                        .collect::<String>()
                })
            })
        };
        let backend = if self.headless.is_some() {
            "headless"
        } else if self.nested {
            "nested"
        } else {
            "DRM/KMS"
        };
        let mut details = format!(
            "OS: {} {}\nArchitecture: {}\nBackend: {backend}\n",
            value("ID").unwrap_or_else(|| std::env::consts::OS.into()),
            value("VERSION_ID").unwrap_or_else(|| "unknown version".into()),
            std::env::consts::ARCH,
        );
        for (index, output) in self.all_outputs().iter().enumerate() {
            if let Some(mode) = output.current_mode() {
                let _ = writeln!(
                    details,
                    "Output {}: {}x{} pixels, scale {}",
                    index + 1,
                    mode.size.w,
                    mode.size.h,
                    output.current_scale().fractional_scale(),
                );
            }
        }
        details
    }

    fn feedback_layout(&self) -> Layout {
        let screen = self.output_rect();
        let width = (screen.w - 24.0).clamp(1.0, 720.0);
        let height = (screen.h - 24.0).clamp(1.0, 620.0);
        let panel = Rect::new(screen.x + (screen.w - width) / 2.0, screen.y + (screen.h - height) / 2.0, width, height);
        let left = panel.x + 16.0;
        let inner = (width - 32.0).max(1.0);
        let tight = height < 300.0;
        let top = panel.y + if tight { 44.0 } else { 80.0 };
        let bottom = panel.bottom() - if tight { 40.0 } else { 48.0 };
        let button_h = if tight { 28.0 } else { 36.0 };
        let details = Rect::new(left, bottom - 40.0, inner, 28.0);
        let shot = Rect::new(left, details.y - SHOT_ROW - 4.0, inner, SHOT_ROW);
        let conversation = self
            .feedback
            .as_ref()
            .is_some_and(|feedback| feedback.conversation.is_some())
            .then(|| Rect::new(left, shot.y - 32.0, inner, 28.0));
        let above = conversation.unwrap_or(shot).y;
        let title = Rect::new(left, top + 16.0, inner, 28.0);
        let message_top = title.bottom() + 30.0;
        let message = Rect::new(left, message_top, inner, (above - message_top - 12.0).max(1.0));
        let review = self.feedback.as_ref().is_some_and(|feedback| feedback.review);
        let relay = self.feedback.as_ref().map_or(&Relay::Idle, |feedback| &feedback.relay);
        // Once it is on its way, what was sent cannot change.
        let settled = relay.settled();
        let mut controls = if review { Vec::new() } else { vec![(Action::Title, title), (Action::Message, message)] };
        if let Some(conversation) = conversation.filter(|_| !settled) {
            controls.push((Action::Conversation, conversation));
        }
        // The screenshot's buttons, at the end of its row; the review only
        // shows the picture.
        let attached =
            self.feedback.as_ref().is_some_and(|feedback| matches!(feedback.screenshot, Screenshot::Attached(_)));
        let shot_buttons: &[(Action, f64)] = if review {
            &[]
        } else if attached {
            &[(Action::EditShot, 72.0), (Action::RemoveShot, 88.0)]
        } else {
            &[(Action::AddShot, 156.0)]
        };
        let mut shot_x = shot.right() - 6.0 - shot_buttons.iter().map(|(_, width)| width + 6.0).sum::<f64>() + 6.0;
        for (action, width) in shot_buttons {
            let width = width.min(inner / 2.0);
            controls.push((*action, Rect::new(shot_x, shot.y + (shot.h - 30.0) / 2.0, width, 30.0)));
            shot_x += width + 6.0;
        }
        if !settled {
            controls.push((Action::Details, details));
        }
        // Buttons sit together on the right, the step forward last, and
        // shrink alike when the screen is narrow.
        let buttons = buttons(review, self.config.file.feedback.endpoint().is_some(), relay);
        let gap = 8.0;
        let gaps = gap * (buttons.len() - 1) as f64;
        let natural: f64 = buttons.iter().map(|(_, width)| width).sum();
        let shrink = ((inner - gaps) / natural).min(1.0);
        let mut button_x = panel.right() - 16.0 - natural * shrink - gaps;
        for (action, width) in buttons {
            controls.push((*action, Rect::new(button_x, bottom, width * shrink, button_h)));
            button_x += width * shrink + gap;
        }
        Layout {
            panel,
            title,
            message,
            preview: Rect::new(left, top, inner, (above - top - 20.0).max(1.0)),
            shot,
            controls,
        }
    }

    pub(crate) fn feedback_pointer_target(&self, point: Point) -> Option<PointerTarget> {
        self.feedback.as_ref()?;
        self.feedback_layout().controls.into_iter().find_map(|(action, rect)| {
            rect.contains(point).then(|| {
                if matches!(action, Action::Title | Action::Message) {
                    PointerTarget::new(rect, action, smithay::input::pointer::CursorIcon::Text)
                } else {
                    PointerTarget::button(rect, action)
                }
            })
        })
    }

    /// The preview is literal text, including blank lines.
    fn feedback_lines(&self, width: f64) -> Vec<String> {
        let Some(feedback) = &self.feedback else { return Vec::new() };
        let preview = match &feedback.relay {
            Relay::Sent { filed, copied } => sent_text(filed, *copied),
            _ => format!("Title:\n{}\n\nBody:\n{}", feedback.title.text, feedback.body()),
        };
        self.feedback_text_rows(&preview, width).into_iter().map(|range| preview[range].to_string()).collect()
    }

    /// Rows of the message field and the preview, wrapped between words to
    /// the width the text is drawn in.
    fn feedback_text_rows(&self, text: &str, width: f64) -> Vec<Range<usize>> {
        self.text.borrow_mut().rows(text, &self.theme.font, self.theme.font_size, (width - 16.0).max(1.0) as f32)
    }

    pub(crate) fn feedback_scroll(&mut self, amount: i32) {
        let layout = self.feedback_layout();
        if self.feedback.as_ref().is_some_and(|feedback| !feedback.review) {
            let rows = self
                .feedback_text_rows(&self.feedback.as_ref().expect("feedback is open").message.text, layout.message.w)
                .len();
            let visible = (layout.message.h / self.feedback_line_height()).floor().max(1.0) as usize;
            if let Some(feedback) = &mut self.feedback {
                feedback.edit_scroll =
                    feedback.edit_scroll.saturating_add_signed(amount as isize).min(rows.saturating_sub(visible));
            }
            self.schedule_render();
            return;
        }
        let rows = self.feedback_lines(layout.preview.w).len();
        let visible = ((layout.preview.h - 12.0) / self.feedback_line_height()).floor().max(1.0) as usize;
        if let Some(feedback) = &mut self.feedback {
            feedback.scroll = feedback.scroll.saturating_add_signed(amount as isize).min(rows.saturating_sub(visible));
        }
        self.schedule_render();
    }

    fn feedback_line_height(&self) -> f64 {
        f64::from(self.theme.font_size) * 1.5
    }

    pub(crate) fn feedback_key(&mut self, sym: u32, mods: Mods) {
        // The keypad's arrows move between the message's rows too.
        let sym = crate::text_input::plain(sym);
        let layout = self.feedback_layout();
        let Some(feedback) = &mut self.feedback else { return };
        feedback.edited = Instant::now();
        feedback.repeat_text = !feedback.review && matches!(feedback.selected, Action::Title | Action::Message);
        feedback.selecting = None;
        if sym == keysyms::KEY_Escape {
            if feedback.relay.settled() {
                self.close_feedback()
            } else if feedback.review {
                self.feedback_activate(Action::Edit)
            } else {
                self.close_feedback()
            }
            return;
        }
        if matches!(sym, keysyms::KEY_Tab | keysyms::KEY_ISO_Left_Tab) {
            let count = layout.controls.len();
            let current = layout.controls.iter().position(|(action, _)| *action == feedback.selected).unwrap_or(0);
            let next = (current + if mods.shift || sym == keysyms::KEY_ISO_Left_Tab { count - 1 } else { 1 }) % count;
            feedback.selected = layout.controls[next].0;
        } else if !feedback.review && matches!(feedback.selected, Action::Title | Action::Message) {
            let title = feedback.selected == Action::Title;
            let target = crate::launcher::Paste::Feedback(feedback.epoch, title);
            let input = if title { &mut feedback.title } else { &mut feedback.message };
            match sym {
                keysyms::KEY_Return | keysyms::KEY_KP_Enter if title => feedback.selected = Action::Message,
                // Between the message's rows, which only its layout knows.
                keysyms::KEY_Up | keysyms::KEY_Down | keysyms::KEY_Page_Up | keysyms::KEY_Page_Down if !title => {
                    self.feedback_move_vertical(sym, mods.shift);
                }
                _ => {
                    let key = input.key(&mut feedback.compose, sym, mods);
                    self.field_clipboard(key.clipboard, target);
                }
            }
        } else {
            match sym {
                keysyms::KEY_Return | keysyms::KEY_KP_Enter | keysyms::KEY_space => {
                    let action = feedback.selected;
                    self.feedback_activate(action);
                }
                keysyms::KEY_Up => self.feedback_scroll(-1),
                keysyms::KEY_Down => self.feedback_scroll(1),
                keysyms::KEY_Page_Up => self.feedback_scroll(-8),
                keysyms::KEY_Page_Down => self.feedback_scroll(8),
                keysyms::KEY_Home => self.feedback_scroll(i32::MIN),
                keysyms::KEY_End => self.feedback_scroll(i32::MAX),
                _ => {}
            }
        }
        self.feedback_keep_caret();
        self.schedule_render();
    }

    pub(crate) fn feedback_key_repeats(&self, sym: u32, mods: Mods) -> bool {
        self.feedback.as_ref().is_some_and(|feedback| {
            if feedback.repeat_text && !feedback.review && matches!(feedback.selected, Action::Title | Action::Message)
            {
                crate::key_repeat::edits(sym, mods)
            } else {
                matches!(sym, keysyms::KEY_Up | keysyms::KEY_Down | keysyms::KEY_Page_Up | keysyms::KEY_Page_Down)
            }
        })
    }

    fn feedback_move_vertical(&mut self, sym: u32, extend: bool) {
        let layout = self.feedback_layout();
        let Some(feedback) = &self.feedback else { return };
        let rows = self.feedback_text_rows(&feedback.message.text, layout.message.w);
        let current = rows.iter().rposition(|range| range.start <= feedback.message.cursor).unwrap_or(0);
        let column = feedback.message.text[rows[current].start..feedback.message.cursor].chars().count();
        let page = (layout.message.h / self.feedback_line_height()).floor().max(1.0) as usize;
        let amount = if matches!(sym, keysyms::KEY_Page_Up | keysyms::KEY_Page_Down) { page } else { 1 };
        let next = if matches!(sym, keysyms::KEY_Up | keysyms::KEY_Page_Up) {
            current.saturating_sub(amount)
        } else {
            (current + amount).min(rows.len() - 1)
        };
        let line = &feedback.message.text[rows[next].clone()];
        let offset = line.char_indices().nth(column).map_or(line.len(), |(offset, _)| offset);
        let position = rows[next].start + offset;
        if let Some(feedback) = &mut self.feedback {
            feedback.message.move_to(position, extend);
        }
    }

    fn feedback_keep_caret(&mut self) {
        let layout = self.feedback_layout();
        let Some(feedback) = &self.feedback else { return };
        if feedback.review || feedback.selected != Action::Message {
            return;
        }
        let rows = self.feedback_text_rows(&feedback.message.text, layout.message.w);
        let caret = rows.iter().rposition(|range| range.start <= feedback.message.cursor).unwrap_or(0);
        let visible = (layout.message.h / self.feedback_line_height()).floor().max(1.0) as usize;
        if let Some(feedback) = &mut self.feedback {
            if caret < feedback.edit_scroll {
                feedback.edit_scroll = caret;
            } else if caret >= feedback.edit_scroll + visible {
                feedback.edit_scroll = caret + 1 - visible;
            }
        }
    }

    pub(crate) fn feedback_insert_paste(&mut self, epoch: u64, title: bool, text: &str) {
        let Some(feedback) = &mut self.feedback else { return };
        if feedback.epoch != epoch || feedback.review {
            return;
        }
        let input = if title { &mut feedback.title } else { &mut feedback.message };
        input.paste(text);
        feedback.edited = Instant::now();
        self.feedback_keep_caret();
        self.schedule_render();
    }

    fn feedback_cursor_at(&mut self, action: Action, point: Point, extend: bool) {
        let layout = self.feedback_layout();
        let Some(feedback) = &self.feedback else { return };
        let title = action == Action::Title;
        let rect = if title { layout.title } else { layout.message };
        let input = if title { &feedback.title } else { &feedback.message };
        let rows = if title {
            std::iter::once(0..input.text.len()).collect()
        } else {
            self.feedback_text_rows(&input.text, rect.w)
        };
        let index = if title {
            0
        } else {
            (feedback.edit_scroll + ((point.y - rect.y).max(0.0) / self.feedback_line_height()) as usize)
                .min(rows.len() - 1)
        };
        let range = &rows[index];
        let byte = self.text.borrow_mut().field_hit(
            &input.text[range.clone()],
            &self.theme.font,
            self.theme.font_size,
            (rect.w - 16.0).max(1.0) as f32,
            input.cursor.saturating_sub(range.start).min(range.len()),
            (point.x - rect.x - 8.0) as f32,
        );
        if let Some(feedback) = &mut self.feedback {
            feedback.selected = action;
            feedback.edited = Instant::now();
            let input = if title { &mut feedback.title } else { &mut feedback.message };
            input.press(range.start + byte, extend);
        }
        self.feedback_keep_caret();
        self.schedule_render();
    }

    pub(crate) fn feedback_motion(&mut self, point: Point) {
        if let Some(action) = self.feedback.as_ref().and_then(|feedback| feedback.selecting) {
            self.feedback_cursor_at(action, point, true);
        }
    }

    pub(crate) fn feedback_release(&mut self) {
        let Some(feedback) = &mut self.feedback else { return };
        let selected = match feedback.selecting.take() {
            Some(Action::Title) => feedback.title.selected_text(),
            Some(_) => feedback.message.selected_text(),
            None => None,
        };
        self.offer_primary(selected);
    }

    pub(crate) fn feedback_elements(&self, renderer: &mut GlesRenderer) -> Vec<OutputElement> {
        let Some(feedback) = self.feedback.as_ref() else { return Vec::new() };
        let layout = self.feedback_layout();
        let theme = &self.theme;
        let mut painter = Painter::new(self, renderer);
        painter.fill(self.output_rect(), crate::theme::Colour([0.0, 0.0, 0.0, 0.62]), 0.0);
        painter.frosted(layout.panel, Shape::filled(theme.popup(), theme.radius));
        let label = |top, height| Rect::new(layout.panel.x + 16.0, layout.panel.y + top, layout.panel.w - 32.0, height);
        let offered = self.config.file.feedback.endpoint().is_some();
        let problem = self.config.file.feedback.problem();
        let (heading, line, failed) = headings(feedback.review, offered, &feedback.relay, problem.as_deref());
        let roomy = layout.panel.h >= 300.0;
        // A failure, and what is public, are said even where there is no
        // room for the second line.
        let public = offered && feedback.review && matches!(feedback.relay, Relay::Idle | Relay::Failed(_));
        if (failed || public) && !roomy {
            painter.text(&line, label(8.0, 36.0), Style::new(theme.font_size, theme.warning).lines(2));
        } else {
            painter.text(heading, label(12.0, 32.0), Style::new(theme.font_size * 1.4, theme.text).weight(300));
        }
        if roomy {
            let colour = if failed { theme.warning } else { theme.muted };
            painter.text(&line, label(44.0, 32.0), Style::new(theme.font_size, colour).lines(2));
        }
        let sent = matches!(feedback.relay, Relay::Sent { .. });
        for (action, rect) in &layout.controls {
            let selected = feedback.selected == *action;
            match action {
                Action::Title | Action::Message => {}
                Action::Conversation | Action::Details => {
                    if selected {
                        painter.shape(
                            *rect,
                            Shape {
                                border_width: 1.0,
                                border: theme.accent,
                                ..Shape::filled(crate::theme::Colour::TRANSPARENT, 6.0)
                            },
                        );
                    }
                    let track = Rect::new(rect.x + 8.0, rect.y + (rect.h - 20.0) / 2.0, 36.0, 20.0);
                    let (checked, text) = match action {
                        Action::Conversation => {
                            (feedback.with_conversation, "Include the last Wizard question and answer")
                        }
                        _ => (feedback.details.is_some(), "Include system details"),
                    };
                    crate::panel::draw_switch(&mut painter, track, checked, false, true);
                    let label =
                        Rect::new(track.right() + 12.0, rect.y, (rect.right() - track.right() - 20.0).max(1.0), rect.h);
                    painter.text(text, label, Style::new(theme.font_size, theme.text));
                }
                _ => {
                    let primary =
                        matches!(action, Action::Review | Action::Open) || (sent && *action == Action::Cancel);
                    let text = match action {
                        Action::Cancel if feedback.relay.settled() => "Close",
                        Action::Cancel => "Cancel",
                        Action::Send if matches!(feedback.relay, Relay::Failed(_)) => "Try again",
                        Action::Send => "Send publicly",
                        Action::CopyLink if matches!(feedback.relay, Relay::Sent { copied: true, .. }) => "Copied",
                        Action::CopyLink => "Copy link",
                        Action::OpenIssue => "Open issue",
                        Action::Review => "Review",
                        Action::Edit | Action::EditShot => "Edit",
                        Action::AddShot => "Add screenshot...",
                        Action::RemoveShot => "Remove",
                        _ => "Open in browser",
                    };
                    let look = if primary { Look::Primary } else { Look::Plain };
                    let hover = rect.contains(Point::new(self.pointer.x, self.pointer.y));
                    painter.button(*rect, Button::new(text, look).focused(selected), hover);
                }
            }
        }
        let buttons = layout
            .controls
            .iter()
            .filter(|(action, _)| matches!(action, Action::AddShot | Action::EditShot | Action::RemoveShot))
            .map(|(_, rect)| rect.x)
            .fold(layout.shot.right(), f64::min);
        // Once it is on its way the row only shows a picture that went along.
        if !feedback.relay.settled() || (!sent && matches!(feedback.screenshot, Screenshot::Attached(_))) {
            self.draw_feedback_shot(&mut painter, layout.shot, buttons);
        }
        if !feedback.review {
            for (action, rect, label, placeholder) in [
                (Action::Title, layout.title, "Title", "Short summary"),
                (
                    Action::Message,
                    layout.message,
                    "Feedback",
                    "What happened, or what would you like Tileception to do?",
                ),
            ] {
                painter.text(
                    label,
                    Rect::new(rect.x, rect.y - 18.0, rect.w, 16.0),
                    Style::new(theme.font_size * 0.85, theme.muted),
                );
                self.draw_feedback_field(&mut painter, action, rect, placeholder);
            }
            return painter.finish();
        }
        painter.fill(layout.preview, theme.background, 4.0);
        let rows = self.feedback_lines(layout.preview.w);
        let line_height = self.feedback_line_height();
        // The text sits a little in from the box's top and bottom edges.
        let visible = ((layout.preview.h - 12.0) / line_height).floor().max(1.0) as usize;
        let scroll = feedback.scroll.min(rows.len().saturating_sub(visible));
        painter.clipped(layout.preview, |painter| {
            for (index, row) in rows.iter().skip(scroll).take(visible).enumerate() {
                painter.text_font(
                    row,
                    Rect::new(
                        layout.preview.x + 8.0,
                        layout.preview.y + 6.0 + index as f64 * line_height,
                        layout.preview.w - 16.0,
                        line_height,
                    ),
                    Style::new(theme.font_size, theme.text),
                    &theme.font,
                );
            }
        });
        if rows.len() > visible {
            let last = (scroll + visible).min(rows.len());
            painter.text(
                &format!("Lines {}\u{2013}{last} of {} \u{00b7} Up/Down to scroll", scroll + 1, rows.len()),
                Rect::new(layout.preview.x, layout.preview.bottom() + 2.0, layout.preview.w, 18.0),
                Style::new(theme.font_size * 0.8, theme.muted),
            );
        }
        painter.finish()
    }

    /// The screenshot's row up to its buttons at `end`: the thumbnail, if
    /// one is attached, and what it is.
    fn draw_feedback_shot(&self, painter: &mut Painter<'_>, rect: Rect, end: f64) {
        let Some(feedback) = &self.feedback else { return };
        let theme = &self.theme;
        let mut left = rect.x + 8.0;
        let note = match &feedback.screenshot {
            Screenshot::Attached(shot) => {
                let picture = Rect::new(left, rect.y + 2.0, (rect.h - 4.0) * 1.6, rect.h - 4.0);
                // Shrunk to fit whole, so all of what is sent can be seen.
                let (width, height) = fit_preview(shot.preview_size, (picture.w - 2.0, picture.h - 2.0));
                let corner = (picture.x + (picture.w - width) / 2.0, picture.y + (picture.h - height) / 2.0);
                painter.fill(Rect::new(corner.0 - 1.0, corner.1 - 1.0, width + 2.0, height + 2.0), theme.border, 3.0);
                let pixels = (f64::from(shot.preview_size.0.max(1)), f64::from(shot.preview_size.1.max(1)));
                painter.image_scaled(&shot.preview, pixels, Rect::new(corner.0, corner.1, width, height));
                left = picture.right() + 10.0;
                let doctor = if shot.includes_wizard { ", with the Wizard" } else { "" };
                format!("{} x {}, attached{doctor}", shot.size.0, shot.size.1)
            }
            Screenshot::Off => "Capture an area, annotate, or blur private details".into(),
            Screenshot::Dropped => "Screenshot removed because it included the Wizard. Add it again.".into(),
        };
        let width = (end - 8.0 - left).max(1.0);
        let half = rect.h / 2.0;
        painter.text("Screenshot", Rect::new(left, rect.y + 1.0, width, half), Style::new(theme.font_size, theme.text));
        painter.text(
            &note,
            Rect::new(left, rect.y + half - 1.0, width, half),
            Style::new(theme.font_size * 0.85, theme.muted),
        );
    }

    fn draw_feedback_field(&self, painter: &mut Painter<'_>, action: Action, rect: Rect, placeholder: &str) {
        let Some(feedback) = &self.feedback else { return };
        let title = action == Action::Title;
        let input = if title { &feedback.title } else { &feedback.message };
        let focused = feedback.selected == action;
        let theme = &self.theme;
        painter.shape(
            rect,
            Shape {
                radius: 4.0,
                border_width: 1.0,
                border: if focused { theme.accent } else { theme.border },
                ..Shape::filled(theme.background, 4.0)
            },
        );
        let rows = if title {
            std::iter::once(0..input.text.len()).collect()
        } else {
            self.feedback_text_rows(&input.text, rect.w)
        };
        let first = if title { 0 } else { feedback.edit_scroll.min(rows.len() - 1) };
        let height = if title { rect.h } else { self.feedback_line_height() };
        let visible = (rect.h / height).floor().max(1.0) as usize;
        let caret = rows.iter().rposition(|range| range.start <= input.cursor).unwrap_or(0);
        painter.clipped(rect, |painter| {
            if input.text.is_empty() {
                painter.text(
                    placeholder,
                    Rect::new(rect.x + 8.0, rect.y, rect.w - 16.0, height),
                    Style::new(theme.font_size, theme.muted),
                );
            }
            for (index, range) in rows.iter().enumerate().skip(first).take(visible) {
                let field = self.text.borrow_mut().field(
                    &input.text[range.clone()],
                    &theme.font,
                    theme.font_size,
                    theme.text,
                    (rect.w - 16.0).max(1.0) as f32,
                    crate::text::Field {
                        cursor: input.cursor.saturating_sub(range.start).min(range.len()),
                        anchor: input
                            .anchor
                            .filter(|_| focused)
                            .map(|anchor| anchor.saturating_sub(range.start).min(range.len())),
                        visible: focused && index == caret && feedback.edited.elapsed().as_millis() % 1000 < 600,
                        accent: theme.accent.straight_rgba8(),
                    },
                );
                if let Some(image) = field {
                    painter.image(
                        &image.buffer,
                        (rect.x + 8.0, rect.y + (index - first) as f64 * height + (height - image.height) / 2.0),
                    );
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_query_values() {
        assert_eq!(encode("a b&c=d/é"), "a%20b%26c%3Dd%2F%C3%A9");
        assert_eq!(encode("plain-text_1.0~"), "plain-text_1.0~");
    }

    #[test]
    fn fills_in_the_issue() {
        let url = issue_url("Zoom is slow");
        assert!(
            url.starts_with(&format!("{NEW_ISSUE}?template=feedback.md&labels=feedback&title=Zoom%20is%20slow&body="))
        );
        assert!(url.contains(&encode(env!("CARGO_PKG_VERSION"))));
        assert!(!url.contains(' ') && !url.contains('\n'));
    }

    #[test]
    fn adds_the_conversation_before_details() {
        let body = issue_body("Broken", None, Some("Last Wizard question:\nWhy?\n"), Some("OS: test\n"));
        let version = format!("Tileception {}\n", env!("CARGO_PKG_VERSION"));
        assert_eq!(
            body,
            format!("Broken\n\n---\n{version}\nLast Wizard question:\nWhy?\n\nSystem details:\nOS: test\n")
        );
        assert_eq!(issue_body("Broken", None, None, None), format!("Broken\n\n---\n{version}"));
    }

    #[test]
    fn fits_the_whole_preview() {
        assert_eq!(fit_preview((240, 150), (300.0, 200.0)), (240.0, 150.0));
        assert_eq!(fit_preview((240, 150), (240.0, 75.0)), (120.0, 75.0));
        assert_eq!(fit_preview((240, 150), (60.0, 150.0)), (60.0, 37.5));
    }

    #[test]
    fn notes_where_the_screenshot_goes() {
        let version = format!("Tileception {}\n", env!("CARGO_PKG_VERSION"));
        let path = "/tmp/shot.png";
        let note = screenshot_note(path);
        assert!(note.starts_with("<!--") && note.ends_with("-->") && note.contains(path));
        assert_eq!(issue_body("Broken", Some(path), None, None), format!("Broken\n\n{note}\n\n---\n{version}"));
        assert_eq!(issue_body("", Some(path), None, None), format!("{note}\n\n---\n{version}"));
    }

    #[test]
    fn saves_the_screenshot_for_this_user_alone() {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(screenshot_name(1000), "tileception-feedback-screenshot-1000.png");
        assert!(screenshot_path().starts_with(std::env::temp_dir()));
        let dir = std::env::temp_dir().join(format!("tileception-feedback-save-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a folder");
        let path = dir.join(screenshot_name(1000));
        save_screenshot(&path, b"first").expect("saved");
        save_screenshot(&path, b"second").expect("replaced");
        assert_eq!(std::fs::read(&path).expect("read"), b"second");
        assert_eq!(std::fs::metadata(&path).expect("metadata").permissions().mode() & 0o777, 0o600);
        // A link put there is replaced, not followed.
        let elsewhere = dir.join("elsewhere");
        std::fs::write(&elsewhere, b"keep").expect("written");
        std::fs::remove_file(&path).expect("removed");
        std::os::unix::fs::symlink(&elsewhere, &path).expect("linked");
        save_screenshot(&path, b"third").expect("saved over the link");
        assert_eq!(std::fs::read(&elsewhere).expect("read"), b"keep");
        assert_eq!(std::fs::read(&path).expect("read"), b"third");
        assert!(!std::fs::symlink_metadata(&path).expect("metadata").file_type().is_symlink());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn relay(address: &str) -> Option<String> {
        FeedbackConfig { relay: address.into() }.endpoint()
    }

    #[test]
    fn a_relay_is_offered_only_for_a_web_address() {
        assert_eq!(relay(""), None);
        assert_eq!(relay("   "), None);
        assert_eq!(relay("feedback.example.org"), None);
        assert_eq!(relay("https://"), None);
        assert_eq!(relay("file:///etc/passwd"), None);
        assert_eq!(relay("https://feedback.example.org/a b"), None);
        assert_eq!(relay("https://feedback.example.org").as_deref(), Some("https://feedback.example.org/v1/feedback"));
        assert_eq!(relay(" http://127.0.0.1:8080/ ").as_deref(), Some("http://127.0.0.1:8080/v1/feedback"));
        assert_eq!(
            relay("https://example.org/relay/v1/feedback").as_deref(),
            Some("https://example.org/relay/v1/feedback")
        );
        assert_eq!(FeedbackConfig::default().relay, "");
    }

    fn problem(address: &str) -> Option<String> {
        FeedbackConfig { relay: address.into() }.problem()
    }

    #[test]
    fn a_relay_must_use_https_unless_it_is_on_this_machine() {
        // Feedback, screenshots and Wizard exchanges must not cross a
        // network unencrypted.
        for address in [
            "http://feedback.example.org",
            "http://192.0.2.7:8080",
            "http://localhost.example.org",
            "http://127.0.0.1.example.org",
            // Before the `@` is a user name, not the host.
            "http://127.0.0.1@feedback.example.org/",
            "http://localhost:80@feedback.example.org/",
            "http://10.0.0.1/relay",
            "http://[2001:db8::1]:8080",
            "HTTP://feedback.example.org",
        ] {
            assert_eq!(relay(address), None, "{address}");
            let reason = problem(address).unwrap_or_default();
            assert!(reason.contains("https://"), "{address}: {reason}");
        }
        for address in [
            "http://localhost",
            "http://LOCALHOST:8080/relay",
            "http://127.0.0.1:8080",
            "http://127.1.2.3",
            "http://[::1]:8080",
            "http://user@localhost:8080",
            "https://feedback.example.org",
        ] {
            assert!(relay(address).is_some(), "{address}");
            assert_eq!(problem(address), None, "{address}");
        }
        // Said in words for the dialog; a relay that is not set is no problem.
        assert_eq!(problem(""), None);
        assert!(problem("feedback.example.org").is_some_and(|reason| reason.contains("https://")));
        assert!(problem("https://").is_some());
        assert!(problem("https:///relay").is_some_and(|reason| reason.contains("host")));
        assert!(problem("https://a b").is_some_and(|reason| reason.contains("spaces")));
        assert!(problem("ftp://example.org").is_some());
    }

    fn written(title: &str, message: &str) -> Feedback {
        let mut feedback = Feedback::new(title, Some("Last Wizard question:\nWhy?\n".into()));
        feedback.message.paste(message);
        feedback
    }

    #[test]
    fn builds_the_relays_request() {
        let endpoint = "https://feedback.example.org/v1/feedback";
        let version = format!("Tileception {}\n", env!("CARGO_PKG_VERSION"));
        let mut feedback = written(" Zoom is slow ", "It stutters.\nOn battery.");
        let plain = feedback.outgoing(endpoint.into()).expect("ready to send");
        assert_eq!(plain.endpoint, endpoint);
        assert_eq!(plain.title, "Zoom is slow");
        // Neither the conversation nor the details go unless chosen, and
        // the body has no note about pasting a screenshot.
        assert_eq!(plain.body, format!("It stutters.\nOn battery.\n\n---\n{version}"));
        assert_eq!(
            plain.json(),
            serde_json::json!({ "title": "Zoom is slow", "body": plain.body, "website": "" }),
            "nothing but what the review showed"
        );

        feedback.with_conversation = true;
        feedback.details = Some("OS: test\n".into());
        let mut full = feedback.outgoing(endpoint.into()).expect("ready to send");
        assert!(full.body.ends_with(&format!("{version}\nLast Wizard question:\nWhy?\n")));
        full.png = Some(Arc::from(&b"\x89PNG\r\n\x1a\n"[..]));
        let json = full.json();
        assert_eq!(json["details"], "OS: test\n");
        assert_eq!(json["screenshot"], "iVBORw0KGgo=");
        assert_eq!(json["website"], "");
    }

    #[test]
    fn reads_the_relays_answer() {
        let filed = relay_reply(201, r#"{"url":"https://github.com/o/r/issues/12","number":12,"screenshot":null}"#);
        assert_eq!(filed, Ok(Filed { url: "https://github.com/o/r/issues/12".into(), number: Some(12) }));
        assert_eq!(
            relay_reply(200, r#"{"url":"http://localhost/issues/1"}"#),
            Ok(Filed { url: "http://localhost/issues/1".into(), number: None })
        );
        // Only a plain web address is ever opened or copied.
        for answer in [
            r#"{"url":"file:///etc/passwd"}"#,
            r#"{"url":"javascript:alert(1)"}"#,
            r#"{"url":"https://example.org/a b"}"#,
            r#"{"number":3}"#,
            "<html>welcome</html>",
            "",
        ] {
            assert_eq!(relay_reply(201, answer), Err("The relay did not say where the issue is.".into()), "{answer}");
        }
        // The relay's own words are shown, on one line and not too long.
        assert_eq!(
            relay_reply(429, r#"{"error":"rate_limited","message":"Try again in\n 42 minutes."}"#),
            Err("Try again in 42 minutes.".into())
        );
        let long = format!(r#"{{"message":"{}"}}"#, "x".repeat(500));
        assert_eq!(relay_reply(422, &long).expect_err("an error").chars().count(), 241);
        assert_eq!(relay_reply(502, "<html>Bad Gateway</html>"), Err("The relay answered with error 502.".into()));
        assert_eq!(relay_reply(500, r#"{"message":""}"#), Err("The relay answered with error 500.".into()));
    }

    #[test]
    fn sending_moves_through_its_states() {
        let endpoint = || "https://feedback.example.org/v1/feedback".to_string();
        // Nothing is sent without a title and a text; the reason shows as a failure.
        let mut empty = written("", "Text");
        assert_eq!(empty.start_sending(endpoint()), None);
        assert!(matches!(&empty.relay, Relay::Failed(message) if message.contains("title")));
        let mut untold = written("Title", "  ");
        assert_eq!(untold.start_sending(endpoint()), None);
        assert!(matches!(&untold.relay, Relay::Failed(message) if message.contains("feedback")));

        let mut feedback = written("Zoom is slow", "It stutters.");
        // An answer nobody waits for changes nothing.
        assert!(!feedback.sent(Err("late".into())));
        assert_eq!(feedback.relay, Relay::Idle);
        let outgoing = feedback.start_sending(endpoint()).expect("sending");
        assert_eq!(feedback.relay, Relay::Sending);
        assert!(feedback.review && feedback.selected == Action::Cancel);
        // Not twice at once.
        assert_eq!(feedback.start_sending(endpoint()), None);
        assert_eq!(feedback.relay, Relay::Sending);

        // A failure keeps the text and offers to try again.
        assert!(feedback.sent(Err("The relay took this feedback for spam.".into())));
        assert_eq!(feedback.relay, Relay::Failed("The relay took this feedback for spam.".into()));
        assert!(feedback.selected == Action::Send);
        assert_eq!(feedback.message.text, "It stutters.");
        assert_eq!(feedback.start_sending(endpoint()), Some(outgoing));

        let filed = Filed { url: "https://github.com/o/r/issues/12".into(), number: Some(12) };
        assert!(feedback.sent(Ok(filed.clone())));
        assert_eq!(feedback.relay, Relay::Sent { filed, copied: false });
        assert!(feedback.selected == Action::OpenIssue);
        // Once filed it is not sent again.
        assert_eq!(feedback.start_sending(endpoint()), None);
        assert!(!feedback.sent(Err("late".into())));
    }

    #[test]
    fn offers_the_buttons_of_each_state() {
        let actions = |review, relay, state: &Relay| -> Vec<Action> {
            buttons(review, relay, state).iter().map(|(action, _)| *action).collect()
        };
        let sent = Relay::Sent { filed: Filed { url: "https://example.org/1".into(), number: None }, copied: false };
        let failed = Relay::Failed("no".into());
        assert!(actions(false, true, &Relay::Idle) == [Action::Cancel, Action::Review]);
        // Without a relay the review is as it always was.
        assert!(actions(true, false, &Relay::Idle) == [Action::Cancel, Action::Edit, Action::Open]);
        assert!(actions(true, true, &Relay::Idle) == [Action::Cancel, Action::Edit, Action::Send, Action::Open]);
        // After a failure: edit, try again, or fall back to the browser.
        assert!(actions(true, true, &failed) == [Action::Cancel, Action::Edit, Action::Send, Action::Open]);
        assert!(actions(true, true, &Relay::Sending) == [Action::Cancel]);
        assert!(actions(true, true, &sent) == [Action::CopyLink, Action::OpenIssue, Action::Cancel]);
        // The four of the review fit the dialog at its narrowest full width.
        let widths: f64 = buttons(true, true, &Relay::Idle).iter().map(|(_, width)| width + 8.0).sum();
        assert!(widths <= 720.0 - 32.0);
    }

    #[test]
    fn says_that_sending_is_public() {
        let (_, line, warning) = headings(true, true, &Relay::Idle, None);
        assert!(line.contains("public at once") && line.contains("screenshot") && !warning);
        assert!(!headings(true, false, &Relay::Idle, None).1.contains("public"));
        // Also where "Try again" sends it once more.
        let (heading, line, warning) = headings(true, true, &Relay::Failed("Try again in 5 minutes.".into()), None);
        assert_eq!(
            (heading, line.as_str(), warning),
            ("Send feedback", "Sending again is public at once. Not sent: Try again in 5 minutes.", true)
        );
        // A relay address that cannot be used is said, and nothing is offered.
        let (_, line, warning) =
            headings(false, false, &Relay::Idle, Some("The relay address must start with https://."));
        assert_eq!((line.as_str(), warning), ("The relay address must start with https://.", true));
        let filed = Filed { url: "https://github.com/o/r/issues/12".into(), number: Some(12) };
        let text = sent_text(&filed, false);
        assert!(text.contains("issue #12") && text.contains("public") && text.contains(&filed.url));
        assert!(!text.contains("clipboard") && sent_text(&filed, true).contains("clipboard"));
    }

    #[test]
    fn a_thumbnail_fits_the_row() {
        let (pixels, width, height) = thumbnail(vec![200; 1920 * 1080 * 4], 1920, 1080).expect("a thumbnail");
        assert!(width <= PREVIEW.0 && height <= PREVIEW.1);
        assert_eq!(pixels.len(), (width * height * 4) as usize);
        assert!(thumbnail(vec![0; 3], 4, 4).is_none());
    }
}
