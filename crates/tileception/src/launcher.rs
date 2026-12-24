//! The launcher (tap Super) and the welcome screen: app search with a small
//! persistent usage history, plus open windows, Tileception's own commands,
//! desktop actions, instant answers (sums, conversions, times, colours,
//! characters), paths and links, plugin results (such as `z words` for often
//! visited folders, from the bundled folders plugin), and `>` to run a
//! command and see its output.

mod paths;
mod prompt;
mod rows;

use std::{
    collections::HashMap,
    path::PathBuf,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};
use smithay::{
    backend::renderer::gles::GlesRenderer,
    input::keyboard::{keysyms, xkb},
};
use tileception_apps::{AppIndex, IconLookup, Usage};
use tileception_core::{Point, Rect, WindowId};

use smithay::wayland::selection::{
    SelectionTarget,
    data_device::{
        SelectionRequestError, current_data_device_selection_userdata, request_data_device_client_selection,
    },
    primary_selection::{
        SelectionRequestError as PrimaryRequestError, current_primary_selection_userdata,
        request_primary_client_selection, set_primary_selection,
    },
};

use crate::{
    Tileception,
    answers::{self, Answer, PathQuery, Place},
    power::PowerAction,
    read_slots::{ReadSlot, ReadSlots},
    render::OutputElement,
    shapes::Shape,
    theme::Colour,
    ui::{Align, IconState, Icons, LocalTime, Painter, Style, ease_out, glyph},
};

/// Clipboard contents the compositor owns itself: launcher text, a
/// screenshot from `tileception msg copy-image`, what another machine
/// offers (fetched when pasted), or what a program had copied, given back
/// after the clipboard was lent (see `clipboard`).
#[derive(Debug, Clone)]
pub enum Clip {
    Text(String),
    Png(std::sync::Arc<[u8]>),
    Remote(crate::handoff::RemoteClip),
    /// Each offered type with its data, in the order offered.
    Saved(std::sync::Arc<[(String, Vec<u8>)]>),
}

/// What a text field pastes, in order of preference.
const TEXT_TYPES: [&str; 4] = ["text/plain;charset=utf-8", "text/plain", "UTF8_STRING", "STRING"];

impl Clip {
    pub fn text(&self) -> Option<&str> {
        match self {
            Clip::Text(text) => Some(text),
            Clip::Saved(_) => TEXT_TYPES
                .iter()
                .find_map(|mime_type| self.bytes(mime_type))
                .and_then(|bytes| std::str::from_utf8(bytes).ok()),
            Clip::Png(_) | Clip::Remote(_) => None,
        }
    }

    /// What a paste as `mime_type` gets.
    pub(crate) fn bytes(&self, mime_type: &str) -> Option<&[u8]> {
        match self {
            Clip::Text(text) => Some(text.as_bytes()),
            Clip::Png(png) => Some(png),
            Clip::Saved(saved) => saved.iter().find(|(offered, _)| offered == mime_type).map(|(_, bytes)| &bytes[..]),
            Clip::Remote(_) => None,
        }
    }

    /// The text, or the picture where `pictures` are welcome, that one of
    /// Tileception's own fields pastes from this.
    fn pasted(&self, pictures: bool) -> Option<Clip> {
        match self {
            Clip::Text(_) => Some(self.clone()),
            // As before: a picture goes nowhere but the doctor's message.
            Clip::Png(_) => Some(self.clone()),
            Clip::Saved(_) => pictures
                .then(|| self.bytes("image/png"))
                .flatten()
                .map(|png| Clip::Png(png.into()))
                .or_else(|| self.text().map(|text| Clip::Text(text.into()))),
            Clip::Remote(_) => None,
        }
    }

    /// Serves the contents as `mime_type` without starting a Wayland client.
    /// Another machine's selection goes through `Tileception::handoff_fetch`
    /// instead.
    pub fn send(&self, mime_type: &str, pipe: std::os::fd::OwnedFd) {
        self.send_then(mime_type, pipe, || {});
    }

    /// [`Clip::send`], calling `written` once all of it was written.
    pub(crate) fn send_then(
        &self,
        mime_type: &str,
        pipe: std::os::fd::OwnedFd,
        written: impl FnOnce() + Send + 'static,
    ) {
        use std::io::Write;
        let hint = mime_type == PASSWORD_HINT && !matches!(self, Clip::Remote(_));
        if !hint && self.bytes(mime_type).is_none() {
            return;
        }
        let clip = self.clone();
        let mime_type = mime_type.to_owned();
        std::thread::spawn(move || {
            let bytes = match clip.bytes(&mime_type) {
                // What clipboard managers read to know they should skip it.
                _ if hint => b"secret".as_slice(),
                Some(bytes) => bytes,
                None => return,
            };
            if paste_pipe(pipe).write_all(bytes).is_ok() {
                written();
            }
        });
    }
}

/// Offered with a sensitive copy, saying `secret`, so clipboard managers and
/// clipboard persistence leave it alone (a KDE convention others follow).
pub(crate) const PASSWORD_HINT: &str = "x-kde-passwordManagerHint";

/// Opens the pipe a pasting program gave us for writing, in blocking mode.
/// Some programs (Chromium and Electron among them) create the pipe
/// nonblocking, and its file status flags come along with the descriptor.
/// Writing more than the pipe buffer (64 KiB) then fails with `WouldBlock`
/// and the paste arrives cut off. Writers run on their own threads, so
/// blocking until the reader catches up is what they should do.
pub(crate) fn paste_pipe(pipe: std::os::fd::OwnedFd) -> std::fs::File {
    use std::os::fd::AsRawFd;
    let descriptor = pipe.as_raw_fd();
    #[allow(unsafe_code, reason = "fcntl clears nonblocking mode on an owned paste pipe")]
    // SAFETY: the descriptor belongs to `pipe`, which is alive for both calls.
    unsafe {
        let flags = libc::fcntl(descriptor, libc::F_GETFL);
        if flags >= 0 && flags & libc::O_NONBLOCK != 0 {
            libc::fcntl(descriptor, libc::F_SETFL, flags & !libc::O_NONBLOCK);
        }
    }
    std::fs::File::from(pipe)
}

#[derive(Default, Serialize, Deserialize)]
struct StoredUsage {
    count: u32,
    last_used: u64,
}

/// Where a paste goes: the launcher as opened then, or the doctor (which
/// also takes pictures).
#[derive(Debug, Clone, Copy)]
pub enum Paste {
    Launcher(u64),
    Doctor,
    Settings(u64),
    /// The feedback dialog epoch and whether the destination is its title.
    Feedback(u64, bool),
    /// The rubber duck's question.
    Duck,
    /// A field of a launcher prompt: the prompt step's serial and the
    /// field, so a late paste never lands anywhere else.
    Prompt(u64, usize),
    /// The field of a bar chip's popover, such as the network's password,
    /// by its serial, so a late paste never lands in another one.
    Popover(u64),
    /// Text being typed onto an area screenshot.
    Shot,
    /// The time typed in the notification mode menu.
    NotificationMode,
    /// Active greeter/lock-screen input field (`true` for username, `false` for password).
    Greeter(bool),
}

/// One row of results.
#[derive(Debug, Clone, PartialEq)]
enum Entry {
    /// A desktop entry, by id.
    App(String),
    /// One of an app's desktop actions, by app id and index.
    Action {
        app: String,
        action: usize,
    },
    /// An open or minimized window: Enter flies there.
    Window(WindowId),
    /// A screen or window a program asks to share, by its index among the
    /// portal's choices.
    Source(usize),
    /// One of [`COMMANDS`].
    Command(usize),
    /// Something Enter copies.
    Answer(Answer),
    /// A file, folder or link Enter opens.
    Place(Place),
    /// The folder of a typed path, as typed, is slow to read.
    ReadingFolder(String),
    /// `>`: the command line to run.
    Run(String),
    /// "Ask the Wizard", with the question.
    Ask(String),
    /// One row of an app's details (Alt+Enter), by app id.
    Detail {
        app: String,
        row: Detail,
    },
    Plugin {
        plugin: String,
        row: crate::plugins::Row,
    },
    PluginStatus(String),
    /// Installing and managing plugins, under `plugins`.
    Manage(Manage),
    /// Something the update manager can do, under `up`.
    Update(UpdateRow),
}

/// Subtitle shown on plugin rows while an install/update task is running.
const FINISH_NOTIFICATION: &str = "You'll get a notification when it finishes";

/// What `plugins` and its words offer for installed plugins.
#[derive(Debug, Clone, PartialEq)]
enum Manage {
    /// Enter types `plugins add `.
    Add,
    /// A repository typed after `plugins add`: looked up, then installed.
    Source(String),
    Configure(String),
    /// One installed plugin, or all of them.
    Update(Option<String>),
    Remove(String),
    /// A plugin under `plugins list`: where it came from, and Enter
    /// configures it.
    Installed(String),
    /// Why there is nothing to act on: a title and what to do instead.
    Note(String, String),
}

/// The update manager's rows.
#[derive(Debug, Clone, Copy, PartialEq)]
enum UpdateRow {
    Install,
    Security,
    Choose,
    Clean,
    Release,
    Restart,
    Check,
}

/// What an app's details show: where its desktop entry is and what it runs.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Detail {
    /// The command line it runs, with `[launch_args]`; Enter copies it.
    Command,
    /// The desktop file's path; Enter copies it.
    File,
    /// Opens the desktop file in the text editor.
    Open,
    /// Copies a system entry to `~/.local/share/applications`, which takes
    /// precedence, and opens the copy.
    EditCopy,
    /// Opens the folder holding the desktop file.
    Folder,
}

#[derive(Clone, PartialEq)]
enum PointerAction {
    Search,
    Settings,
    Entry(Entry),
    Prompt(prompt::Target),
    /// A control on a plugin's card under the launcher.
    Card(String, crate::plugins::ActionKind),
    /// Something on the dashboard beside the welcome screen.
    Dashboard(crate::dashboard::Click),
}

impl crate::ui::PointerAction for PointerAction {
    fn activate(&self, state: &mut Tileception, _rect: Rect, point: Point) {
        match self {
            Self::Search => {
                let extend = state.seat.get_keyboard().expect("seat has a keyboard").modifier_state().shift;
                state.launcher_cursor_at(point, extend);
                state.launcher.selecting = true;
                state.launcher.input.anchor.get_or_insert(state.launcher.input.cursor);
            }
            Self::Settings => state.toggle_settings(),
            Self::Entry(entry) => {
                if let Some(index) = state.launcher.entries.iter().position(|candidate| candidate == entry) {
                    state.select_launcher(index);
                    state.launch_selected(crate::config::Mods::default());
                }
            }
            Self::Prompt(target) => state.prompt_activate(*target, point),
            Self::Card(plugin, action) => state.launcher_card_action(plugin, action.clone()),
            Self::Dashboard(click) => state.dashboard_click(click.clone()),
        }
    }

    fn middle_click(&self, state: &mut Tileception, _rect: Rect, point: Point) -> bool {
        let target = match self {
            Self::Search => Paste::Launcher(state.launcher.epoch),
            Self::Prompt(prompt::Target::Field(index)) => {
                let Some(target) = state.prompt_focus(*index) else { return false };
                target
            }
            _ => return false,
        };
        state.launcher_cursor_at(point, false);
        state.paste_primary(target);
        true
    }
}

/// What a command row does.
#[derive(Debug, Clone, Copy)]
enum Does {
    /// A `tileception msg` command line.
    Line(&'static str),
    Suspend,
    /// Opens the power menu on this button, so ending the session takes a
    /// second Enter.
    Power(PowerAction),
}

struct Builtin {
    name: &'static str,
    /// More words it is found by.
    words: &'static str,
    glyph: &'static str,
    does: Does,
}

const fn builtin(name: &'static str, words: &'static str, glyph: &'static str, does: Does) -> Builtin {
    Builtin { name, words, glyph, does }
}

/// Tileception's own commands, found by typing their name.
const COMMANDS: &[Builtin] = &[
    builtin(
        "Settings",
        "preferences configuration appearance keyboard touchpad power",
        glyph::CONTRAST,
        Does::Line("settings"),
    ),
    builtin("Overview", "show everything all windows zoom out", glyph::OVERVIEW, Does::Line("overview")),
    builtin("Minimap", "map tree where camera outline", glyph::MINIMAP, Does::Line("minimap")),
    builtin("Network", "wifi wi-fi wireless internet ethernet wired join", glyph::WIFI, Does::Line("network")),
    builtin("Lock screen", "lock", glyph::LOCK, Does::Line("lock")),
    builtin("Suspend", "sleep", glyph::MOON, Does::Suspend),
    builtin("Log out", "sign out exit quit leave", glyph::LOG_OUT, Does::Power(PowerAction::LogOut)),
    builtin("Restart", "reboot", glyph::RESTART, Does::Power(PowerAction::Restart)),
    builtin("Restart into UEFI", "bios firmware setup reboot", glyph::RESTART, Does::Power(PowerAction::Uefi)),
    builtin("Power off", "shut down shutdown turn off", glyph::POWER, Does::Power(PowerAction::PowerOff)),
    builtin("Do not disturb", "dnd quiet silence notifications", glyph::BELL, Does::Line("do-not-disturb")),
    builtin("Notifications", "history messages", glyph::BELL, Does::Line("notifications")),
    builtin("Take a screenshot", "print screen capture", glyph::CAMERA, Does::Line("spawn tileception-screenshot")),
    builtin(
        "Screenshot an area",
        "print screen capture region select draw annotate record video gif",
        glyph::CAMERA,
        Does::Line("snip"),
    ),
    builtin(
        "Screenshot of a region",
        "print screen capture area select",
        glyph::CAMERA,
        Does::Line("spawn tileception-screenshot region --ask"),
    ),
    builtin("Pick a colour", "color colour picker eyedropper pipette hex rgb", glyph::DROP, Does::Line("pick-colour")),
    builtin(
        "Dark style for apps",
        "dark mode theme colour color scheme night",
        glyph::CONTRAST,
        Does::Line("colour-scheme dark"),
    ),
    builtin(
        "Light style for apps",
        "light mode theme colour color scheme day",
        glyph::CONTRAST,
        Does::Line("colour-scheme light"),
    ),
    builtin("Reload configuration", "config settings refresh", glyph::RESTART, Does::Line("reload")),
    builtin("Next wallpaper", "background picture shuffle", glyph::NEXT, Does::Line("next-wallpaper")),
    builtin("Wizard", "ask tileception doctor help settings", glyph::CHAT, Does::Line("wizard")),
    builtin("Rubber duck", "quack pet debugging", glyph::DUCK, Does::Line("duck")),
    builtin(
        "Send feedback",
        "feature request bug report issue github idea suggestion",
        glyph::CHAT,
        Does::Line("feedback"),
    ),
    builtin("Updates", "upgrade packages apt kernel software release", glyph::ARROW_RIGHT, Does::Line("updates open")),
    builtin("Default terminal", "terminal shell console", glyph::TERMINAL, Does::Line("terminal")),
    builtin("Maximize window", "frame alone", glyph::WINDOW, Does::Line("maximize")),
    builtin("Minimize window", "hide", glyph::WINDOW, Does::Line("minimize")),
    builtin("Restore minimized window", "unminimize bring back", glyph::WINDOW, Does::Line("restore")),
    builtin("Float or tile window", "floating dock", glyph::WINDOW, Does::Line("float")),
    builtin("Pin or unpin window", "pin fix lock place keep sticky", glyph::PIN, Does::Line("pin")),
    builtin(
        "Desktop size for window",
        "mobile responsive narrow wide layout zoom out scale",
        glyph::WINDOW,
        Does::Line("desktop-size"),
    ),
    builtin("Fullscreen", "full screen", glyph::WINDOW, Does::Line("fullscreen")),
    builtin("Close window", "quit", glyph::CLOSE, Does::Line("close")),
    builtin("Toggle split", "stack side by side rotate", glyph::OVERVIEW, Does::Line("toggle-split")),
    builtin("Zoom in a level", "zoom in step", glyph::ZOOM_IN, Does::Line("step-in")),
    builtin("Zoom out a level", "zoom out step", glyph::ZOOM_OUT, Does::Line("step-out")),
    builtin("Back", "previous view history", glyph::ARROW_LEFT, Does::Line("back")),
    builtin("Forward", "next view history", glyph::ARROW_RIGHT, Does::Line("forward")),
    builtin("Show desktop", "clear desk minimize all hide windows", glyph::OVERVIEW, Does::Line("desktop")),
];

/// A command started with `>` and what it printed.
struct Run {
    line: String,
    started: Instant,
    output: Option<RunOutput>,
}

#[derive(Debug, Clone)]
pub struct RunOutput {
    text: String,
    status: RunStatus,
    truncated: bool,
}

#[derive(Debug, Clone)]
enum RunStatus {
    Exited(i32),
    Signal(i32),
    TimedOut,
    Failed(String),
}

pub struct Launcher {
    pub open: bool,
    /// Open as the welcome screen on an empty desktop.
    pub home: bool,
    /// Super put the welcome screen away until the desktop next becomes empty.
    home_dismissed: bool,
    /// Just launched something from the welcome screen: give it time to open
    /// a window before the welcome screen comes back.
    quiet_until: Option<Instant>,
    input: crate::text_input::TextInput,
    edited: Instant,
    opened: Instant,
    selecting: bool,
    clipboard: Option<smithay::reexports::calloop::channel::Sender<(Paste, Clip)>>,
    finished: Option<smithay::reexports::calloop::channel::Sender<(u64, String, RunOutput)>>,
    images: Option<smithay::reexports::calloop::channel::Sender<ImageRead>>,
    image_slots: ReadSlots,
    epoch: u64,
    selected: usize,
    first: usize,
    /// The rows for what is typed, worked out when it changes.
    entries: Vec<Entry>,
    /// What Enter last copied, and when, to say so on its row.
    copied: Option<(String, Instant)>,
    /// The result whose prompt ended in a copy, and when, to say so on it.
    copied_row: Option<(crate::plugins::Row, Instant)>,
    run: Option<Run>,
    /// Lines the output is scrolled back from its end.
    output_scroll: usize,
    index: AppIndex,
    lookup: IconLookup,
    pub icons: Icons,
    usage: HashMap<String, Usage>,
    /// The app whose details show instead of the results (Alt+Enter).
    details: Option<String>,
    compose: Option<xkb::compose::State>,
    plugin_query: Option<(u64, String)>,
    /// Retained results cannot activate until the current query finishes.
    plugin_pending: bool,
    plugin_rows: Vec<Entry>,
    plugin_actions: Option<(String, crate::plugins::Row)>,
    /// The folder of a typed path and what is in it.
    paths: paths::Paths,
    /// A plugin's prompt, shown instead of the results.
    prompt: Option<prompt::PromptView>,
    /// Counts prompt steps entered, to tell pastes for them apart.
    prompt_serial: u64,
    /// Plugins changed while a prompt was open: the results behind it are
    /// searched again once it is left.
    routes_changed: bool,
    /// A program asks what to share: the launcher lists only that.
    pick: Option<crate::share_pick::Pick>,
    /// Plugin responses to queries without a prefix.
    answers: rows::Answers,
    /// Selection frequency and recency for ranked sources, by plugin and row ID.
    row_usage: HashMap<String, Usage>,
}

impl Launcher {
    /// A closed launcher that offers the applications in `index`.
    pub(crate) fn new(index: AppIndex) -> Self {
        Self {
            open: false,
            home: false,
            home_dismissed: false,
            quiet_until: None,
            input: Default::default(),
            edited: Instant::now(),
            opened: Instant::now(),
            selecting: false,
            clipboard: None,
            finished: None,
            images: None,
            image_slots: ReadSlots::new(MAX_IMAGE_READS),
            epoch: 0,
            selected: 0,
            first: 0,
            entries: Vec::new(),
            copied: None,
            copied_row: None,
            run: None,
            output_scroll: 0,
            index,
            lookup: IconLookup::new("hicolor", &IconLookup::default_dirs()),
            icons: Icons::default(),
            compose: crate::ui::compose_state(),
            details: None,
            plugin_query: None,
            plugin_pending: false,
            plugin_rows: Vec::new(),
            plugin_actions: None,
            paths: Default::default(),
            prompt: None,
            prompt_serial: 0,
            routes_changed: false,
            pick: None,
            usage: rows::load_usage(&usage_path()),
            answers: rows::Answers::default(),
            row_usage: rows::load_usage(&rows::row_usage_path()),
        }
    }
}

impl Launcher {
    /// The desktop entries the launcher knows.
    pub(crate) fn apps(&self) -> &AppIndex {
        &self.index
    }

    pub fn app_icon(&self, app_id: &str, size: u32) -> IconState {
        let desktop_id = if app_id.ends_with(".desktop") { app_id.to_owned() } else { format!("{app_id}.desktop") };
        let icon = self.index.get(&desktop_id).and_then(|app| app.icon.as_deref()).unwrap_or(app_id);
        self.icon(icon, size)
    }

    /// The name and desktop entry of the installed application with this app ID.
    pub fn app_for_id(&self, app_id: &str) -> Option<(String, String)> {
        self.index.get(&format!("{app_id}.desktop")).map(|app| (app.name.clone(), app.desktop_id.clone()))
    }

    /// The name and desktop entry of the installed application that runs `program`.
    pub fn app_for_program(&self, program: &std::path::Path) -> Option<(String, String)> {
        self.index.by_program(program).map(|app| (app.name.clone(), app.desktop_id.clone()))
    }

    fn icon(&self, name: &str, size: u32) -> IconState {
        match self.lookup.find(name, self.icons.pixels(size), 1) {
            Some(path) => self.icons.image(&path, size),
            None => IconState::Missing,
        }
    }

    /// The command output to show: that of the command typed now.
    fn shown_run(&self) -> Option<&Run> {
        let line = answers::command(&self.input.text)?;
        self.run.as_ref().filter(|run| run.line == line)
    }

    /// Whether Enter just copied this.
    fn just_copied(&self, text: &str) -> bool {
        self.copied.as_ref().is_some_and(|(copied, copied_at)| copied == text && copied_at.elapsed() < COPIED_FOR)
    }
}

impl Tileception {
    /// Returns when the launcher next needs a redraw: opening animation, caret
    /// blink, clearing a Copied mark, a command's Running dots, the welcome
    /// screen clock, and the welcome screen reappearing after a quiet period.
    pub(crate) fn launcher_due(&self, now: Instant) -> crate::redraw::Due {
        use crate::redraw::Due;
        let launcher = &self.launcher;
        let quiet = launcher.quiet_until.map_or(Due::Never, |until| Due::ahead(until, now));
        if !launcher.open {
            return quiet;
        }
        let clock = if launcher.home { crate::redraw::next_minute(now) } else { Due::Never };
        // A prompt hides the search field's caret, and draws one only in a
        // focused field of its own.
        let caret = match &launcher.prompt {
            Some(view) if !view.draws_caret() => Due::Never,
            _ => crate::redraw::caret(launcher.edited, now),
        };
        let mut due = quiet.min(clock).min(Due::until(launcher.opened + Duration::from_millis(160), now)).min(caret);
        for copied_at in
            launcher.copied.iter().map(|(_, when)| *when).chain(launcher.copied_row.iter().map(|(_, when)| *when))
        {
            due = due.min(Due::ahead(copied_at + COPIED_FOR, now));
        }
        if let Some(run) = launcher.run.as_ref().filter(|run| run.output.is_none()) {
            due = due.min(crate::redraw::step(run.started, now, Duration::from_millis(400)));
        }
        if let Some(view) = &launcher.prompt {
            due = due.min(view.due(now));
        }
        due
    }

    pub(crate) fn settings_applications(&self) -> Vec<tileception_apps::App> {
        self.launcher.index.search("", &self.launcher.usage, usize::MAX).into_iter().cloned().collect()
    }

    /// Puts a PNG file on the clipboard, owned by the compositor, so copying a
    /// screenshot needs no helper window. Another thread reads the file, and
    /// `tileception msg` is answered once it is on the clipboard. Something
    /// copied after this but there before it stays.
    pub fn copy_image(&mut self, path: std::path::PathBuf) -> Result<(), String> {
        let sender = self.launcher.images.clone().ok_or("the clipboard is not ready")?;
        let slot = self.launcher.image_slots.take()?;
        let copy = self.clipboard.copies.begin();
        // A key binding or a launcher row has nobody waiting for an answer.
        let request = self.ipc.is_serving().then(|| self.ipc.next_request());
        std::thread::Builder::new()
            .name("copy image".into())
            .spawn(move || {
                let png = read_png(&path);
                let _ = sender.send(ImageRead { request, copy, png, slot });
            })
            .map_err(|error| format!("could not start reading: {error}"))?;
        if let Some(request) = request {
            self.defer_reply_for(request, IMAGE_WAIT, "reading the image took too long");
        }
        Ok(())
    }

    /// The file [`Tileception::copy_image`] asked for has been read.
    fn image_read(&mut self, ImageRead { request, copy, png, slot }: ImageRead) {
        // A command that gave up was told the image is not on the clipboard.
        if request.is_some_and(|request| !self.reply_awaited(request)) {
            return;
        }
        let reply = png.and_then(|png| {
            if self.clipboard.copies.superseded(copy) {
                return Err("the image was not copied: something else was copied while it was read".into());
            }
            self.offer_clipboard_as(copy, vec!["image/png".to_string()], Clip::Png(png));
            Ok(String::new())
        });
        // Free before the answer, so whoever waited for it can go on.
        drop(slot);
        match (request, reply) {
            (Some(request), reply) => self.reply_later(request, reply),
            (None, Err(error)) => tracing::warn!("{error}"),
            (None, Ok(_)) => {}
        }
    }

    /// Puts PNG data on the clipboard, owned by the compositor, for Wayland and X11.
    pub(crate) fn copy_png(&mut self, png: std::sync::Arc<[u8]>) {
        self.offer_clipboard(vec!["image/png".to_string()], Clip::Png(png));
    }

    /// Does what a key in a text field asked of the clipboard: copies what
    /// it cut or copied, fetches a paste for `target`, and offers what it
    /// selected to a middle click.
    pub(crate) fn field_clipboard(&mut self, clipboard: crate::text_input::Clipboard, target: Paste) {
        if let Some(text) = clipboard.copy {
            self.copy_text(text);
        }
        if clipboard.paste {
            self.paste(target);
        }
        self.offer_primary(clipboard.selected);
    }

    /// Makes text selected in a field the primary selection, which a middle
    /// click pastes, here and in programs. `None` (nothing selected, or
    /// nothing that may leave its field) keeps what was offered before.
    pub(crate) fn offer_primary(&mut self, text: Option<String>) {
        let Some(text) = text else { return };
        let mime_types = vec!["text/plain;charset=utf-8".to_string(), "text/plain".to_string()];
        // While a field's text is the selection already, only what it holds
        // changes: programs and linked machines fetch it when they paste, so
        // a growing selection is not announced again at every step.
        let ours =
            current_primary_selection_userdata(&self.seat).is_some_and(|data| matches!(*data, Some(Clip::Text(_))));
        set_primary_selection(&self.display_handle, &self.seat, mime_types.clone(), Some(Clip::Text(text)));
        if ours {
            return;
        }
        self.selection_offered(SelectionTarget::Primary, Some(mime_types.clone()));
        if let Some(xwm) = self.xwm.as_mut()
            && let Err(error) = xwm.new_selection(SelectionTarget::Primary, Some(mime_types))
        {
            tracing::warn!("could not offer the selected text to X11: {error:?}");
        }
    }

    /// Puts text on the clipboard, owned by the compositor, for Wayland and X11.
    pub(crate) fn copy_text(&mut self, text: String) {
        self.copy_text_with(text, false);
    }

    /// Puts text on the clipboard; sensitive text, such as a password or a
    /// one-time code, says so to clipboard managers and is not offered to
    /// other machines through handoff.
    pub(crate) fn copy_text_with(&mut self, text: String, sensitive: bool) {
        let mut mime_types = vec!["text/plain;charset=utf-8".to_string(), "text/plain".to_string()];
        if sensitive {
            mime_types.push(PASSWORD_HINT.into());
        }
        self.offer_clipboard(mime_types, Clip::Text(text));
    }

    pub fn init_launcher(&mut self) {
        use smithay::reexports::calloop::channel;
        let (sender, receiver) = channel::channel::<(Paste, Clip)>();
        self.launcher.clipboard = Some(sender);
        self.loop_handle
            .insert_source(receiver, |event, _, state| {
                if let channel::Event::Msg((target, clip)) = event {
                    state.insert_paste(target, clip);
                }
            })
            .expect("clipboard event source");
        let (sender, receiver) = channel::channel::<(u64, String, RunOutput)>();
        self.launcher.finished = Some(sender);
        self.loop_handle
            .insert_source(receiver, |event, _, state| {
                if let channel::Event::Msg((epoch, line, output)) = event {
                    state.run_finished(epoch, line, output);
                }
            })
            .expect("command output event source");
        let (sender, receiver) = channel::channel::<ImageRead>();
        self.launcher.images = Some(sender);
        self.loop_handle
            .insert_source(receiver, |event, _, state| {
                if let channel::Event::Msg(read) = event {
                    state.image_read(read);
                }
            })
            .expect("copied image event source");
        self.init_launcher_paths();
    }

    /// Plugins came, went or changed their prefixes.
    pub(crate) fn launcher_routes_changed(&mut self) {
        self.answers_forgiven();
        // An open prompt stays: refreshing would close it, and a setup prompt
        // opens just as the plugins it belongs to are being discovered.
        // Leaving it searches again.
        if self.launcher.open && self.launcher.prompt.is_none() {
            self.refresh_launcher();
        } else if self.launcher.open {
            self.launcher.routes_changed = true;
        }
    }

    /// Search results and action outcomes from launcher plugins.
    pub(crate) fn launcher_plugin_event(&mut self, event: crate::plugins::Event) {
        use crate::plugins::Event;
        match event {
            Event::Answers { generation, plugin, result } => self.plugin_answered(generation, plugin, result),
            Event::Rows { generation, plugin, result } => {
                if !self.launcher.open || self.launcher.plugin_query.as_ref() != Some(&(generation, plugin.clone())) {
                    return;
                }
                self.launcher.plugin_pending = false;
                let result = result.map(|rows| {
                    if !self.ranked_source(&plugin) {
                        return rows;
                    }
                    let text = self.launcher.input.text.trim_start();
                    let query = self
                        .plugins
                        .as_ref()
                        .and_then(|plugins| plugins.matches(text))
                        .map_or("", |(_, prefix)| text[prefix.len()..].trim());
                    rows::ranked(rows, query, &plugin, &self.launcher.row_usage)
                });
                self.launcher.plugin_rows = match result {
                    Ok(rows) if rows.is_empty() => vec![Entry::PluginStatus("No plugin results".into())],
                    Ok(rows) => rows.into_iter().map(|row| Entry::Plugin { plugin: plugin.clone(), row }).collect(),
                    Err(error) => vec![Entry::PluginStatus(error)],
                };
                self.launcher.entries = self.launcher_entries();
                self.launcher.selected = 0;
                self.launcher.first = 0;
            }
            Event::MoreRows { generation, plugin, rows } => {
                if !self.launcher.open
                    || rows.is_empty()
                    || self.launcher.plugin_pending
                    || self.launcher.plugin_query.as_ref() != Some(&(generation, plugin.clone()))
                    || self.launcher.plugin_actions.is_some()
                    || self.launcher.prompt.is_some()
                {
                    return;
                }
                // Existing rows, their indices and the scroll position stay unchanged.
                // The empty-result placeholder has no action or selection to preserve.
                if self.launcher.plugin_rows.len() == 1
                    && matches!(self.launcher.plugin_rows.first(), Some(Entry::PluginStatus(_)))
                {
                    self.launcher.plugin_rows.clear();
                }
                for row in rows {
                    if self.launcher.plugin_rows.len() >= 64 {
                        break;
                    }
                    let duplicate = self
                        .launcher
                        .plugin_rows
                        .iter()
                        .any(|entry| matches!(entry, Entry::Plugin { row: existing, .. } if existing == &row));
                    if !duplicate {
                        self.launcher.plugin_rows.push(Entry::Plugin { plugin: plugin.clone(), row });
                    }
                }
                self.launcher.entries = self.launcher_entries();
            }
            Event::Action { place: crate::plugins::Place::Launcher, generation, result }
                if self.launcher.open && self.launcher.prompt.as_ref().is_some_and(|view| view.awaits(generation)) =>
            {
                self.prompt_result(result);
            }
            Event::Action { place: crate::plugins::Place::Launcher, generation, result } => {
                if !self.launcher.open
                    || self.launcher.plugin_query.as_ref().map(|(current, _)| *current) != Some(generation)
                {
                    return;
                }
                self.launcher.plugin_rows = vec![Entry::PluginStatus(match result {
                    Ok(_) => "Plugin action completed".into(),
                    Err(error) => error,
                })];
                self.launcher.plugin_actions = None;
                self.launcher.entries = self.launcher_entries();
                self.launcher.selected = 0;
            }
            _ => {}
        }
    }

    /// A paste arriving, if what it was meant for is still there.
    fn insert_paste(&mut self, target: Paste, clip: Clip) {
        // A prompt's paste may be a passphrase: wiped once inserted, and
        // also when it arrives too late or is refused.
        let (target, clip) = match (target, clip) {
            (Paste::Prompt(serial, field), Clip::Text(mut text)) => {
                if self.launcher.open {
                    self.prompt_paste(serial, field, &text);
                }
                zeroize::Zeroize::zeroize(&mut text);
                self.schedule_render();
                return;
            }
            (Paste::Popover(serial), Clip::Text(mut text)) => {
                self.popover_insert_paste(serial, &text);
                zeroize::Zeroize::zeroize(&mut text);
                self.schedule_render();
                return;
            }
            (Paste::Greeter(name), Clip::Text(mut text)) => {
                self.greeter_insert_paste(name, &text);
                zeroize::Zeroize::zeroize(&mut text);
                self.schedule_render();
                return;
            }
            other => other,
        };
        match (target, clip) {
            (Paste::Launcher(epoch), Clip::Text(text)) if self.launcher.open && self.launcher.epoch == epoch => {
                self.launcher_insert_paste(&text);
            }
            (Paste::Doctor, Clip::Text(text)) if self.doctor.open => self.doctor_insert_paste(&text),
            (Paste::Settings(epoch), Clip::Text(text)) if self.settings.open => {
                self.settings_insert_paste(epoch, &text)
            }
            (Paste::Doctor, Clip::Png(png)) if self.doctor.open => self.doctor_attach(png),
            (Paste::Duck, Clip::Text(text)) if self.duck.typing() => self.duck_insert_paste(&text),
            (Paste::Shot, Clip::Text(text)) if self.shot_typing() => self.shot_insert_paste(&text),
            (Paste::NotificationMode, Clip::Text(text)) if self.mode_field_typing() => {
                self.mode_field_insert_paste(&text)
            }
            (Paste::Feedback(epoch, title), Clip::Text(text)) => self.feedback_insert_paste(epoch, title, &text),
            _ => return,
        }
        self.schedule_render();
    }

    /// Lists what a program may share, for the portal's chooser.
    pub(crate) fn open_source_pick(&mut self, pick: crate::share_pick::Pick) {
        // An earlier question nobody answered is answered with nothing.
        if let Some(earlier) = self.launcher.pick.take() {
            self.source_picked(earlier, None);
        }
        self.launcher.pick = Some(pick);
        self.open_launcher(false);
        self.schedule_render();
    }

    /// A share choice's title and detail in the launcher.
    fn source_row(&self, choice: &crate::share_pick::Choice) -> (String, Option<String>) {
        use crate::share_pick::Shared;
        match &choice.what {
            Shared::Screen { name, description } => {
                let size = self
                    .output_named(name)
                    .and_then(|output| output.current_mode())
                    .map(|mode| format!("{} \u{d7} {}", mode.size.w, mode.size.h));
                let title = if description.is_empty() { name.clone() } else { description.clone() };
                let detail = ["Screen", name].into_iter().map(str::to_string).chain(size).collect::<Vec<_>>();
                (title, Some(detail.join(" \u{b7} ")))
            }
            Shared::Window { window: Some(window_id), .. } if let Some(window) = self.windows.get(window_id) => {
                let app = crate::state::app_id(window);
                let name = self
                    .launcher
                    .index
                    .get(&format!("{app}.desktop"))
                    .map_or(app.clone(), |desktop| desktop.name.clone());
                let state = if self.minimized_anywhere(*window_id) { "Minimized window" } else { "Window" };
                (crate::state::window_title(window), Some(format!("{name} \u{b7} {state}")))
            }
            Shared::Window { title, .. } => (title.clone(), Some("Window".into())),
        }
    }

    /// What typing filters a share choice by.
    fn source_text(&self, choice: &crate::share_pick::Choice) -> String {
        let (title, detail) = self.source_row(choice);
        format!("{title} {}", detail.unwrap_or_default())
    }

    pub fn toggle_launcher(&mut self) {
        if self.is_locked() {
            return;
        }
        if self.launcher.open {
            if self.launcher.home {
                self.launcher.home_dismissed = true;
            }
            self.close_launcher();
            return;
        }
        // Super put the welcome screen away and the desktop is still empty
        // (a window showing ends that): Super again brings it back as it
        // was, with the dashboard, instead of the plain launcher.
        if std::mem::take(&mut self.launcher.home_dismissed) {
            self.open_launcher(true);
            return;
        }
        self.open_launcher(false);
    }

    /// Shows the launcher as the welcome screen while nothing is open.
    /// Minimized windows and windows that never showed do not count: what
    /// matters is an empty layout.
    pub fn update_home(&mut self) {
        // Other machines' windows shown here count too.
        if self.windows.keys().chain(self.handoff.windows.remote.keys()).any(|window_id| self.screen_shows(*window_id))
        {
            self.launcher.home_dismissed = false;
            self.launcher.quiet_until = None;
            if self.launcher.home {
                self.close_launcher();
            }
            return;
        }
        let welcome = self.config.file.general.welcome && self.shell().launcher().is_builtin();
        if self.launcher.home && !welcome {
            self.close_launcher();
        }
        let quiet = self.launcher.quiet_until.is_some_and(|until| Instant::now() < until);
        if welcome
            && !self.launcher.open
            && !self.launcher.home_dismissed
            && !quiet
            && !self.is_locked()
            && self.power_menu.is_none()
            && !self.doctor.open
            && !self.settings.open
        {
            self.open_launcher(true);
        }
    }

    fn open_launcher(&mut self, home: bool) {
        if self.launcher.index.changed_since_scan() {
            self.launcher.index.refresh();
        }
        self.power_menu = None;
        self.launcher.open = true;
        self.launcher.home = home;
        self.launcher.selecting = false;
        self.launcher.epoch = self.launcher.epoch.wrapping_add(1);
        self.launcher.input.clear();
        self.launcher.edited = Instant::now();
        self.launcher.opened = Instant::now();
        self.launcher.copied = None;
        self.launcher.copied_row = None;
        self.launcher.run = None;
        self.launcher.details = None;
        self.launcher.plugin_actions = None;
        self.launcher.prompt = None;
        if let Some(compose) = &mut self.launcher.compose {
            compose.reset();
        }
        self.refresh_launcher();
        self.force_keyboard_focus_sync();
        let pointer = self.seat.get_pointer().expect("seat has a pointer");
        let serial = smithay::utils::SERIAL_COUNTER.next_serial();
        pointer.motion(self, None, &smithay::input::pointer::MotionEvent { location: self.pointer, serial, time: 0 });
        pointer.frame(self);
    }

    #[track_caller]
    pub fn close_launcher(&mut self) {
        // Closed without a choice: the program shares nothing.
        if let Some(pick) = self.launcher.pick.take() {
            tracing::debug!("share: launcher closed by {}", std::panic::Location::caller());
            self.source_picked(pick, None);
        }
        if let Some(plugins) = &self.plugins {
            plugins.cancel(crate::plugins::Place::Launcher);
        }
        // Wipes what was typed into it.
        self.launcher.prompt = None;
        self.launcher.plugin_query = None;
        self.launcher.plugin_pending = false;
        self.launcher.paths.clear();
        self.launcher.open = false;
        // Clear earlier answers when the launcher closes and stop requesting new ones.
        self.ask_for_answers();
        self.launcher.home = false;
        self.launcher.selecting = false;
        self.force_keyboard_focus_sync();
        // The pointer is over whatever the launcher covered again, so a
        // click there without moving first reaches it (such as a browser's
        // Share button after choosing what to share).
        self.on_motion(self.pointer, (self.now() * 1000.0) as u32);
    }

    /// Works out the rows for what is typed now.
    fn refresh_launcher(&mut self) {
        self.launcher.plugin_actions = None;
        self.launcher.prompt = None;
        self.launcher.routes_changed = false;
        let previous = self.launcher.plugin_query.take();
        let query = self
            .plugins
            .as_ref()
            .filter(|_| self.launcher.pick.is_none())
            .and_then(|plugins| plugins.search(self.launcher.input.text.trim_start()));
        let retain =
            previous.as_ref().zip(query.as_ref()).is_some_and(|((_, previous), (_, current))| previous == current)
                && self.launcher.plugin_rows.iter().any(|entry| matches!(entry, Entry::Plugin { .. }));
        self.launcher.plugin_pending = query.is_some();
        self.launcher.plugin_query = query;
        // Keep the result list steady while typing into the same source.
        // Generation checks still discard superseded replies.
        if !retain {
            self.launcher.plugin_rows.clear();
            if self.launcher.plugin_pending {
                self.launcher.plugin_rows.push(Entry::PluginStatus("Searching plugin".into()));
            }
        }
        self.ask_for_answers();
        self.request_paths();
        self.launcher.entries = self.launcher_entries();
        self.launcher.selected = 0;
        self.launcher.first = 0;
    }

    /// The list's caption for plugin results: the plugin's name, or the
    /// result whose actions are listed.
    fn plugin_caption(&self) -> Option<String> {
        if self.launcher.pick.is_some() {
            return Some("SHARE".into());
        }
        if let Some((_, row)) = &self.launcher.plugin_actions {
            return Some(format!("ACTIONS FOR {}", row.title.to_uppercase()));
        }
        let (_, plugin_id) = self.launcher.plugin_query.as_ref()?;
        let route = self.plugins.as_ref()?.routes.iter().find(|route| &route.plugin_id == plugin_id)?;
        (!route.info.name.is_empty()).then(|| route.info.name.to_uppercase())
    }

    /// The rows for what is typed, from what is known already: this runs on
    /// the main thread, so it never reads folders.
    fn launcher_entries(&self) -> Vec<Entry> {
        let text = self.launcher.input.text.trim();
        let launcher = &self.launcher;
        if let Some(pick) = &launcher.pick {
            let query = text.to_lowercase();
            return pick
                .choices
                .iter()
                .enumerate()
                .filter(|(_, choice)| query.is_empty() || self.source_text(choice).to_lowercase().contains(&query))
                .map(|(index, _)| Entry::Source(index))
                .collect();
        }
        if let Some((plugin, row)) = &launcher.plugin_actions {
            return row
                .actions
                .iter()
                .map(|action| {
                    let mut choice = row.clone();
                    choice.title = action.title.clone();
                    choice.detail = plugin_action_detail(&action.kind);
                    choice.actions = vec![action.clone()];
                    choice.completion = None;
                    choice.alternate = None;
                    Entry::Plugin { plugin: plugin.clone(), row: choice }
                })
                .collect();
        }
        if launcher.plugin_query.is_some() {
            return launcher.plugin_rows.clone();
        }
        if let Some(rows) = self.manage_rows(text) {
            return rows;
        }
        if text == "plugins" || text == "plugin" {
            let Some(plugins) = &self.plugins else {
                return Vec::new();
            };
            let installed = &self.installer.record.plugins;
            // What the installer does now, so a long install is not a mystery.
            let busy = self
                .installer
                .busy
                .as_ref()
                .map(|busy| Entry::Manage(Manage::Note(format!("{busy}..."), FINISH_NOTIFICATION.into())));
            let manage = std::iter::once(Manage::Add)
                .chain(installed.keys().map(|plugin_id| Manage::Configure(plugin_id.clone())))
                .chain((!installed.is_empty()).then_some(Manage::Update(None)));
            return busy
                .into_iter()
                .chain(manage.map(Entry::Manage))
                .chain(
                    plugins
                        .routes
                        .iter()
                        .map(|route| {
                            Entry::PluginStatus(format!(
                                "{}: {} ({})",
                                route.info.name,
                                route.info.description,
                                route.prefixes.join(", ")
                            ))
                        })
                        .chain(plugins.diagnostics.iter().cloned().map(Entry::PluginStatus)),
                )
                .collect();
        }
        if let Some(app) = launcher.details.as_ref().and_then(|app_id| launcher.index.get(app_id)) {
            let own = tileception_apps::user_applications_dir().is_some_and(|dir| app.source.starts_with(dir));
            let rows = [Detail::Command, Detail::File, Detail::Open, Detail::EditCopy, Detail::Folder];
            return rows
                .into_iter()
                .filter(|row| *row != Detail::EditCopy || !own)
                .map(|row| Entry::Detail { app: app.desktop_id.clone(), row })
                .collect();
        }
        if text.is_empty() {
            return launcher
                .index
                .search("", &launcher.usage, MAX_ROWS)
                .iter()
                .map(|app| Entry::App(app.desktop_id.clone()))
                .collect();
        }
        if let Some(rows) = self.update_rows(text) {
            return rows;
        }
        if let Some(line) = answers::command(text) {
            return if line.is_empty() { Vec::new() } else { vec![Entry::Run(line.to_string())] };
        }
        let found = answers::answers(text, unix_now());
        if text.starts_with(':') {
            return found.into_iter().map(Entry::Answer).collect();
        }
        match answers::path_query(text, &paths::home()) {
            Some(PathQuery::Link(place)) => return vec![Entry::Place(place)],
            Some(PathQuery::Dir(query)) => return launcher.paths.rows(&query),
            None if text.starts_with('~') => return Vec::new(),
            None => {}
        }

        // Apps, windows, actions and commands, best matches first, with apps
        // ahead of the rest when they match as well.
        let query = text.to_lowercase();
        let terminal_matches = query.chars().count() >= 2
            && (quality(&query, "default terminal").is_some()
                || ["terminal", "shell", "console"].iter().any(|word| word.starts_with(&query)));
        let mut ranked: Vec<(u8, u8, Entry)> = Vec::new();
        for app in launcher.index.search(text, &launcher.usage, MAX_ROWS) {
            // A generic desktop alias for the configured terminal duplicates
            // our action. Keep named terminal applications as separate choices.
            if terminal_matches && app.name.eq_ignore_ascii_case("terminal") && app.exec.trim() == self.terminal.trim()
            {
                continue;
            }
            let quality = quality(&query, &app.name.to_lowercase()).unwrap_or(4);
            ranked.push((quality, 0, Entry::App(app.desktop_id.clone())));
        }
        let mut windows: Vec<(u8, WindowId)> = self
            .windows
            .iter()
            .filter(|(window_id, _)| self.area_for_window(**window_id).is_some())
            .filter_map(|(window_id, window)| {
                let title = crate::state::window_title(window).to_lowercase();
                let app = crate::state::app_id(window).to_lowercase();
                let best = quality(&query, &title).into_iter().chain(quality(&query, &app)).min()?;
                Some((best, *window_id))
            })
            .collect();
        windows.sort_by_key(|(quality, window_id)| (*quality, window_id.0));
        ranked.extend(windows.into_iter().take(3).map(|(quality, window_id)| (quality, 1, Entry::Window(window_id))));
        if query.chars().count() >= 2 {
            let commands = COMMANDS
                .iter()
                .enumerate()
                .filter(|(_, command)| {
                    !matches!(command.does, Does::Suspend) || self.config.file.general.suspend_enabled
                })
                .filter(|(_, command)| !matches!(command.does, Does::Line("wizard")) || self.shell().doctor())
                .filter(|(_, command)| !matches!(command.does, Does::Line("updates open")) || self.updates_available())
                .filter_map(|(index, command)| {
                    let by_name = quality(&query, &command.name.to_lowercase());
                    let by_words = query
                        .split_whitespace()
                        .all(|word| command.words.split(' ').any(|keyword| keyword.starts_with(word)));
                    let quality = by_name.or(by_words.then_some(3))?;
                    Some((quality, 2, Entry::Command(index)))
                })
                .take(3);
            ranked.extend(commands);
            for (app, action) in launcher.index.search_actions(text, 3) {
                let index =
                    app.actions.iter().position(|app_action| app_action.action_id == action.action_id).unwrap_or(0);
                let quality = quality(&query, &action.name.to_lowercase()).unwrap_or(3);
                ranked.push((quality, 3, Entry::Action { app: app.desktop_id.clone(), action: index }));
            }
        }
        // A stable sort keeps each kind's own order among equals.
        ranked.sort_by_key(|(quality, kind, _)| (*quality, *kind));

        // Insert plugin answers above launcher results, such as a Timers row for "set a timer for
        // 10 minutes".
        let answered = launcher.answers.rows.iter().cloned();
        let mut entries: Vec<Entry> = answered.chain(found.into_iter().map(Entry::Answer)).collect();
        let room = MAX_ROWS.saturating_sub(entries.len()).max(2);
        entries.extend(ranked.into_iter().take(room).map(|(_, _, entry)| entry));
        // Sums and conversions are answers, not questions for the doctor.
        let answered = entries.iter().any(|entry| matches!(entry, Entry::Answer(_) | Entry::Plugin { .. }));
        if !answered
            && !crate::calc::looks_like_conversion(text)
            && let Some(question) = question_in(text)
        {
            entries.push(Entry::Ask(question));
        }
        entries
    }

    pub fn launcher_key(&mut self, sym: u32, mods: crate::config::Mods) {
        self.launcher.edited = Instant::now();
        let before = self.launcher.input.text.clone();
        self.launcher_key_inner(sym, mods);
        if self.launcher.open && self.launcher.input.text != before {
            // Typing leaves an app's details for the results again.
            self.launcher.details = None;
            self.refresh_launcher();
        }
    }

    fn launcher_key_inner(&mut self, sym: u32, mods: crate::config::Mods) {
        if self.launcher.prompt.is_some() {
            return self.prompt_key(sym, mods);
        }
        // Alt+Enter shows an app's desktop entry; Esc goes back to the results.
        let enter = matches!(sym, keysyms::KEY_Return | keysyms::KEY_KP_Enter);
        if enter && mods.alt {
            if let Some(Entry::App(app_id)) = self.launcher.entries.get(self.launcher.selected) {
                self.launcher.details = Some(app_id.clone());
                self.refresh_launcher();
            }
            return;
        }
        if sym == keysyms::KEY_Escape && self.launcher.plugin_actions.is_some() {
            return self.refresh_launcher();
        }
        if sym == keysyms::KEY_Escape && self.launcher.details.is_some() {
            self.launcher.details = None;
            return self.refresh_launcher();
        }
        // On the welcome screen's grid, arrows move between the tiles.
        if self.launcher.home && self.launcher.input.text.is_empty() {
            match sym {
                keysyms::KEY_Left => return self.launcher_step(-1),
                keysyms::KEY_Right => return self.launcher_step(1),
                keysyms::KEY_Up => return self.home_row_step(-1),
                keysyms::KEY_Down => return self.home_row_step(1),
                _ => {}
            }
        }
        // Up and down scroll a command's output, a line or a page at a time.
        if let Some(lines) =
            self.launcher.shown_run().and_then(|run| run.output.as_ref()).map(|output| output.text.lines().count())
        {
            let room = self.launcher_output_lines();
            let page = room.saturating_sub(1).max(1);
            let most = lines.saturating_sub(room);
            let scroll = &mut self.launcher.output_scroll;
            match sym {
                keysyms::KEY_Up => return *scroll = (*scroll + 1).min(most),
                keysyms::KEY_Down => return *scroll = scroll.saturating_sub(1),
                keysyms::KEY_Page_Up => return *scroll = (*scroll + page).min(most),
                keysyms::KEY_Page_Down => return *scroll = scroll.saturating_sub(page),
                _ => {}
            }
        }
        match sym {
            // The welcome screen is the desktop, not something to close:
            // Esc only clears the search there. Super still hides it.
            keysyms::KEY_Escape if self.launcher.home && self.dashboard_close_adding() => {}
            keysyms::KEY_Escape if self.launcher.home => self.launcher.input.clear(),
            keysyms::KEY_Escape => self.close_launcher(),
            keysyms::KEY_Return | keysyms::KEY_KP_Enter => self.launch_selected(mods),
            // Tab completes a path; otherwise it moves like the arrows.
            keysyms::KEY_Tab if !mods.shift && self.selected_completion().is_some() => {
                if let Some(completion) = self.selected_completion() {
                    self.launcher.input.set(&completion);
                }
            }
            keysyms::KEY_Up | keysyms::KEY_ISO_Left_Tab => self.launcher_step(-1),
            keysyms::KEY_Down | keysyms::KEY_Tab => self.launcher_step(1),
            // Everything else is the search field's.
            _ => {
                let key = self.launcher.input.key(&mut self.launcher.compose, sym, mods);
                self.field_clipboard(key.clipboard, Paste::Launcher(self.launcher.epoch));
            }
        }
    }

    fn selected_completion(&self) -> Option<String> {
        match self.launcher.entries.get(self.launcher.selected) {
            Some(Entry::Place(place)) => place.completion.clone(),
            Some(Entry::Plugin { row, .. }) if !self.launcher.plugin_pending => row.completion.clone(),
            Some(Entry::Manage(Manage::Add)) => Some("plugins add ".into()),
            _ => None,
        }
    }

    /// Pastes the clipboard's text into the launcher's or the doctor's
    /// field, or a picture into the doctor's next message.
    pub fn paste(&mut self, target: Paste) {
        self.paste_from(target, SelectionTarget::Clipboard);
    }

    /// Pastes the primary selection, what was last selected anywhere, as a
    /// middle click does.
    pub(crate) fn paste_primary(&mut self, target: Paste) {
        self.paste_from(target, SelectionTarget::Primary);
    }

    fn paste_from(&mut self, target: Paste, selection: SelectionTarget) {
        use std::os::unix::net::UnixStream;
        let owned = match selection {
            SelectionTarget::Clipboard => current_data_device_selection_userdata(&self.seat),
            SelectionTarget::Primary => current_primary_selection_userdata(&self.seat),
        }
        .and_then(|data| data.clone());
        // Pictures first where they are welcome (not in a menu's filter): a
        // copied image often also offers its address as text.
        let pictures = match target {
            Paste::Doctor => !self.doctor_menu_open(),
            Paste::Launcher(_)
            | Paste::Settings(_)
            | Paste::Feedback(..)
            | Paste::Duck
            | Paste::Prompt(..)
            | Paste::Popover(_)
            | Paste::NotificationMode
            | Paste::Greeter(_)
            | Paste::Shot => false,
        };
        if let Some(clip) = owned.as_ref().filter(|clip| !matches!(clip, Clip::Remote(_))) {
            if let Some(clip) = clip.pasted(pictures) {
                self.insert_paste(target, clip);
            }
            return;
        }
        let Some(sender) = self.launcher.clipboard.clone() else { return };
        let Ok((reader, writer)) = UnixStream::pair() else { return };
        // Bound stalled or oversized transfers without blocking the compositor.
        if reader.set_read_timeout(Some(Duration::from_secs(3))).is_err() {
            return;
        }
        let mut requested = false;
        let mime_types = if pictures { [&["image/png"][..], &TEXT_TYPES].concat() } else { TEXT_TYPES.to_vec() };
        if let Some(Clip::Remote(remote)) = owned {
            let Some(wanted) =
                mime_types.into_iter().find(|mime_type| remote.mime_types.iter().any(|offered| offered == mime_type))
            else {
                return;
            };
            self.handoff_fetch(&remote, wanted.into(), writer.into());
            self.launcher_read_paste(reader, sender, target, wanted.starts_with("image/"));
            return;
        }
        let mut wanted = "";
        for mime_type in mime_types {
            wanted = mime_type;
            let Ok(pipe) = writer.try_clone() else { return };
            let request = match selection {
                SelectionTarget::Clipboard => {
                    request_data_device_client_selection(&self.seat, mime_type.into(), pipe.into())
                }
                SelectionTarget::Primary => request_primary_client_selection(&self.seat, mime_type.into(), pipe.into())
                    .map_err(|error| match error {
                        PrimaryRequestError::InvalidMimetype => SelectionRequestError::InvalidMimetype,
                        PrimaryRequestError::ServerSideSelection => SelectionRequestError::ServerSideSelection,
                        PrimaryRequestError::NoSelection => SelectionRequestError::NoSelection,
                    }),
            };
            match request {
                Ok(()) => {
                    requested = true;
                    break;
                }
                Err(SelectionRequestError::InvalidMimetype) => continue,
                // From X11: a picture only when the program that copied offers one.
                Err(SelectionRequestError::ServerSideSelection)
                    if mime_type.starts_with("image/") && !self.selection_offers(selection, mime_type) =>
                {
                    continue;
                }
                Err(SelectionRequestError::ServerSideSelection) => {
                    // This writer is transferred to the X11 paste or dropped here.
                    if self.send_x11_selection(selection, mime_type.into(), writer.into()) {
                        self.launcher_read_paste(reader, sender, target, mime_type.starts_with("image/"));
                    }
                    return;
                }
                Err(SelectionRequestError::NoSelection) => return,
            }
        }
        drop(writer);
        if requested {
            self.launcher_read_paste(reader, sender, target, wanted.starts_with("image/"));
        }
    }

    fn launcher_read_paste(
        &self,
        reader: std::os::unix::net::UnixStream,
        sender: smithay::reexports::calloop::channel::Sender<(Paste, Clip)>,
        target: Paste,
        picture: bool,
    ) {
        use std::io::Read;
        std::thread::spawn(move || {
            if picture {
                let mut png = Vec::new();
                if reader.take(MAX_IMAGE + 1).read_to_end(&mut png).is_ok() && png.len() as u64 <= MAX_IMAGE {
                    let _ = sender.send((target, Clip::Png(png.into())));
                }
                return;
            }
            // Sized up front so reading leaves no reallocated copies of a
            // pasted passphrase behind; a refused one is wiped.
            let mut text = String::with_capacity(4097);
            if reader.take(4097).read_to_string(&mut text).is_ok() && text.len() <= 4096 {
                let _ = sender.send((target, Clip::Text(text)));
            } else {
                zeroize::Zeroize::zeroize(&mut text);
            }
        });
    }

    fn launcher_insert_paste(&mut self, text: &str) {
        // Search text never arrives while a prompt shows.
        if self.launcher.prompt.is_some() {
            return;
        }
        self.launcher.input.paste(text);
        self.launcher.edited = Instant::now();
        self.refresh_launcher();
    }

    pub fn launcher_step(&mut self, delta: isize) {
        let len = self.launcher.entries.len();
        if len > 0 {
            self.select_launcher((self.launcher.selected as isize + delta).rem_euclid(len as isize) as usize);
        }
    }

    fn select_launcher(&mut self, index: usize) {
        self.launcher.first = self.launcher_layout().first;
        self.launcher.selected = index;
        self.launcher.first = self.launcher_layout().first;
    }

    pub fn launcher_scroll(&mut self, delta: isize) {
        if self.launcher.prompt.is_some() {
            return;
        }
        if let Some(lines) =
            self.launcher.shown_run().and_then(|run| run.output.as_ref()).map(|output| output.text.lines().count())
        {
            let most = lines.saturating_sub(self.launcher_output_lines());
            self.launcher.output_scroll = self.launcher.output_scroll.saturating_add_signed(-delta).min(most);
        } else {
            self.launcher_step(delta);
        }
    }

    fn launcher_output_lines(&self) -> usize {
        self.launcher_layout()
            .output
            .map_or(1, |area| ((area.h - 2.0 * OUTPUT_PAD) / OUTPUT_LINE_H).floor().max(2.0) as usize - 1)
    }

    fn home_columns(&self) -> usize {
        let width = (self.output_rect().w - 32.0).clamp(1.0, PANEL_W);
        (((width - 2.0 * PAD) / 140.0).floor() as usize).clamp(1, HOME_COLUMNS)
    }

    /// Up or down a row of the welcome screen's grid, staying on the grid.
    fn home_row_step(&mut self, rows: isize) {
        let len = self.launcher.entries.len() as isize;
        let next = self.launcher.selected as isize + rows * self.home_columns() as isize;
        if (0..len).contains(&next) {
            self.select_launcher(next as usize);
        }
    }

    /// Enter on the chosen row. Ctrl+Enter runs a `>` command in a terminal.
    fn launch_selected(&mut self, mods: crate::config::Mods) {
        let Some(entry) = self.launcher.entries.get(self.launcher.selected).cloned() else { return };
        match entry {
            Entry::App(app_id) => {
                let Some(command) = self.launcher.index.get(&app_id).map(|app| self.app_command(app)) else {
                    return;
                };
                self.launch_command(command, &app_id);
            }
            Entry::Action { app, action } => {
                let Some(command) = self.launcher.index.get(&app).and_then(|entry| {
                    let action = entry.actions.get(action)?;
                    Some(tileception_apps::action_command_line(entry, action, &self.terminal_prefix()))
                }) else {
                    return;
                };
                self.launch_command(command, &app);
            }
            Entry::Window(window_id) => {
                self.close_launcher();
                self.fly_to_window(window_id);
            }
            Entry::Source(index) => {
                if let Some(pick) = self.launcher.pick.take() {
                    self.close_launcher();
                    self.source_picked(pick, Some(index));
                }
            }
            Entry::Command(index) => {
                self.close_launcher();
                self.run_builtin(COMMANDS[index].does);
            }
            Entry::Answer(answer) => {
                self.launcher_action(None, crate::plugins::ActionKind::Copy { text: answer.copy, sensitive: false });
            }
            // A folder opens in the terminal with Ctrl.
            Entry::Place(place) if place.folder && mods.ctrl => {
                self.launcher_action(None, crate::plugins::ActionKind::Terminal { directory: place.target });
            }
            Entry::Place(place) => {
                self.launcher_action(None, crate::plugins::ActionKind::Open { target: place.target });
            }
            Entry::Run(line) if mods.ctrl => {
                self.close_launcher();
                // The terminal stays open on a shell afterwards, to read the output.
                let script = format!("{line}; exec \"${{SHELL:-sh}}\"");
                if let Err(error) = self.run_in_terminal(&script) {
                    tracing::warn!("{error}");
                }
            }
            Entry::Run(line) => self.start_run(line),
            Entry::Ask(question) => {
                self.close_launcher();
                self.ask_doctor(&question);
            }
            Entry::Detail { app, row } => self.launch_detail(&app, row),
            Entry::Plugin { plugin, row } => {
                if self.launcher.plugin_pending
                    || self.stale_answer(&Entry::Plugin { plugin: plugin.clone(), row: row.clone() })
                {
                    return;
                }
                let kind = if mods.ctrl
                    && let Some(alternate) = &row.alternate
                {
                    alternate.kind.clone()
                } else if row.actions.len() > 1 && self.launcher.plugin_actions.is_none() {
                    self.launcher.plugin_actions = Some((plugin, row));
                    self.launcher.entries = self.launcher_entries();
                    self.launcher.selected = 0;
                    self.launcher.first = 0;
                    return;
                } else if let Some(action) = row.actions.first() {
                    action.kind.clone()
                } else {
                    return;
                };
                self.count_row_use(&plugin, &row);
                if let crate::plugins::ActionKind::Prompt { prompt } = kind {
                    // In a result's actions, the row stands for one action.
                    let origin = self.launcher.plugin_actions.as_ref().map_or(row, |(_, listed)| listed.clone());
                    self.open_prompt(plugin, *prompt, Some(origin));
                } else {
                    self.launcher_action(Some(plugin), kind);
                }
            }
            Entry::PluginStatus(_) | Entry::ReadingFolder(_) => {}
            Entry::Manage(manage) => self.run_manage(manage),
            Entry::Update(row) => {
                self.close_launcher();
                self.run_update_row(row);
            }
        }
    }

    /// Builds launcher rows for `plugins` / `plugin` management subcommands and their aliases.
    fn manage_rows(&self, text: &str) -> Option<Vec<Entry>> {
        use crate::plugins::Verb;
        let rest = text.strip_prefix("plugins ").or_else(|| text.strip_prefix("plugin "))?.trim_start();
        let (verb, argument) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
        let argument = argument.trim();
        let installed = |make: fn(String) -> Manage| -> Vec<Entry> {
            self.installer
                .record
                .plugins
                .keys()
                .filter(|plugin_id| plugin_id.starts_with(argument))
                .map(|plugin_id| Entry::Manage(make(plugin_id.clone())))
                .collect()
        };
        let rows = match Verb::parse(verb)? {
            Verb::Add if argument.is_empty() => vec![Entry::Manage(Manage::Add)],
            Verb::Add => vec![Entry::Manage(Manage::Source(argument.to_string()))],
            Verb::List => self.installed_rows(),
            Verb::Configure => {
                // Also include plugins from other sources that have a page in
                // Settings.
                let record = &self.installer.record.plugins;
                let pages = self.settings_plugin_pages().into_iter().map(|(plugin_id, _)| plugin_id.to_string());
                let pages =
                    pages.filter(|plugin_id| plugin_id.starts_with(argument) && !record.contains_key(plugin_id));
                installed(Manage::Configure)
                    .into_iter()
                    .chain(pages.map(|plugin_id| Entry::Manage(Manage::Configure(plugin_id))))
                    .collect()
            }
            Verb::Update => {
                let all = (argument.is_empty() && !self.installer.record.plugins.is_empty())
                    .then_some(Entry::Manage(Manage::Update(None)));
                all.into_iter().chain(installed(|plugin_id| Manage::Update(Some(plugin_id)))).collect()
            }
            Verb::Remove => installed(Manage::Remove),
            Verb::Reload => return None,
        };
        if !rows.is_empty() {
            return Some(rows);
        }
        // Only configure, update and remove come here: they act on installed
        // plugins, and say so rather than show nothing.
        Some(vec![if self.installer.record.plugins.is_empty() {
            self.nothing_installed()
        } else {
            let ids: Vec<&str> = self.installer.record.plugins.keys().map(String::as_str).collect();
            Entry::Manage(Manage::Note(
                format!("No installed plugin ID starts with \"{argument}\""),
                format!("Installed: {}", ids.join(", ")),
            ))
        }])
    }

    /// `plugins list`: a row for each plugin installed from a repository.
    fn installed_rows(&self) -> Vec<Entry> {
        let installed = &self.installer.record.plugins;
        if installed.is_empty() {
            return vec![self.nothing_installed()];
        }
        installed.keys().map(|plugin_id| Entry::Manage(Manage::Installed(plugin_id.clone()))).collect()
    }

    /// Why there is nothing to configure, update or remove.
    fn nothing_installed(&self) -> Entry {
        let (title, detail) = match &self.installer.busy {
            Some(busy) => (format!("{busy}..."), FINISH_NOTIFICATION.into()),
            None => ("No plugins installed from GitHub".into(), "Type plugins add owner/repo to install one".into()),
        };
        Entry::Manage(Manage::Note(title, detail))
    }

    /// Enter on a row of [`Self::manage_rows`].
    fn run_manage(&mut self, manage: Manage) {
        use crate::plugin_install::Source;
        let result = match manage {
            Manage::Add => {
                self.launcher.input.set("plugins add ");
                self.refresh_launcher();
                return;
            }
            Manage::Source(text) => {
                let Ok(source) = Source::parse(&text) else { return };
                match self.installer.looked.clone() {
                    Some((looked, Ok(lookup))) if looked == source => {
                        self.close_launcher();
                        self.plugin_install(source, lookup).map(drop)
                    }
                    _ => {
                        let result = self.plugin_look_up(source);
                        self.installer_changed();
                        result
                    }
                }
            }
            Manage::Note(..) => {
                self.close_launcher();
                return;
            }
            Manage::Configure(plugin_id) | Manage::Installed(plugin_id) => {
                self.close_launcher();
                self.plugin_configure(&plugin_id).map(drop)
            }
            Manage::Update(plugin_id) => {
                self.close_launcher();
                self.plugin_update(plugin_id.as_deref()).map(drop)
            }
            Manage::Remove(plugin_id) => {
                self.close_launcher();
                self.plugin_remove(&plugin_id).map(drop)
            }
        };
        if let Err(error) = result {
            self.notify_locally("Plugins", &error, tileception_notify::Urgency::Normal);
        }
    }

    /// The installer looked something up or finished: the rows show it.
    pub(crate) fn installer_changed(&mut self) {
        if !self.launcher.open || self.launcher.plugin_query.is_some() || self.launcher.prompt.is_some() {
            return;
        }
        self.launcher.entries = self.launcher_entries();
        self.launcher.selected = self.launcher.selected.min(self.launcher.entries.len().saturating_sub(1));
        self.schedule_render();
    }

    /// A plugin's name, else its ID.
    fn plugin_name(&self, plugin_id: &str) -> String {
        self.plugins
            .as_ref()
            .and_then(|plugins| plugins.routes.iter().find(|route| route.plugin_id == plugin_id))
            .map(|route| route.info.name.clone())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| plugin_id.to_string())
    }

    /// A [`Manage`] row's glyph, title and detail.
    fn manage_text(&self, manage: &Manage) -> (&'static str, String, String) {
        use crate::plugin_install::Source;
        let installer = &self.installer;
        let source_of =
            |plugin_id: &str| installer.record.plugins.get(plugin_id).map(|installed| installed.source.clone());
        match manage {
            Manage::Add => (glyph::PLUS, "Add a plugin from GitHub".into(), "Type plugins add owner/repo".into()),
            Manage::Source(text) => match Source::parse(text) {
                Err(error) => (glyph::ALERT, "Not a GitHub repository".into(), error),
                Ok(_) if installer.busy.is_some() => (
                    glyph::CLOCK,
                    format!("{}...", installer.busy.as_deref().unwrap_or_default()),
                    FINISH_NOTIFICATION.into(),
                ),
                Ok(source) if installer.looking.as_ref() == Some(&source) => {
                    (glyph::GLOBE, format!("Reading {source}..."), "Getting plugin details from GitHub".into())
                }
                Ok(source) => match &installer.looked {
                    Some((looked, Ok(lookup))) if *looked == source => {
                        let package = &lookup.package;
                        let mut detail = Vec::new();
                        if !package.description.is_empty() {
                            detail.push(package.description.clone());
                        }
                        if !package.needs.is_empty() {
                            detail.push(format!("needs {}", package.needs.join(", ")));
                        }
                        detail.push("Runs with your permissions".into());
                        let version =
                            if package.version.is_empty() { String::new() } else { format!(" {}", package.version) };
                        let commit = crate::plugin_install::short(&lookup.commit);
                        (glyph::PLUS, format!("Install {}{version} at {commit}", package.name), detail.join(" \u{b7} "))
                    }
                    Some((looked, Err(error))) if *looked == source => {
                        (glyph::ALERT, format!("Cannot add {source}"), error.clone())
                    }
                    _ => (glyph::GLOBE, format!("Look up {source}"), "Press Enter to preview the plugin".into()),
                },
            },
            Manage::Configure(plugin_id) => (
                glyph::SETTINGS,
                format!("Configure {}", self.plugin_name(plugin_id)),
                if self.settings_plugin_page_of(plugin_id).is_some() {
                    "Press Enter to open its page in Settings".into()
                } else {
                    "Press Enter to run setup again".into()
                },
            ),
            Manage::Update(None) => (
                glyph::RESTART,
                "Update installed plugins".into(),
                installer.record.plugins.keys().cloned().collect::<Vec<_>>().join(", "),
            ),
            Manage::Update(Some(plugin_id)) => (
                glyph::RESTART,
                format!("Update {}", self.plugin_name(plugin_id)),
                format!("Checks {} for updates", source_of(plugin_id).unwrap_or_default()),
            ),
            Manage::Installed(plugin_id) => {
                let installed = installer.record.plugins.get(plugin_id);
                let commit = installed
                    .and_then(|installed| installed.commit.as_deref())
                    .map_or_else(String::new, |commit| format!(" at {}", crate::plugin_install::short(commit)));
                let name = self.plugin_name(plugin_id);
                (
                    glyph::PLUG,
                    if name == *plugin_id { name } else { format!("{name} ({plugin_id})") },
                    format!("{}{commit}. Press Enter to configure", source_of(plugin_id).unwrap_or_default()),
                )
            }
            Manage::Note(title, detail) => (glyph::PLUG, title.clone(), detail.clone()),
            Manage::Remove(plugin_id) => (
                glyph::CLOSE,
                format!("Remove {}", self.plugin_name(plugin_id)),
                "Runs the plugin's uninstall step, then removes the package".into(),
            ),
        }
    }

    /// The update manager's rows for `up` (or the start of "updates"), while
    /// it runs here.
    fn update_rows(&self, text: &str) -> Option<Vec<Entry>> {
        let query = text.to_lowercase();
        let asked = query == "up" || query.starts_with("up ") || (query.len() >= 3 && "updates".starts_with(&query));
        if !asked || !self.updates_available() {
            return None;
        }
        let updates = &self.updates;
        let totals = updates.snapshot.totals();
        // The manager leads whatever is waiting, so Enter does the same
        // thing for "updates" as it does when nothing is.
        let mut rows = vec![UpdateRow::Choose];
        if !updates.busy() {
            if totals.count > 0 {
                rows.push(UpdateRow::Install);
            }
            if totals.security > 0 && totals.security < totals.count {
                rows.push(UpdateRow::Security);
            }
        }
        if updates.cleanup_summary().is_some() {
            rows.push(UpdateRow::Clean);
        }
        if updates.release().is_some() {
            rows.push(UpdateRow::Release);
        }
        if updates.snapshot.restart {
            rows.push(UpdateRow::Restart);
        }
        if !updates.busy() {
            rows.push(UpdateRow::Check);
        }
        Some(rows.into_iter().map(Entry::Update).collect())
    }

    /// The update rows follow the update manager while they show.
    pub(crate) fn refresh_updates_rows(&mut self) {
        if !self.launcher.entries.iter().any(|entry| matches!(entry, Entry::Update(_))) {
            return;
        }
        self.launcher.entries = self.launcher_entries();
        self.launcher.selected = self.launcher.selected.min(self.launcher.entries.len().saturating_sub(1));
    }

    fn run_update_row(&mut self, row: UpdateRow) {
        use crate::updates::{Page, Task};
        let result = match row {
            UpdateRow::Install => self.updates_install_reviewed(),
            UpdateRow::Security => self.updates_install(true),
            UpdateRow::Check => self.updates_start(Task::Refresh),
            UpdateRow::Choose => {
                self.open_updates(Page::Available);
                Ok(())
            }
            UpdateRow::Clean => {
                self.open_updates(Page::Kernels);
                self.updates_queue_suggested();
                Ok(())
            }
            UpdateRow::Release => {
                self.open_updates(Page::Release);
                Ok(())
            }
            UpdateRow::Restart => {
                self.run_builtin(Does::Power(PowerAction::Restart));
                Ok(())
            }
        };
        if let Err(error) = result {
            self.notify_locally("Updates", &error, tileception_notify::Urgency::Normal);
        }
    }

    /// What Enter does on a [`Manage`] row, for the footer.
    fn manage_enter(&self, manage: &Manage) -> &'static str {
        match manage {
            Manage::Add => "Choose",
            Manage::Source(text) => {
                let source = crate::plugin_install::Source::parse(text).ok();
                match (&self.installer.looked, source) {
                    _ if self.installer.busy.is_some() => "Wait",
                    (Some((looked, Ok(_))), Some(source)) if *looked == source => "Install",
                    (Some((looked, Err(_))), Some(source)) if *looked == source => "Try again",
                    _ => "Look up",
                }
            }
            Manage::Configure(_) | Manage::Installed(_) => "Configure",
            Manage::Note(..) => "Close",
            Manage::Update(_) => "Update",
            Manage::Remove(_) => "Remove",
        }
    }

    fn update_row_text(&self, row: UpdateRow) -> (&'static str, String, String) {
        let updates = &self.updates;
        let totals = updates.snapshot.totals();
        let size = tileception_updates::human_size(totals.bytes);
        match row {
            UpdateRow::Install => {
                let title = if totals.count == 1 {
                    "Install 1 update".into()
                } else {
                    format!("Install all {} updates", totals.count)
                };
                let detail = match totals.security {
                    0 => format!("{size} to download"),
                    count => format!("{size} to download \u{b7} {count} for security"),
                };
                (glyph::ARROW_RIGHT, title, detail)
            }
            UpdateRow::Security => {
                let names: Vec<&str> = updates
                    .snapshot
                    .updates
                    .iter()
                    .filter(|update| update.security)
                    .take(3)
                    .map(|update| update.name.as_str())
                    .collect();
                let title = if totals.security == 1 {
                    "Install the security update".into()
                } else {
                    format!("Install the {} security updates", totals.security)
                };
                (glyph::ALERT, title, names.join(", "))
            }
            UpdateRow::Choose => {
                let detail = match updates.progress() {
                    Some((title, label, _)) => format!("{title} \u{b7} {label}"),
                    None if totals.count == 0 => format!("Up to date \u{b7} {}", updates.checked()),
                    None => "Pick packages in the Updates window".into(),
                };
                (glyph::WINDOW, "Open Updates".into(), detail)
            }
            UpdateRow::Clean => (
                glyph::CLEAR,
                "Clean up old kernels".into(),
                format!("{} \u{b7} review the queue first", updates.cleanup_summary().unwrap_or_default()),
            ),
            UpdateRow::Release => (
                glyph::GLOBE,
                format!(
                    "Upgrade to {} {}",
                    updates.snapshot.system.pretty.split_whitespace().next().unwrap_or_default(),
                    updates.release().unwrap_or_default()
                ),
                "Review upgrade notes first".into(),
            ),
            UpdateRow::Restart => {
                (glyph::RESTART, "Restart to finish updates".into(), "Opens the power menu to confirm".into())
            }
            UpdateRow::Check => (
                glyph::RESTART,
                "Check for updates now".into(),
                if updates.snapshot.checked.is_some() {
                    format!("Last {}", updates.checked())
                } else {
                    "Not checked yet".into()
                },
            ),
        }
    }

    /// Does what a card under the launcher asks. A tool runs like the
    /// panel's, so the typed search and its results stay as they are.
    pub(crate) fn launcher_card_action(&mut self, plugin: &str, action: crate::plugins::ActionKind) {
        match action {
            crate::plugins::ActionKind::Tool { name, arguments } => {
                if let Some(plugins) = &self.plugins {
                    plugins.tool(crate::plugins::Place::Panel, plugin.into(), name, arguments);
                }
            }
            action => self.launcher_action(None, action),
        }
        self.schedule_render();
    }

    /// Built-in answers and places share clipboard/open dispatch with plugins.
    fn launcher_action(&mut self, plugin: Option<String>, action: crate::plugins::ActionKind) {
        use crate::plugins::ActionKind;
        match action {
            ActionKind::Copy { text, sensitive } => {
                self.copy_text_with(text.clone(), sensitive);
                self.launcher.copied = Some((text, Instant::now()));
            }
            ActionKind::Open { target } => {
                self.close_launcher();
                self.spawn("xdg-open", &[target]);
            }
            ActionKind::Run { command, args } => {
                self.close_launcher();
                self.spawn(&command, &args);
            }
            ActionKind::Settings { page } => {
                self.close_launcher();
                self.open_settings_named(&page);
            }
            ActionKind::Terminal { directory } => {
                self.close_launcher();
                self.open_terminal_in(&directory);
            }
            ActionKind::Tool { name, arguments } => {
                let Some(plugin) = plugin else {
                    return;
                };
                if let Some(plugins) = &self.plugins {
                    let generation = plugins.tool(crate::plugins::Place::Launcher, plugin.clone(), name, arguments);
                    self.launcher.plugin_query = Some((generation, plugin));
                    self.launcher.plugin_actions = None;
                    self.launcher.plugin_rows = vec![Entry::PluginStatus("Running plugin action".into())];
                    self.launcher.entries = self.launcher_entries();
                    self.launcher.selected = 0;
                }
            }
            ActionKind::Prompt { prompt } => {
                if let Some(plugin) = plugin {
                    self.open_prompt(plugin, *prompt, None);
                }
            }
        }
    }

    /// The command line an app runs from the launcher, with `[launch_args]`.
    fn app_command(&self, app: &tileception_apps::App) -> String {
        let extra = self.config.launch_args(&app.desktop_id);
        tileception_apps::command_line_with(app, &self.terminal_prefix(), &extra)
    }

    fn launch_detail(&mut self, app_id: &str, row: Detail) {
        let Some(app) = self.launcher.index.get(app_id).cloned() else { return };
        match row {
            Detail::Command | Detail::File => {
                let text = if row == Detail::Command {
                    self.app_command(&app)
                } else {
                    app.source.to_string_lossy().into_owned()
                };
                self.copy_text(text.clone());
                self.launcher.copied = Some((text, Instant::now()));
            }
            Detail::Open => {
                self.close_launcher();
                self.open_in_text_editor(&app.source);
            }
            Detail::EditCopy => {
                self.close_launcher();
                match own_copy(&app) {
                    Ok(copy) => self.open_in_text_editor(&copy),
                    Err(error) => self.notify_locally(
                        "Could not copy the desktop entry",
                        &error,
                        tileception_notify::Urgency::Normal,
                    ),
                }
            }
            Detail::Folder => {
                self.close_launcher();
                if let Some(folder) = app.source.parent() {
                    self.spawn("xdg-open", &[folder.to_string_lossy().into_owned()]);
                }
            }
        }
    }

    /// Opens a file in the default text editor (`mimeapps.list`), a terminal
    /// editor in the configured terminal; without one, its folder. A desktop
    /// file handed to xdg-open could start the app instead.
    fn open_in_text_editor(&self, path: &std::path::Path) {
        let file = path.to_string_lossy().into_owned();
        match self.launcher.apps().default_for("text/plain") {
            Some(editor) => {
                let line = tileception_apps::command_line_with(editor, &self.terminal_prefix(), &[file]);
                self.spawn("sh", &["-c".into(), line]);
            }
            None => {
                let folder = path.parent().map_or_else(|| file.clone(), |folder| folder.to_string_lossy().into_owned());
                self.spawn("xdg-open", &[folder]);
            }
        }
    }

    /// Starts an app's command line and counts it towards its usage.
    fn launch_command(&mut self, command: String, app_id: &str) {
        if self.launcher.home {
            self.launcher.quiet_until = Some(Instant::now() + HOME_QUIET);
        }
        self.close_launcher();
        self.spawn_app(Some(app_id), "sh", &["-c".into(), command]);
        let entry = self.launcher.usage.entry(app_id.to_string()).or_insert(Usage { count: 0, last_used: UNIX_EPOCH });
        entry.count = entry.count.saturating_add(1);
        entry.last_used = SystemTime::now();
        rows::save_usage(&self.launcher.usage, &usage_path(), "launcher usage");
    }

    /// Brings a window into view: restored when minimized, else focused,
    /// with the camera moving to it when it is outside the framed space.
    pub(crate) fn fly_to_window(&mut self, window_id: WindowId) {
        if let Some(area) = self.area_for_window(window_id) {
            self.activate_area(&area);
        }
        let now = self.now();
        if let Some(full) = self.fullscreen
            && full != window_id
        {
            self.set_fullscreen(full, false);
        }
        if self.world.in_overview() {
            self.world.exit_overview(now);
        }
        if self.world.is_minimized(window_id) {
            self.world.restore(window_id, now);
        } else {
            self.world.focus_window(window_id, now);
        }
        self.apply_layout();
        self.persist_layout();
    }

    fn run_builtin(&mut self, does: Does) {
        match does {
            Does::Line(line) => match crate::commands::parse(line) {
                Ok(command) => {
                    if let Err(error) = self.execute(command) {
                        tracing::warn!("launcher command {line:?}: {error}");
                    }
                }
                Err(error) => tracing::warn!("launcher command {line:?}: {error}"),
            },
            Does::Suspend => self.run_power_action(PowerAction::Suspend),
            Does::Power(PowerAction::Uefi) => self.confirm_uefi_restart(),
            Does::Power(action) => {
                self.shell_power_menu();
                if let Some(menu) = self.power_menu.as_mut() {
                    menu.selected = PowerAction::ALL.iter().position(|candidate| *candidate == action).unwrap_or(0);
                }
            }
        }
    }

    /// The shortcut bound to a command, such as "Super+O".
    fn shortcut(&self, does: Does) -> Option<String> {
        let line = match does {
            Does::Line(line) => line,
            Does::Power(_) => "power-menu",
            Does::Suspend => return None,
        };
        let command = crate::commands::parse(line).ok()?;
        let bind = self.config.binds.iter().find(|candidate| candidate.commands.first() == Some(&command))?;
        Some(combo_label(bind.mods, bind.key))
    }

    /// Runs a `>` command in the background; its output comes back to the
    /// launcher if it is still open for the same command.
    fn start_run(&mut self, line: String) {
        let Some(sender) = self.launcher.finished.clone() else { return };
        let mut launch = self.launch("sh", &["-c".into(), line.clone()]);
        if let Some(home) = std::env::var_os("HOME") {
            launch.configure(|command| {
                command.current_dir(&home);
            });
        }
        let epoch = self.launcher.epoch;
        self.launcher.run = Some(Run { line: line.clone(), started: Instant::now(), output: None });
        self.launcher.output_scroll = 0;
        std::thread::spawn(move || {
            let output = capture(launch, RUN_LIMIT, RUN_TIMEOUT);
            let _ = sender.send((epoch, line, output));
        });
    }

    fn run_finished(&mut self, epoch: u64, line: String, output: RunOutput) {
        if !self.launcher.open || self.launcher.epoch != epoch {
            return;
        }
        if let Some(run) = self.launcher.run.as_mut()
            && run.line == line
            && run.output.is_none()
        {
            run.output = Some(output);
            self.schedule_render();
        }
    }

    /// Where everything in the launcher goes, for drawing and for the pointer.
    fn launcher_layout(&self) -> LauncherLayout {
        let results = self.launcher.entries.len();
        let screen = self.output_rect();
        let width = (screen.w - 32.0).clamp(1.0, PANEL_W);
        let grid = self.home_grid();
        let columns = if grid { self.home_columns() } else { 1 };
        let row_h = if grid { TILE_H } else { ROW_H };
        // The welcome screen's panel grows down from its usual top edge and
        // never above it.
        let room_h = if self.launcher.home { screen.bottom() - 16.0 - home_top(screen) } else { screen.h - 32.0 };
        let available = (room_h - PAD * 2.0 - FIELD_H - CAPTION_H - FOOTER_H).max(row_h);
        // A plugin's prompt takes the results' place.
        let prompt_h = self.prompt_height(width - 2.0 * PAD).map(|height| height.min(available));
        let results = if prompt_h.is_some() { 0 } else { results };
        let output_h = self
            .launcher
            .shown_run()
            .map(|_| (OUTPUT_LINES as f64 * OUTPUT_LINE_H + 2.0 * OUTPUT_PAD).min((available - row_h - 6.0).max(0.0)))
            .filter(|output_height| *output_height >= 2.0 * OUTPUT_LINE_H + 2.0 * OUTPUT_PAD);
        let reserved = output_h.map_or(0.0, |output_height| output_height + 6.0);
        let visible_rows = (((available - reserved) / row_h).floor() as usize).max(1);
        let row_count = results.div_ceil(columns).max(1);
        let selected_row = self.launcher.selected / columns;
        let first_row = (self.launcher.first / columns)
            .min(row_count.saturating_sub(visible_rows))
            .min(selected_row)
            .max(selected_row.saturating_sub(visible_rows - 1));
        let first = first_row * columns;
        let visible = results.saturating_sub(first).min(visible_rows * columns);
        let list_h = prompt_h.unwrap_or(row_count.min(visible_rows) as f64 * row_h + reserved);
        let height = PAD + FIELD_H + CAPTION_H + list_h + PAD + FOOTER_H;
        // A fixed top edge, so the field stays put while results come and go.
        // The welcome screen sits lower, under its clock.
        let top = if self.launcher.home {
            home_top(screen).min(screen.bottom() - 16.0 - height).max(screen.y + 16.0)
        } else {
            (screen.y + screen.h * 0.18).min(screen.bottom() - 16.0 - height).max(screen.y + 16.0)
        };
        let panel = Rect::new(screen.x + (screen.w - width) / 2.0, top, width, height);
        let field = Rect::new(panel.x + PAD, panel.y + PAD, panel.w - 2.0 * PAD, FIELD_H);
        let caption = Rect::new(panel.x + PAD + 6.0, field.bottom(), panel.w - 2.0 * PAD - 12.0, CAPTION_H);
        let rows: Vec<Rect> = if grid {
            let tile_w = (panel.w - 2.0 * PAD) / columns as f64;
            (0..visible)
                .map(|index| {
                    let (column, row) = ((index % columns) as f64, (index / columns) as f64);
                    let left = panel.x + PAD + column * tile_w;
                    Rect::new(left + 2.0, caption.bottom() + row * TILE_H, tile_w - 4.0, TILE_H - 4.0)
                })
                .collect()
        } else {
            (0..visible)
                .map(|index| {
                    Rect::new(panel.x + PAD, caption.bottom() + index as f64 * ROW_H, panel.w - 2.0 * PAD, ROW_H - 2.0)
                })
                .collect()
        };
        let output = output_h.map(|output_height| {
            let output_top = caption.bottom() + row_count.min(visible_rows) as f64 * row_h + 6.0;
            Rect::new(panel.x + PAD, output_top, panel.w - 2.0 * PAD, output_height)
        });
        let footer = Rect::new(panel.x, panel.bottom() - FOOTER_H, panel.w, FOOTER_H);
        let prompt = prompt_h.map(|height| Rect::new(panel.x + PAD, caption.bottom(), panel.w - 2.0 * PAD, height));
        let text = Rect::new(field.x + 44.0, field.y, field.w - 58.0, field.h);
        // Under the panel: what is playing, then the plugins' cards, as far
        // as the screen has room for them. The welcome screen has them on
        // its dashboard instead.
        let lowest = screen.bottom() - 8.0;
        let playing = !self.launcher.home && self.media.snapshot.media.active().is_some();
        let media = playing
            .then(|| crate::controls::media_card_layout(panel.x, panel.bottom() + 12.0, panel.w))
            .filter(|card| card.rect.bottom() <= lowest);
        let mut cards = Vec::new();
        if !self.launcher.home && (media.is_some() || !playing) {
            let mut top = media.as_ref().map_or(panel.bottom() + 12.0, |card| card.rect.bottom() + CARD_GAP);
            let offered = self.plugins.as_ref().map(crate::plugins::Host::launcher_cards).unwrap_or_default();
            for (plugin, card) in offered {
                let laid = crate::panel::card_layout(card, panel.x, top, panel.w);
                if laid.rect.bottom() > lowest {
                    break;
                }
                top = laid.rect.bottom() + CARD_GAP;
                cards.push((plugin.to_string(), card.clone(), laid));
            }
        }
        // Items the panel has grown over, with a longer list of results
        // than the apps it shows with nothing typed, hide until it shrinks.
        let dashboard = if self.launcher.home {
            self.dashboard_slots().into_iter().filter(|slot| !slot.rect.intersects(&panel)).collect()
        } else {
            Vec::new()
        };
        let adding = if self.launcher.home { self.dashboard_adding(footer) } else { None };
        LauncherLayout {
            panel,
            field,
            text,
            caption,
            rows,
            first,
            output,
            prompt,
            footer,
            media,
            cards,
            dashboard,
            adding,
        }
    }

    /// The welcome screen's dashboard items as they show now: without the
    /// ones its panel has grown over.
    pub(crate) fn home_dashboard_slots(&self) -> Vec<crate::dashboard::Slot> {
        self.launcher_layout().dashboard
    }

    /// What the dashboard keeps clear for the welcome screen's panel:
    /// centred, under its clock, as tall as the panel is with nothing
    /// typed (a full grid of apps), in whole cells of the dashboard's grid.
    /// Also while the welcome screen is closed. A longer list of results
    /// grows the panel over the items below it, which hide meanwhile: see
    /// `launcher_layout`.
    pub(crate) fn home_panel(&self) -> Rect {
        let screen = self.output_rect();
        let width = (screen.w - 32.0).clamp(1.0, PANEL_W);
        let tiles = MAX_ROWS.div_ceil(self.home_columns()) as f64 * TILE_H;
        let height = crate::dashboard::whole_cells(PAD * 2.0 + FIELD_H + CAPTION_H + tiles + FOOTER_H);
        Rect::new(screen.x + (screen.w - width) / 2.0, home_top(screen), width, height)
    }

    /// Where the welcome screen's clock begins at the top, or its panel
    /// when there is no room for the clock: what the dashboard keeps clear
    /// above the panel, also while the welcome screen is closed.
    pub(crate) fn home_clock_top(&self) -> f64 {
        let top = self.home_panel().y;
        clock_top(top, self.output_rect().y).unwrap_or(top)
    }

    /// The welcome screen with nothing typed: apps as a grid of tiles.
    fn home_grid(&self) -> bool {
        self.launcher.home && self.launcher.input.text.is_empty()
    }

    /// Whether the welcome screen takes the pointer here. Elsewhere the
    /// desktop (bars, the notification panel) gets it as usual.
    pub fn home_contains(&self, point: Point) -> bool {
        self.launcher_layout().covers(point)
    }

    pub fn launcher_at(&self, point: Point) -> Option<usize> {
        let layout = self.launcher_layout();
        layout.rows.iter().position(|row| row.contains(point)).map(|offset| layout.first + offset)
    }

    pub(crate) fn launcher_pointer_target(&self, point: Point) -> Option<crate::ui::PointerTarget> {
        let layout = self.launcher_layout();
        // The dashboard's list of what can be added lies over the panel.
        if let Some(adding) = &layout.adding {
            if let Some((rect, click)) = adding.target_at(point) {
                return Some(crate::ui::PointerTarget::button(rect, PointerAction::Dashboard(click)));
            }
            if adding.covers(point) {
                return None;
            }
        }
        if let Some(area) = layout.prompt {
            if launcher_settings_button(layout.footer).contains(point) {
                return Some(crate::ui::PointerTarget::button(
                    launcher_settings_button(layout.footer),
                    PointerAction::Settings,
                ));
            }
            return self.prompt_pointer_target(area, point);
        }
        if layout.field.contains(point) {
            return Some(crate::ui::PointerTarget::new(
                layout.field,
                PointerAction::Search,
                smithay::input::pointer::CursorIcon::Text,
            ));
        }
        let settings = launcher_settings_button(layout.footer);
        if settings.contains(point) {
            return Some(crate::ui::PointerTarget::button(settings, PointerAction::Settings));
        }
        if let Some(card) = &layout.media
            && let Some(target) = self.media_pointer_target(card, point)
        {
            return Some(target);
        }
        for (plugin, card, laid) in &layout.cards {
            if laid.rect.contains(point) {
                let (rect, action) = crate::panel::card_action_at(card, laid, point)?;
                return Some(crate::ui::PointerTarget::button(rect, PointerAction::Card(plugin.clone(), action)));
            }
        }
        if let Some((rect, click)) = Tileception::dashboard_remove_at(&layout.dashboard, point) {
            return Some(crate::ui::PointerTarget::button(rect, PointerAction::Dashboard(click)));
        }
        // The button resizing an item is held, not clicked.
        if Tileception::dashboard_resize_at(&layout.dashboard, point).is_some() {
            return None;
        }
        for slot in &layout.dashboard {
            if let crate::dashboard::Shown::Media { card } = &slot.what
                && let Some(target) = self.media_pointer_target(card, point)
            {
                return Some(target);
            }
        }
        if layout.dashboard.iter().any(|slot| slot.rect.contains(point)) {
            // Only a card's controls (and the button removing an item) are buttons; the items themselves are
            // held to drag them, and clicked when let go where they were.
            let (rect, click) = Tileception::dashboard_control_at(&layout.dashboard, point)?;
            return Some(crate::ui::PointerTarget::button(rect, PointerAction::Dashboard(click)));
        }
        if self.launcher.plugin_pending {
            return None;
        }
        layout.rows.iter().enumerate().find_map(|(index, rect)| {
            let entry = self.launcher.entries.get(layout.first + index)?;
            rect.contains(point).then(|| crate::ui::PointerTarget::button(*rect, PointerAction::Entry(entry.clone())))
        })
    }

    pub fn launcher_motion(&mut self, point: Point) {
        if self.launcher.selecting {
            self.launcher_cursor_at(point, true);
            return;
        }
        if let Some(index) = self.launcher_at(point) {
            self.select_launcher(index);
        }
    }

    pub fn launcher_click(&mut self, point: Point) {
        let layout = self.launcher_layout();
        if self.dashboard_press(&layout.dashboard, layout.adding.as_ref(), point) {
            self.schedule_render();
            return;
        }
        if let Some(target) = self.launcher_pointer_target(point) {
            target.activate(self, point);
        } else if !layout.covers(point) && !self.launcher.home {
            // A click beside a card's button is a miss, not a way out.
            self.close_launcher();
        }
    }

    pub fn launcher_release(&mut self) {
        if std::mem::take(&mut self.launcher.selecting) {
            let selected = match &self.launcher.prompt {
                Some(_) => self.prompt_selected_text(),
                None => self.launcher.input.selected_text(),
            };
            self.offer_primary(selected);
        }
    }

    fn launcher_cursor_at(&mut self, point: Point, extend: bool) {
        if self.launcher.prompt.is_some() {
            return self.prompt_caret(point, extend);
        }
        let text = self.launcher_layout().text;
        self.launcher.input.click(
            &mut self.text.borrow_mut(),
            &self.theme.font,
            self.theme.font_size * SEARCH_SCALE,
            text.w as f32,
            (point.x - text.x) as f32,
            extend,
        );
        self.launcher.edited = Instant::now();
    }

    pub fn launcher_elements(&self, renderer: &mut GlesRenderer) -> Vec<OutputElement> {
        if !self.launcher.open {
            return Vec::new();
        }
        let theme = &self.theme;
        let entries = &self.launcher.entries;
        let layout = self.launcher_layout();
        let input = &self.launcher.input;
        let mut painter = Painter::new(self, renderer);

        // Fades in while dropping into place.
        let shown = ease_out(self.launcher.opened.elapsed().as_secs_f64() / 0.16);
        painter.alpha = shown as f32;
        let clock = clock_top(layout.panel.y, self.output_rect().y).filter(|_| self.launcher.home);
        if let Some(top) = clock {
            // The welcome screen leaves the wallpaper as it is, under a clock.
            let now = LocalTime::now();
            let clock = now.as_ref().map(LocalTime::clock).unwrap_or_default();
            let date = now.as_ref().map(LocalTime::date).unwrap_or_default();
            let scale = (layout.panel.y - top) / 156.0;
            let shadow = Colour([0.0, 0.0, 0.0, 0.45]);
            let clock_style =
                Style::new(theme.font_size * 5.4 * scale as f32, theme.text).weight(300).align(Align::Centre);
            let date_style = Style::new(theme.font_size * 1.25, theme.text.alpha(0.85)).align(Align::Centre);
            let clock_rect = Rect::new(layout.panel.x, top, layout.panel.w, 96.0 * scale);
            let date_rect = Rect::new(layout.panel.x, top + 96.0 * scale, layout.panel.w, 30.0);
            // A soft shadow keeps the clock readable on any wallpaper.
            painter.text(
                &clock,
                Rect::new(clock_rect.x + 1.5, clock_rect.y + 2.0, clock_rect.w, clock_rect.h),
                Style { colour: shadow, ..clock_style },
            );
            painter.text(&clock, clock_rect, clock_style);
            painter.text(
                &date,
                Rect::new(date_rect.x + 1.0, date_rect.y + 1.5, date_rect.w, date_rect.h),
                Style { colour: shadow, ..date_style },
            );
            painter.text(&date, date_rect, date_style);
        } else if !self.launcher.home {
            painter.fill(self.output_rect(), Colour([0.0, 0.0, 0.0, 0.32]), 0.0);
        }
        painter.offset = (0.0, (shown - 1.0) * 12.0);
        painter.popup(layout.panel);

        // The search field, glowing softly as the place where typing goes.
        painter.shape(
            layout.field,
            Shape {
                border_width: 1.0,
                border: theme.accent.alpha(0.45),
                glow_radius: theme.glow * 0.6,
                glow: theme.accent.alpha(0.12),
                ..Shape::filled(theme.background, theme.radius)
            },
        );
        let typing = !input.text.is_empty();
        let running = answers::command(&input.text).is_some();
        painter.glyph(
            if running { glyph::TERMINAL } else { glyph::SEARCH },
            Rect::new(layout.field.x + 8.0, layout.field.y, 28.0, layout.field.h),
            18,
            if typing { theme.accent } else { theme.muted },
        );
        let size = theme.font_size * SEARCH_SCALE;
        if !typing {
            let hint = Rect::new(layout.text.x + 4.0, layout.text.y, layout.text.w - 4.0, layout.text.h);
            let hint_text = if self.launcher.pick.is_some() {
                "Choose a screen or window to share"
            } else {
                "Search, calculate, or > run a command"
            };
            painter.text(hint_text, hint, Style::new(size, theme.muted));
        }
        let field = self.text.borrow_mut().field(
            &input.text,
            &theme.font,
            size,
            theme.text,
            layout.text.w as f32,
            crate::text::Field {
                cursor: input.cursor,
                anchor: input.anchor,
                // A prompt's fields have the caret then.
                visible: self.launcher.prompt.is_none() && self.launcher.edited.elapsed().as_millis() % 1000 < 600,
                accent: theme.accent.straight_rgba8(),
            },
        );
        if let Some(image) = field {
            painter.image(&image.buffer, (layout.text.x, layout.text.y + (layout.text.h - image.height) / 2.0));
        }
        // The rest of the chosen name, greyed out after what was typed.
        let chosen = match entries.get(self.launcher.selected) {
            Some(Entry::App(app_id)) => self.launcher.index.get(app_id).map(|app| app.name.as_str()),
            _ => None,
        };
        if let Some(rest) = chosen.and_then(|name| completion(&input.text, name))
            && input.cursor == input.text.len()
            && input.anchor.is_none()
        {
            let typed = painter.measure(&input.text, 4096.0, Style::new(size, theme.text)).0;
            let room = layout.text.w - typed - 4.0;
            if room > 24.0 {
                let slot = Rect::new(layout.text.x + typed + 1.0, layout.text.y, room, layout.text.h);
                painter.text(rest, slot, Style::new(size, theme.muted.alpha(0.8)));
            }
        }

        let grid = self.home_grid();
        let trimmed = input.text.trim_start();
        let details_caption = match entries.first() {
            Some(Entry::Detail { app, .. }) => {
                self.launcher.index.get(app).map(|app| format!("ABOUT {}", app.name.to_uppercase()))
            }
            _ => None,
        }
        .or_else(|| self.plugin_caption());
        let caption = if running {
            "COMMAND"
        } else if let Some(caption) = details_caption.as_deref() {
            caption
        } else if trimmed.starts_with(':') {
            "CHARACTERS"
        } else if typing {
            "RESULTS"
        } else if self.launcher.usage.is_empty() {
            "APPLICATIONS"
        } else {
            "FREQUENTLY USED"
        };
        let caption = if layout.prompt.is_none() && layout.rows.len() < entries.len() {
            format!(
                "{caption} · {} to {} of {} · Scroll for more",
                layout.first + 1,
                layout.first + layout.rows.len(),
                entries.len()
            )
        } else {
            caption.to_string()
        };
        painter.text(&caption, layout.caption, Style::new(theme.font_size * 0.85, theme.muted).bold());

        if let Some(area) = layout.prompt {
            painter.clipped(area, |painter| self.draw_prompt(painter, area));
        } else if entries.is_empty() && !self.launcher.paths.pending() {
            let area = Rect::new(
                layout.panel.x,
                layout.caption.bottom(),
                layout.panel.w,
                layout.footer.y - layout.caption.bottom(),
            );
            let (icon, message) = if running {
                (glyph::TERMINAL, "Type a command to run".to_string())
            } else if trimmed.starts_with(':') && trimmed.len() == 1 {
                (glyph::SEARCH, "Type a name, such as :thumbs or :arrow".to_string())
            } else {
                (glyph::SEARCH, format!("Nothing matches \"{}\"", input.text.trim()))
            };
            painter.glyph(icon, Rect::new(area.x + 12.0, area.y, 36.0, area.h), 24, theme.muted.alpha(0.7));
            painter.text(
                &message,
                Rect::new(area.x + 52.0, area.y, area.w - 68.0, area.h),
                Style::new(theme.font_size, theme.muted).align(Align::Centre),
            );
        }
        for (index, (entry, row)) in entries.iter().skip(layout.first).zip(&layout.rows).enumerate() {
            let selected = layout.first + index == self.launcher.selected;
            if grid {
                if let Entry::App(app_id) = entry
                    && let Some(app) = self.launcher.index.get(app_id)
                {
                    self.draw_tile(&mut painter, app, *row, selected);
                }
                continue;
            }
            self.draw_entry(&mut painter, entry, *row, selected);
        }
        if let (Some(area), Some(run)) = (layout.output, self.launcher.shown_run()) {
            self.draw_output(&mut painter, area, run);
        }

        // Keys along the bottom, under a hairline.
        let footer = layout.footer;
        painter.fill(Rect::new(footer.x + 1.0, footer.y, footer.w - 2.0, 1.0), theme.border, 0.0);
        let selected = entries.get(self.launcher.selected);
        let enter = match selected {
            Some(Entry::Answer(_)) => "Copy",
            Some(Entry::Run(_)) => "Run",
            Some(Entry::Place(_) | Entry::Window(_)) => "Open",
            Some(Entry::Source(_)) => "Share",
            Some(Entry::Command(_)) => "Do it",
            Some(Entry::Manage(manage)) => self.manage_enter(manage),
            Some(Entry::Ask(_)) => "Ask",
            Some(Entry::Detail { row: Detail::Command | Detail::File, .. }) => "Copy",
            Some(Entry::Detail { .. }) => "Open",
            Some(Entry::Plugin { row, .. }) if row.actions.len() > 1 && self.launcher.plugin_actions.is_none() => {
                "Actions"
            }
            Some(Entry::Plugin { row, .. }) => {
                row.actions.first().map(|action| action.title.as_str()).unwrap_or("Choose")
            }
            _ => "Launch",
        };
        let close = if self.launcher.home { ("Esc", "Clear") } else { ("Esc", "Close") };
        let hints: Vec<(&str, &str)> = if self.launcher.prompt.is_some() {
            self.prompt_hints()
        } else if self.launcher.home && !typing {
            vec![("Type", "Search"), ("\u{2190}\u{2192}", "Choose"), ("Enter", "Launch")]
        } else if matches!(selected, Some(Entry::Run(_))) {
            vec![("Enter", "Run here"), ("Ctrl+Enter", "In a terminal"), close]
        } else if matches!(selected, Some(Entry::Place(place)) if place.folder) {
            vec![
                ("\u{2191}\u{2193}", "Choose"),
                ("Tab", "Complete"),
                ("Enter", "Open"),
                ("Ctrl+Enter", "Terminal"),
                close,
            ]
        } else if matches!(selected, Some(Entry::Place(place)) if place.completion.is_some()) {
            vec![("\u{2191}\u{2193}", "Choose"), ("Tab", "Complete"), ("Enter", "Open"), close]
        } else if let Some(Entry::Plugin { row, .. }) = selected
            && self.launcher.plugin_actions.is_none()
            && (row.completion.is_some() || row.alternate.is_some())
        {
            let mut hints = vec![("\u{2191}\u{2193}", "Choose")];
            if row.completion.is_some() {
                hints.push(("Tab", "Complete"));
            }
            hints.push(("Enter", enter));
            if let Some(alternate) = &row.alternate {
                hints.push(("Ctrl+Enter", alternate.title.as_str()));
            }
            hints.push(close);
            hints
        } else if self.launcher.details.is_some() || self.launcher.plugin_actions.is_some() {
            vec![("\u{2191}\u{2193}", "Choose"), ("Enter", enter), ("Esc", "Back")]
        } else if matches!(selected, Some(Entry::App(_))) {
            vec![("\u{2191}\u{2193}", "Choose"), ("Enter", enter), ("Alt+Enter", "Details"), close]
        } else {
            vec![("\u{2191}\u{2193}", "Choose"), ("Enter", enter), close]
        };
        // Room for the settings button, and the dashboard's "+" beside it.
        let buttons = if layout.adding.is_some() { 88. } else { 52. };
        painter.clipped(Rect::new(footer.x, footer.y, (footer.w - buttons).max(1.), footer.h), |painter| {
            painter.key_hints(&hints, footer.x + 16.0, footer.y + footer.h / 2.0, false);
        });
        let settings = launcher_settings_button(footer);
        let hovered = settings.contains(Point::new(self.pointer.x, self.pointer.y));
        if hovered {
            painter.fill(settings, theme.surface_raised, 5.);
        }
        painter.glyph(
            glyph::SETTINGS,
            Rect::new(settings.x + 6., settings.y + 6., 20., 20.),
            18,
            if hovered { theme.accent } else { theme.muted },
        );
        // With the footer, so it slides in with the panel; its list goes
        // over the panel's rows.
        if let Some(adding) = &layout.adding {
            self.draw_adding(&mut painter, adding);
        }

        if let (Some(card), Some(player)) = (&layout.media, self.media.snapshot.media.active()) {
            painter.popup(card.rect);
            let pointer = Point::new(self.pointer.x, self.pointer.y);
            self.draw_media_card(&mut painter, card, player, pointer);
        }
        for (_, card, laid) in &layout.cards {
            painter.popup(laid.rect);
            let pointer = Point::new(self.pointer.x, self.pointer.y);
            self.draw_plugin_card(&mut painter, card, laid, pointer, theme.surface);
        }
        painter.offset = (0.0, 0.0);
        self.draw_dashboard(&mut painter, &layout.dashboard);
        let mut elements = painter.finish();
        // Plugins' own surfaces, inside the frames drawn for them.
        elements.splice(0..0, self.dashboard_surface_elements(renderer, &layout.dashboard));
        elements
    }

    /// One row of results: an icon, a title over a detail line, and on the
    /// right the key that acts on it (Enter when chosen, else its shortcut).
    fn draw_entry(&self, painter: &mut Painter, entry: &Entry, row: Rect, selected: bool) {
        let theme = &self.theme;
        if selected {
            painter.shape(row, Shape { radius: theme.radius, fill: theme.selected(), ..Default::default() });
            painter.shape(Rect::new(row.x, row.y + 12.0, 3.0, row.h - 24.0), Shape::filled(theme.accent, 1.5));
        }
        let icon = Rect::new(row.x + 14.0, row.y + (row.h - 32.0) / 2.0, 32.0, 32.0);
        let glyph_box = |painter: &mut Painter, glyph: &'static str, colour: Colour| {
            painter.fill(icon, theme.surface_raised, theme.radius);
            painter.glyph(glyph, icon, 18, colour);
        };
        let mut title_style =
            Style::new(theme.font_size * 1.05, if selected { theme.text } else { theme.text.alpha(0.88) });
        if selected {
            title_style = title_style.bold();
        }
        let mut right: Option<String> = None;
        let mut copied = false;
        let (title, detail): (String, Option<String>) = match entry {
            Entry::App(app_id) => {
                let Some(app) = self.launcher.index.get(app_id) else { return };
                self.draw_app_icon(painter, icon, &app.desktop_id, app.icon.as_deref(), &app.name);
                (app.name.clone(), subtitle(app).map(str::to_string))
            }
            Entry::Action { app, action } => {
                let Some(entry) = self.launcher.index.get(app) else { return };
                let Some(action) = entry.actions.get(*action) else { return };
                let icon_name = action.icon.as_deref().or(entry.icon.as_deref());
                self.draw_app_icon(painter, icon, &entry.desktop_id, icon_name, &entry.name);
                (action.name.clone(), Some(entry.name.clone()))
            }
            Entry::Window(window_id) => {
                let Some(window) = self.windows.get(window_id) else { return };
                let app = crate::state::app_id(window);
                self.draw_app_icon(painter, icon, &app, None, &app);
                let state = if self.minimized_anywhere(*window_id) { "Minimized window" } else { "Open window" };
                let name = self
                    .launcher
                    .index
                    .get(&format!("{app}.desktop"))
                    .map_or(app.clone(), |desktop| desktop.name.clone());
                (crate::state::window_title(window), Some(format!("{name} \u{b7} {state}")))
            }
            Entry::Source(index) => {
                let Some(choice) = self.launcher.pick.as_ref().and_then(|pick| pick.choices.get(*index)) else {
                    return;
                };
                match &choice.what {
                    crate::share_pick::Shared::Screen { .. } => glyph_box(painter, glyph::MONITOR, theme.accent),
                    crate::share_pick::Shared::Window { window: Some(window_id), .. }
                        if let Some(window) = self.windows.get(window_id) =>
                    {
                        let app = crate::state::app_id(window);
                        self.draw_app_icon(painter, icon, &app, None, &app);
                    }
                    crate::share_pick::Shared::Window { .. } => glyph_box(painter, glyph::WINDOW, theme.accent),
                }
                self.source_row(choice)
            }
            Entry::Manage(manage) => {
                let (glyph, title, detail) = self.manage_text(manage);
                glyph_box(painter, glyph, if glyph == glyph::ALERT { theme.warning } else { theme.accent });
                (title, Some(detail))
            }
            Entry::Update(row) => {
                let (icon, title, detail) = self.update_row_text(*row);
                glyph_box(painter, icon, if *row == UpdateRow::Security { theme.warning } else { theme.accent });
                (title, Some(detail))
            }
            Entry::Command(index) => {
                let command = &COMMANDS[*index];
                glyph_box(painter, command.glyph, theme.accent);
                let row = self.command_row(command);
                right = row.shortcut;
                (row.title, Some(row.detail))
            }
            Entry::Answer(answer) => {
                let row = rows::answer_row(answer);
                self.draw_row_icon(painter, icon, &row, None, false);
                copied = self.row_copied(&row);
                if row.large {
                    title_style = Style::new(theme.font_size * 1.15, theme.text).bold();
                }
                right = row.shortcut;
                (row.title, Some(row.detail))
            }
            Entry::Place(place) => {
                let glyph = if place.link {
                    glyph::GLOBE
                } else if place.folder {
                    glyph::FOLDER
                } else {
                    glyph::FILE
                };
                glyph_box(painter, glyph, theme.accent);
                (place.title.clone(), Some(place.detail.clone()))
            }
            Entry::ReadingFolder(dir) => {
                glyph_box(painter, glyph::FOLDER, theme.muted);
                ("Reading folder\u{2026}".into(), Some(dir.clone()))
            }
            Entry::Run(line) => {
                glyph_box(painter, glyph::TERMINAL, theme.accent);
                (format!("Run {line}"), Some("Shows output here; Ctrl+Enter to run in a terminal".into()))
            }
            Entry::Plugin { plugin, row } => {
                let fallback = self
                    .plugins
                    .as_ref()
                    .and_then(|plugins| plugins.routes.iter().find(|route| &route.plugin_id == plugin))
                    .and_then(|route| route.info.icon.as_deref());
                self.draw_row_icon(painter, icon, row, fallback, self.launcher.plugin_actions.is_some());
                copied = self.row_copied(row);
                if row.large {
                    title_style = Style::new(theme.font_size * 1.15, theme.text).bold();
                }
                right = row.shortcut.clone();
                (row.title.clone(), Some(row.detail.clone()))
            }
            Entry::PluginStatus(message) => {
                glyph_box(painter, glyph::PLUG, theme.muted);
                (message.clone(), Some("Launcher plugins; type plugins to see status".into()))
            }
            Entry::Ask(question) => {
                glyph_box(painter, glyph::CHAT, theme.accent);
                title_style = Style::new(theme.font_size * 1.05, theme.text).bold();
                ("Ask the Wizard".into(), Some(question.clone()))
            }
            Entry::Detail { app, row } => {
                let Some(app) = self.launcher.index.get(app) else { return };
                let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
                let source = tilde(&app.source, &home);
                let (glyph, title, detail) = match row {
                    Detail::Command => {
                        let command = self.app_command(app);
                        copied = self.launcher.just_copied(&command);
                        (glyph::TERMINAL, command, "Command \u{b7} Enter to copy".to_string())
                    }
                    Detail::File => {
                        copied = self.launcher.just_copied(&app.source.to_string_lossy());
                        (glyph::FILE, source, format!("{} \u{b7} Enter to copy path", entry_origin(&app.source)))
                    }
                    Detail::Open => (glyph::FILE, "Open the desktop file".into(), "In the text editor".into()),
                    Detail::EditCopy => {
                        let copy = tileception_apps::user_applications_dir()
                            .map(|dir| tilde(&dir.join(&app.desktop_id), &home))
                            .unwrap_or_default();
                        (glyph::COPY, "Edit a copy".into(), format!("Saves to {copy} (overrides the system entry)"))
                    }
                    Detail::Folder => (glyph::FOLDER, "Show in folder".into(), source),
                };
                glyph_box(painter, glyph, theme.accent);
                (title, Some(detail))
            }
        };

        // What is on the right: "Copied", the Enter key, or a shortcut.
        let mut right_w = 0.0;
        if copied {
            let label_style = Style::new(theme.font_size * 0.9, theme.accent).bold();
            let width = painter.measure("Copied", 200.0, label_style).0;
            let left = row.right() - 12.0 - width;
            painter.text("Copied", Rect::new(left, row.y, width, row.h), label_style);
            painter.glyph(glyph::CHECK, Rect::new(left - 22.0, row.y, 18.0, row.h), 16, theme.accent);
            right_w = width + 28.0;
        } else if selected {
            let width = painter.keycap_width("Enter");
            painter.keycap("Enter", row.right() - 12.0 - width, row.y + row.h / 2.0);
            right_w = width + 4.0;
        } else if let Some(keys) = &right {
            let width = painter.keycap_width(keys);
            painter.keycap(keys, row.right() - 12.0 - width, row.y + row.h / 2.0);
            right_w = width + 4.0;
        }
        let text_x = icon.right() + 14.0;
        let text_w = row.right() - text_x - 12.0 - right_w - 8.0;
        match detail.filter(|text| !text.is_empty()) {
            Some(detail) => {
                painter.text(&title, Rect::new(text_x, row.y + 7.0, text_w, 22.0), title_style);
                painter.text(
                    &detail,
                    Rect::new(text_x, row.y + 27.0, text_w, 18.0),
                    Style::new(theme.font_size * 0.92, theme.muted),
                );
            }
            None => {
                painter.text(&title, Rect::new(text_x, row.y, text_w, row.h), title_style);
            }
        }
    }

    /// Draws a swatch, character tile or action icon in the action picker. Otherwise, uses the row
    /// icon, source icon or plug icon in that order.
    fn draw_row_icon(
        &self,
        painter: &mut Painter,
        icon: Rect,
        row: &crate::plugins::Row,
        fallback: Option<&str>,
        listing_actions: bool,
    ) {
        let theme = &self.theme;
        let glyph_box = |painter: &mut Painter, glyph: &'static str| {
            painter.fill(icon, theme.surface_raised, theme.radius);
            painter.glyph(glyph, icon, 18, theme.accent);
        };
        if let Some([red, green, blue]) = row.swatch.as_deref().and_then(rows::swatch) {
            let colour = Colour([f32::from(red) / 255.0, f32::from(green) / 255.0, f32::from(blue) / 255.0, 1.0]);
            painter
                .shape(icon, Shape { border_width: 1.0, border: theme.border, ..Shape::filled(colour, theme.radius) });
            return;
        }
        if let Some(character) = row.character.as_deref().map(rows::tile).filter(|tile| !tile.is_empty()) {
            painter.fill(icon, theme.surface_raised, theme.radius);
            painter.text(&character, icon, Style::new(theme.font_size * 1.3, theme.text).align(Align::Centre));
            return;
        }
        let named = row.icon.as_deref().or(fallback);
        if let Some(action) = row.actions.first().filter(|_| listing_actions) {
            glyph_box(painter, plugin_action_glyph(&action.kind));
        } else if let Some(glyph) = named.and_then(glyph::named) {
            glyph_box(painter, glyph);
        } else {
            match named.map_or(IconState::Missing, |name| self.launcher.icon(name, 32)) {
                IconState::Ready(buffer) => painter.image(&buffer, (icon.x, icon.y)),
                IconState::Loading => {}
                IconState::Missing => glyph_box(painter, glyph::PLUG),
            }
        }
    }

    /// Checks whether Enter copied from the row directly or a prompt opened from the row completed
    /// the copy.
    fn row_copied(&self, row: &crate::plugins::Row) -> bool {
        row.actions.iter().any(|action| {
            matches!(&action.kind, crate::plugins::ActionKind::Copy { text, .. } if self.launcher.just_copied(text))
        }) || self
            .launcher
            .copied_row
            .as_ref()
            .is_some_and(|(copied, when)| copied == row && when.elapsed() < COPIED_FOR)
    }

    /// Builds a command row from its name, description and bound shortcut.
    fn command_row(&self, command: &Builtin) -> crate::plugins::Row {
        let detail = match command.does {
            Does::Line("terminal") => format!("Open {}", self.terminal),
            Does::Line("do-not-disturb") => {
                let enabled = self.do_not_disturb();
                format!("Tileception \u{b7} currently {}", if enabled { "on" } else { "off" })
            }
            Does::Power(_) => "Tileception \u{b7} confirm in the power menu".into(),
            Does::Line("feedback") => "Preview and confirm a new GitHub issue".into(),
            _ => "Tileception".into(),
        };
        crate::plugins::Row {
            title: command.name.to_string(),
            detail,
            shortcut: self.shortcut(command.does),
            ..crate::plugins::Row::default()
        }
    }

    /// An app's icon, or its initial on the accent when it has none.
    fn draw_app_icon(&self, painter: &mut Painter, bounds: Rect, app_id: &str, icon: Option<&str>, name: &str) {
        let theme = &self.theme;
        let image = icon
            .map_or(IconState::Missing, |icon| self.launcher.icon(icon, 32))
            .or_else(|| self.launcher.app_icon(app_id, 32));
        if let IconState::Ready(image) = &image {
            painter.image(image, (bounds.x, bounds.y));
        } else if image.is_missing() {
            painter.shape(
                bounds,
                Shape { radius: theme.radius, fill: (theme.accent, theme.accent_end), ..Default::default() },
            );
            let initial: String = name.chars().take(1).collect::<String>().to_uppercase();
            painter.text(
                &initial,
                bounds,
                Style::new(theme.font_size * 1.2, theme.on_accent).bold().align(Align::Centre),
            );
        }
    }

    /// What a `>` command printed: the last lines that fit, and how it ended.
    fn draw_output(&self, painter: &mut Painter, area: Rect, run: &Run) {
        let theme = &self.theme;
        painter.shape(
            area,
            Shape { border_width: 1.0, border: theme.border, ..Shape::filled(theme.background, theme.radius) },
        );
        let inner = Rect::new(area.x + 12.0, area.y + OUTPUT_PAD, area.w - 24.0, area.h - 2.0 * OUTPUT_PAD);
        let line_style = Style::new(theme.font_size * 0.88, theme.text.alpha(0.9));
        let status_style = Style::new(theme.font_size * 0.85, theme.muted);
        let Some(output) = &run.output else {
            let dots = ".".repeat(1 + (run.started.elapsed().as_millis() / 400 % 3) as usize);
            painter.text(&format!("Running{dots}"), Rect::new(inner.x, inner.y, inner.w, OUTPUT_LINE_H), status_style);
            return;
        };
        let status = match &output.status {
            RunStatus::Exited(0) => "Finished".to_string(),
            RunStatus::Exited(code) => format!("Exit status {code}"),
            RunStatus::Signal(signal) => format!("Stopped by signal {signal}"),
            RunStatus::TimedOut => format!("Stopped after {} s", RUN_TIMEOUT.as_secs()),
            RunStatus::Failed(error) => format!("Could not run: {error}"),
        };
        let status = if output.truncated { format!("{status} \u{b7} output cut at 64 KB") } else { status };
        let lines: Vec<&str> = output.text.lines().collect();
        let room = ((inner.h / OUTPUT_LINE_H).floor() as usize).saturating_sub(1).max(1);
        let end = lines.len().saturating_sub(self.launcher.output_scroll);
        let start = end.saturating_sub(room);
        let shown = &lines[start..end];
        if lines.is_empty() {
            painter.text("No output", Rect::new(inner.x, inner.y, inner.w, OUTPUT_LINE_H), status_style);
        }
        for (index, line) in shown.iter().enumerate() {
            let line_rect = Rect::new(inner.x, inner.y + index as f64 * OUTPUT_LINE_H, inner.w, OUTPUT_LINE_H);
            painter.text(line, line_rect, line_style);
        }
        let status = if lines.len() > room {
            format!("{status} \u{b7} lines {}-{end} of {} \u{b7} \u{2191}\u{2193} scroll", start + 1, lines.len())
        } else {
            status
        };
        let succeeded = matches!(output.status, RunStatus::Exited(0));
        let colour = if succeeded { theme.muted } else { Colour([0.95, 0.55, 0.35, 1.0]) };
        let status_rect = Rect::new(inner.x, inner.bottom() - OUTPUT_LINE_H, inner.w, OUTPUT_LINE_H);
        painter.text(&status, status_rect, Style { colour, ..status_style });
    }

    /// One app on the welcome screen's grid: its icon over its name.
    fn draw_tile(&self, painter: &mut Painter, app: &tileception_apps::App, tile: Rect, selected: bool) {
        let theme = &self.theme;
        let hover = tile.contains(Point::new(self.pointer.x, self.pointer.y));
        if selected {
            painter.shape(
                tile,
                Shape {
                    radius: theme.radius,
                    fill: theme.selected(),
                    border_width: 1.0,
                    border: theme.accent.alpha(0.35),
                    ..Default::default()
                },
            );
        } else if hover {
            painter.fill(tile, theme.surface_raised, theme.radius);
        }
        let icon = Rect::new(tile.x + (tile.w - 48.0) / 2.0, tile.y + 12.0, 48.0, 48.0);
        let image = self.launcher.app_icon(&app.desktop_id, 48);
        if let IconState::Ready(image) = &image {
            painter.image(image, (icon.x, icon.y));
        } else if image.is_missing() {
            painter.shape(
                icon,
                Shape { radius: theme.radius * 1.5, fill: (theme.accent, theme.accent_end), ..Default::default() },
            );
            let initial: String = app.name.chars().take(1).collect::<String>().to_uppercase();
            painter.text(
                &initial,
                icon,
                Style::new(theme.font_size * 1.6, theme.on_accent).bold().align(Align::Centre),
            );
        }
        let name = Rect::new(tile.x + 6.0, icon.bottom() + 6.0, tile.w - 12.0, 40.0);
        let style = Style::new(theme.font_size * 0.92, if selected { theme.text } else { theme.text.alpha(0.88) })
            .align(Align::Centre)
            .lines(2);
        painter.text(&app.name, name, if selected { style.bold() } else { style });
    }
}

/// How well `query` matches `text` (both lower case): 0 exactly, 1 at the
/// start, 2 at the start of a word, 3 anywhere.
fn quality(query: &str, text: &str) -> Option<u8> {
    if text == query {
        Some(0)
    } else if text.starts_with(query) {
        Some(1)
    } else if text.split(|character: char| !character.is_alphanumeric()).any(|word| word.starts_with(query)) {
        Some(2)
    } else if text.contains(query) {
        Some(3)
    } else {
        None
    }
}

/// "Super+O", "Ctrl+Alt+Delete", "Print".
pub(crate) fn combo_label(mods: crate::config::Mods, key: u32) -> String {
    let mut parts = Vec::new();
    for (held, name) in [(mods.logo, "Super"), (mods.ctrl, "Ctrl"), (mods.alt, "Alt"), (mods.shift, "Shift")] {
        if held {
            parts.push(name.to_string());
        }
    }
    if crate::config::modifier_of(key).is_none() && key != crate::config::TAP {
        parts.push(key_label(key));
    }
    parts.join("+")
}

fn key_label(key: u32) -> String {
    use crate::config::{WHEEL_DOWN, WHEEL_LEFT, WHEEL_RIGHT, WHEEL_UP};
    match key {
        WHEEL_UP => return "Wheel up".into(),
        WHEEL_DOWN => return "Wheel down".into(),
        WHEEL_LEFT => return "Wheel left".into(),
        WHEEL_RIGHT => return "Wheel right".into(),
        _ => {}
    }
    let name = xkb::keysym_get_name(xkb::Keysym::from(key));
    match name.as_str() {
        "equal" => "=".into(),
        "minus" => "-".into(),
        "plus" => "+".into(),
        "slash" => "/".into(),
        "backslash" => "\\".into(),
        "bracketleft" => "[".into(),
        "bracketright" => "]".into(),
        "comma" => ",".into(),
        "period" => ".".into(),
        "space" => "Space".into(),
        "Return" => "Enter".into(),
        "Escape" => "Esc".into(),
        "Prior" => "Page Up".into(),
        "Next" => "Page Down".into(),
        "KP_Add" => "Keypad +".into(),
        "KP_Subtract" => "Keypad -".into(),
        single if single.chars().count() == 1 => single.to_uppercase(),
        other => other.to_string(),
    }
}

/// Runs a command with its output piped back, at most `limit` bytes of it,
/// and stops it (with everything it started) after `timeout`.
fn capture(mut launch: crate::app_scope::Launch, limit: usize, timeout: Duration) -> RunOutput {
    use std::{
        io::Read,
        os::unix::process::{CommandExt, ExitStatusExt},
        process::Stdio,
        sync::{Arc, Mutex},
    };
    // A process group of its own, so a timeout can stop what it started too.
    launch.configure(|command| {
        command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).process_group(0);
    });
    let mut child = match launch.spawn() {
        Ok(child) => child,
        Err(error) => {
            return RunOutput { text: String::new(), status: RunStatus::Failed(error.to_string()), truncated: false };
        }
    };
    let buffer = Arc::new(Mutex::new((Vec::new(), false)));
    let pipes: Vec<Box<dyn Read + Send>> = [
        child.stdout.take().map(|stream| Box::new(stream) as Box<dyn Read + Send>),
        child.stderr.take().map(|stream| Box::new(stream) as Box<dyn Read + Send>),
    ]
    .into_iter()
    .flatten()
    .collect();
    let readers: Vec<_> = pipes
        .into_iter()
        .map(|mut pipe| {
            let buffer = buffer.clone();
            // Past the limit the rest is read and dropped, so the command never
            // blocks on a full pipe.
            std::thread::spawn(move || {
                let mut chunk = [0u8; 4096];
                while let Ok(count) = pipe.read(&mut chunk) {
                    if count == 0 {
                        break;
                    }
                    let Ok(mut buffer) = buffer.lock() else { break };
                    let room = limit.saturating_sub(buffer.0.len());
                    buffer.0.extend_from_slice(&chunk[..count.min(room)]);
                    buffer.1 |= count > room;
                }
            })
        })
        .collect();
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() >= deadline => {
                kill_group(child.id());
                let _ = child.wait();
                break None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(_) => break None,
        }
    };
    // A moment for the last output; something left running in the background
    // may keep the pipes open, and is not waited for.
    let settle = Instant::now() + Duration::from_millis(200);
    for reader in &readers {
        while !reader.is_finished() && Instant::now() < settle {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    let (bytes, truncated) = buffer.lock().map(|shared| (shared.0.clone(), shared.1)).unwrap_or_default();
    let status = match status {
        None => RunStatus::TimedOut,
        Some(status) => match (status.code(), status.signal()) {
            (Some(code), _) => RunStatus::Exited(code),
            (None, Some(signal)) => RunStatus::Signal(signal),
            (None, None) => RunStatus::Exited(-1),
        },
    };
    RunOutput { text: clean_output(&String::from_utf8_lossy(&bytes)), status, truncated }
}

#[allow(unsafe_code, reason = "stopping a process group needs libc's kill")]
fn kill_group(pid: u32) {
    let Ok(pid) = libc::pid_t::try_from(pid) else { return };
    // SAFETY: kill only sends a signal; a negative pid names the process group
    // the command was started in, which holds nothing but it and its children.
    unsafe {
        libc::kill(-pid, libc::SIGKILL);
    }
}

/// Output as plain lines: colour codes and carriage returns removed, tabs as spaces.
fn clean_output(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(character) = chars.next() {
        match character {
            '\u{1b}' => {
                // CSI sequences such as ESC [ 1 ; 31 m end in a letter.
                if chars.peek() == Some(&'[') {
                    chars.next();
                    for character in chars.by_ref() {
                        if character.is_ascii_alphabetic() {
                            break;
                        }
                    }
                }
            }
            '\r' => {}
            '\t' => out.push_str("    "),
            character if character.is_control() && character != '\n' => {}
            character => out.push(character),
        }
    }
    out
}

/// The user's own copy of an app's desktop entry, made from the system one
/// unless it is there already.
fn own_copy(app: &tileception_apps::App) -> Result<PathBuf, String> {
    let dir = tileception_apps::user_applications_dir().ok_or("no home folder to copy it to")?;
    let copy = dir.join(&app.desktop_id);
    if !copy.exists() {
        std::fs::create_dir_all(&dir).map_err(|error| format!("{}: {error}", dir.display()))?;
        std::fs::copy(&app.source, &copy).map_err(|error| format!("{}: {error}", copy.display()))?;
    }
    Ok(copy)
}

/// Where a desktop entry comes from, in words.
fn entry_origin(path: &std::path::Path) -> &'static str {
    let text = path.to_string_lossy();
    if tileception_apps::user_applications_dir().is_some_and(|dir| path.starts_with(dir)) {
        "Your own entry"
    } else if text.contains("/flatpak/") {
        "Flatpak"
    } else if text.contains("/snapd/") || text.starts_with("/snap/") {
        "Snap"
    } else {
        "System entry"
    }
}

/// Seconds since the epoch.
fn unix_now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_secs() as i64)
}

/// A path with `~` for home.
fn tilde(path: &std::path::Path, home: &std::path::Path) -> String {
    match path.strip_prefix(home) {
        Ok(rest) if !home.as_os_str().is_empty() && rest.as_os_str().is_empty() => "~".to_string(),
        Ok(rest) if !home.as_os_str().is_empty() => format!("~/{}", rest.display()),
        _ => path.display().to_string(),
    }
}

/// See [`Launcher::question`].
fn question_in(typed: &str) -> Option<String> {
    let typed = typed.trim();
    if let Some(rest) = typed.strip_prefix('?') {
        return Some(rest.trim().to_string()).filter(|question| !question.is_empty());
    }
    (typed.ends_with('?') || typed.split_whitespace().count() >= 3).then(|| typed.to_string())
}

/// The part of `name` still to come after `typed`, when `name` starts with it.
fn completion<'a>(typed: &str, name: &'a str) -> Option<&'a str> {
    if typed.is_empty() {
        return None;
    }
    let mut rest = name.char_indices();
    for typed in typed.chars() {
        let (_, character) = rest.next()?;
        if !character.to_lowercase().eq(typed.to_lowercase()) {
            return None;
        }
    }
    let offset = rest.next().map(|(index, _)| index)?;
    Some(&name[offset..])
}

/// A short description under the name: the generic name, or else the comment.
fn subtitle(app: &tileception_apps::App) -> Option<&str> {
    app.generic_name
        .as_deref()
        .filter(|generic| !generic.is_empty() && !generic.eq_ignore_ascii_case(&app.name))
        .or(app.comment.as_deref())
        .filter(|text| !text.is_empty())
}

/// The largest image `copy-image` takes.
const MAX_IMAGE: u64 = 64 * 1024 * 1024;
/// How long `copy-image` waits for the file to be read.
const IMAGE_WAIT: Duration = Duration::from_secs(30);

/// The most images `copy-image` has under way at a time: being read, stalled
/// ones included, or read and waiting for the event loop.
const MAX_IMAGE_READS: usize = 4;

/// An image read for `copy-image`.
struct ImageRead {
    /// The command to answer, if one waits.
    request: Option<u64>,
    /// Its place among the copies.
    copy: u64,
    png: Result<std::sync::Arc<[u8]>, String>,
    /// Kept until the image is taken off the queue, which holds it in memory.
    slot: ReadSlot,
}

/// A PNG file of at most [`MAX_IMAGE`], as it is.
fn read_png(path: &std::path::Path) -> Result<std::sync::Arc<[u8]>, String> {
    use std::io::Read;
    let mut png = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(MAX_IMAGE + 1).read_to_end(&mut png))
        .map_err(|err| format!("{}: {err}", path.display()))?;
    if png.len() as u64 > MAX_IMAGE || !png.starts_with(b"\x89PNG") {
        return Err(format!("{} is not a PNG of at most 64 MB", path.display()));
    }
    Ok(png.into())
}

/// Fifteen cells of the dashboard's grid, so the items around the welcome
/// screen's panel line up with its sides.
pub(crate) const PANEL_W: f64 = 648.0;
const PAD: f64 = 10.0;
const FIELD_H: f64 = 52.0;
const CAPTION_H: f64 = 32.0;
const ROW_H: f64 = 54.0;
const FOOTER_H: f64 = 44.0;
/// The bundled plugin that plain sentences about timers go to.
/// Between the cards under the launcher.
const CARD_GAP: f64 = 8.0;
/// Rows of results at most, besides "Ask the Wizard".
const MAX_ROWS: usize = 8;
/// Tiles per row on the welcome screen.
const HOME_COLUMNS: usize = 4;
const TILE_H: f64 = 114.0;
/// How long the welcome screen waits for a launched app's window.
const HOME_QUIET: Duration = Duration::from_secs(10);
/// The search text is a little larger than the rest of the interface.
const SEARCH_SCALE: f32 = 1.2;
/// How long a row says "Copied".
const COPIED_FOR: Duration = Duration::from_millis(1600);
/// A `>` command's output: how much is kept, and how long it may run.
const RUN_LIMIT: usize = 64 * 1024;
const RUN_TIMEOUT: Duration = Duration::from_secs(10);
/// Lines of output shown, the last one being the status.
const OUTPUT_LINES: usize = 12;
const OUTPUT_LINE_H: f64 = 19.0;
const OUTPUT_PAD: f64 = 10.0;

struct LauncherLayout {
    panel: Rect,
    /// What is playing, under the launcher.
    media: Option<crate::controls::MediaCard>,
    /// The plugins' cards under that: whose, the card and where it goes.
    cards: Vec<(String, crate::panel::block::Card, crate::panel::CardLayout)>,
    field: Rect,
    /// Where the typed text goes inside the field.
    text: Rect,
    caption: Rect,
    rows: Vec<Rect>,
    /// Index of the first visible result; keys and wheel keep selection in view.
    first: usize,
    /// A `>` command's output, under its row.
    output: Option<Rect>,
    /// A plugin's prompt, instead of the rows.
    prompt: Option<Rect>,
    footer: Rect,
    /// The dashboard beside the welcome screen.
    dashboard: Vec<crate::dashboard::Slot>,
    /// Its "+" button and, while open, the list of what can be added.
    adding: Option<crate::dashboard::Adding>,
}

impl LauncherLayout {
    /// Whether the point is on the panel or on a card under it.
    fn covers(&self, point: Point) -> bool {
        self.panel.contains(point)
            || self.media.as_ref().is_some_and(|card| card.rect.contains(point))
            || self.cards.iter().any(|(_, _, laid)| laid.rect.contains(point))
            || self.dashboard.iter().any(|slot| {
                slot.rect.contains(point)
                    || crate::dashboard::remove_button(slot.rect).contains(point)
                    || crate::dashboard::resize_button(slot.rect).contains(point)
            })
            || self.adding.as_ref().is_some_and(|adding| adding.covers(point))
    }
}

/// The welcome screen panel's top edge, unless it is too tall for it.
fn home_top(screen: Rect) -> f64 {
    (screen.y + screen.h * 0.30).max(screen.y + 180.0)
}

/// Where the welcome screen's clock begins above a panel at `panel_top`;
/// None when there is no room for it.
fn clock_top(panel_top: f64, screen_top: f64) -> Option<f64> {
    let space = panel_top - screen_top - 48.0;
    (space >= 100.0).then(|| panel_top - 156.0 * (space / 156.0).min(1.0))
}

fn launcher_settings_button(footer: Rect) -> Rect {
    Rect::new(footer.right() - 44., footer.y + (footer.h - 32.) / 2., 32., 32.)
}

fn usage_path() -> PathBuf {
    let root = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/state"));
    root.join("tileception/launcher-usage.toml")
}

/// What a plugin action does, for its row in the list of a result's actions.
fn plugin_action_detail(kind: &crate::plugins::ActionKind) -> String {
    use crate::plugins::ActionKind;
    match kind {
        ActionKind::Copy { sensitive: true, .. } => "Copies secretly (hidden from clipboard managers)".into(),
        ActionKind::Copy { text, .. } => format!("Copies \"{text}\""),
        ActionKind::Open { target } => format!("Opens {target}"),
        ActionKind::Run { command, args } if args.is_empty() => format!("Runs {command}"),
        ActionKind::Run { command, args } => format!("Runs {command} {}", args.join(" ")),
        ActionKind::Tool { .. } => "Runs in the plugin".into(),
        ActionKind::Terminal { directory } => format!("Opens a terminal in {directory}"),
        ActionKind::Settings { page } => format!("Opens {page} in Settings"),
        ActionKind::Prompt { prompt } => prompt.title.clone(),
    }
}

fn plugin_action_glyph(kind: &crate::plugins::ActionKind) -> &'static str {
    use crate::plugins::ActionKind;
    match kind {
        ActionKind::Copy { .. } => glyph::COPY,
        ActionKind::Open { .. } => glyph::GLOBE,
        ActionKind::Run { .. } | ActionKind::Terminal { .. } => glyph::TERMINAL,
        ActionKind::Tool { .. } => glyph::PLUG,
        ActionKind::Settings { .. } => glyph::SETTINGS,
        ActionKind::Prompt { .. } => glyph::LOCK,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test setup and assertions should fail immediately on unexpected errors")]
mod tests {
    use super::{Clip, RunStatus, capture, clean_output, combo_label, completion, quality, question_in, read_png};
    use std::time::{Duration, Instant};

    #[test]
    fn saved_contents_paste_as_they_were_offered() {
        let saved = Clip::Saved(
            vec![("text/html".to_string(), b"<b>hi</b>".to_vec()), ("text/plain".to_string(), b"hi".to_vec())].into(),
        );
        assert_eq!(saved.bytes("text/html"), Some(&b"<b>hi</b>"[..]));
        assert_eq!(saved.bytes("image/png"), None);
        assert_eq!(saved.text(), Some("hi"));
        assert!(matches!(saved.pasted(true), Some(Clip::Text(text)) if text == "hi"));
        let picture = Clip::Saved(vec![("image/png".to_string(), b"png".to_vec())].into());
        assert!(matches!(picture.pasted(true), Some(Clip::Png(png)) if &png[..] == b"png"));
        assert!(picture.pasted(false).is_none());
    }

    #[test]
    fn questions_go_to_the_doctor() {
        assert_eq!(question_in("? make gaps smaller"), Some("make gaps smaller".into()));
        assert_eq!(question_in("?"), None);
        assert_eq!(question_in("why is it dark?"), Some("why is it dark?".into()));
        assert_eq!(question_in("use ghostty please"), Some("use ghostty please".into()));
        assert_eq!(question_in("viv"), None);
        assert_eq!(question_in("text editor"), None);
    }

    #[test]
    fn completes_names_that_start_with_the_query() {
        assert_eq!(completion("viv", "Vivaldi"), Some("aldi"));
        assert_eq!(completion("VIV", "Vivaldi"), Some("aldi"));
        assert_eq!(completion("ée", "Éether"), Some("ther"));
        assert_eq!(completion("ald", "Vivaldi"), None);
        assert_eq!(completion("vivaldi", "Vivaldi"), None);
        assert_eq!(completion("", "Vivaldi"), None);
    }

    #[test]
    fn match_quality() {
        assert_eq!(quality("lock", "lock screen"), Some(1));
        assert_eq!(quality("screen", "lock screen"), Some(2));
        assert_eq!(quality("cree", "lock screen"), Some(3));
        assert_eq!(quality("overview", "overview"), Some(0));
        assert_eq!(quality("xyz", "overview"), None);
    }

    #[test]
    fn shortcut_labels() {
        let logo = crate::config::Mods { logo: true, ..Default::default() };
        let shift = crate::config::Mods { logo: true, shift: true, ..Default::default() };
        assert_eq!(combo_label(logo, u32::from('o')), "Super+O");
        assert_eq!(combo_label(logo, 0x3d), "Super+=");
        assert_eq!(combo_label(shift, 0xff51), "Super+Shift+Left");
        assert_eq!(combo_label(Default::default(), 0xff61), "Print");
        assert_eq!(combo_label(logo, 0xffeb), "Super");
    }

    #[test]
    fn captured_commands() {
        let run = |line: &str, limit: usize, timeout: Duration| {
            let mut command = std::process::Command::new("sh");
            command.args(["-c", line]);
            capture(crate::app_scope::Launch::direct(command), limit, timeout)
        };
        let out = run("echo out; echo err >&2; exit 3", 1024, Duration::from_secs(5));
        assert!(matches!(out.status, RunStatus::Exited(3)), "{:?}", out.status);
        assert!(out.text.contains("out\n") && out.text.contains("err\n"), "{:?}", out.text);
        let big = run("head -c 100000 /dev/zero | tr '\\0' x", 1000, Duration::from_secs(5));
        assert_eq!((big.text.len(), big.truncated), (1000, true));
        let started = Instant::now();
        let slow = run("sleep 30 & sleep 30", 1024, Duration::from_millis(300));
        assert!(matches!(slow.status, RunStatus::TimedOut));
        assert!(started.elapsed() < Duration::from_secs(5), "the whole group was stopped");
    }

    #[test]
    fn output_is_plain_text() {
        assert_eq!(clean_output("\u{1b}[1;31mred\u{1b}[0m\r\n\tx"), "red\n    x");
    }

    #[test]
    fn reads_only_png_files() {
        let path = std::env::temp_dir().join(format!("tileception-read-png-{}", std::process::id()));
        assert!(read_png(&path).unwrap_err().contains("No such file"));
        std::fs::write(&path, b"GIF89a").unwrap();
        assert!(read_png(&path).unwrap_err().ends_with("is not a PNG of at most 64 MB"));
        std::fs::write(&path, b"\x89PNG\r\n\x1a\nrest").unwrap();
        assert_eq!(&read_png(&path).unwrap()[..], b"\x89PNG\r\n\x1a\nrest");
        // One byte too many, without writing them.
        std::fs::File::options().write(true).open(&path).unwrap().set_len(super::MAX_IMAGE + 1).unwrap();
        assert!(read_png(&path).is_err());
        std::fs::remove_file(&path).unwrap();
    }
}
