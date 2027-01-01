//! When `general.resume_session` is enabled, Tileception saves open windows and their positions in
//! `session.toml`. At the next login, it prompts the user to reopen them.
//!
//! Tileception uses the launcher to reopen apps with desktop entries. Apps restore their own
//! contents. Many apps restore all their windows on launch, so Tileception launches an app again
//! only after the previous launch opened a window.
//!
//! Apps quit before Tileception during shutdown. Tileception saves the windows one last time when
//! the user selects shutdown in the power menu or when logind sends `PrepareForShutdown`. A logind
//! inhibitor (`sleep.rs`) delays shutdown until the session is on disk. Recording then stops.

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use smithay::{
    backend::renderer::gles::GlesRenderer,
    input::keyboard::keysyms,
    reexports::calloop::{
        RegistrationToken,
        timer::{TimeoutAction, Timer},
    },
};
use tileception_apps::launched_program;
use tileception_core::{Point, Rect, SavedMinimized, WindowId, world::LayoutSnapshot};
use tileception_notify::Urgency;

use crate::{
    Tileception,
    app_scope::program_name,
    game::WindowProgram,
    outputs::{AreaId, SavedSplit, ScreenKey},
    persistence::Writer,
    render::OutputElement,
    theme::Colour,
    ui::{Button, Painter, PointerTarget, Style, glyph},
};

const VERSION: u32 = 1;
/// Delay before saving window changes so nearby changes can be saved together.
const SAVE_DELAY: Duration = Duration::from_secs(2);
/// How long recording pauses after a shutdown request. Recording resumes after this delay if
/// shutdown does not go ahead, for example if another program blocks it.
const SHUTDOWN_LIMIT: Duration = Duration::from_secs(120);
/// Interval between checks for reopened windows.
const TICK: Duration = Duration::from_millis(500);
/// Maximum wait for reopened windows.
const REOPEN_LIMIT: Duration = Duration::from_secs(60);
/// Minimum wait after an app opens a window before launching it again for another window. Wait this
/// long after the last window overall before finishing, in case it is a splash screen.
const SETTLE: Duration = Duration::from_secs(3);
/// Time for an autostart app to open before Tileception launches it.
const AUTOSTART_WAIT: Duration = Duration::from_secs(10);
/// How long to wait for Xwayland before starting apps without it.
const XWAYLAND_WAIT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct SavedSession {
    version: u32,
    areas: Vec<SavedArea>,
    windows: Vec<SavedWindow>,
    /// Widths of the areas of split screens.
    #[serde(default)]
    splits: Vec<SavedSplit>,
    /// Programs with windows that no desktop entry can open again.
    #[serde(default)]
    skipped: Vec<String>,
}

/// A screen, or one area of a split screen.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct SavedArea {
    screen: ScreenKey,
    index: usize,
    /// Whether this area had input focus.
    active: bool,
    focus: Option<WindowId>,
    minimized: Vec<SavedMinimized>,
    layout: LayoutSnapshot,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct SavedWindow {
    #[serde(rename = "id")]
    window_id: WindowId,
    /// The Wayland app ID or X11 class.
    app: String,
    /// The desktop entry that starts it.
    entry: String,
}

#[derive(Default)]
enum Stage {
    /// Session resume is disabled or unavailable for this instance.
    #[default]
    Off,
    /// Waiting for the user to choose. Keep the saved session intact until then.
    Asking(SavedSession),
    Reopening(Box<Reopening>),
    Recording,
}

struct Reopening {
    saved: SavedSession,
    since: Instant,
    /// Map from saved window IDs to their reopened window IDs.
    matched: HashMap<WindowId, WindowId>,
    /// Reopened window IDs, including windows closed since reopening.
    returned: HashSet<WindowId>,
    last_window: Instant,
    /// Launch progress by desktop entry.
    apps: HashMap<String, Progress>,
}

/// Launch progress for an app.
#[derive(Default)]
struct Progress {
    /// Whether the app starts automatically with the session.
    autostarts: bool,
    starts: usize,
    /// Time of the most recent window since the last launch, if any.
    window: Option<Instant>,
}

impl Progress {
    /// Checks whether to start the app after `elapsed`, with `missing` of its `total` windows still
    /// unseen.
    fn is_due(&self, missing: usize, total: usize, elapsed: Duration, now: Instant) -> bool {
        if missing == 0 || self.starts >= total {
            return false;
        }
        match self.window {
            Some(window) => now.duration_since(window) >= SETTLE,
            None => self.starts == 0 && (!self.autostarts || elapsed >= AUTOSTART_WAIT),
        }
    }
}

#[derive(Default)]
pub struct Resume {
    stage: Stage,
    /// Whether Resume has keyboard focus. Otherwise Start fresh has focus.
    resume_focused: bool,
    /// Desktop entries and programs that start with the session.
    autostarted: HashSet<String>,
    /// Program information from each window process when its app ID cannot identify a desktop
    /// entry.
    by_process: HashMap<WindowId, WindowProgram>,
    written: Option<SavedSession>,
    timer: Option<RegistrationToken>,
    writer: Option<Writer<SavedSession>>,
    /// When the pending shutdown started, if any.
    shutdown: Option<Instant>,
}

impl SavedSession {
    fn read() -> Option<Self> {
        let text = std::fs::read_to_string(path()).ok().filter(|text| text.len() <= 1024 * 1024)?;
        toml::from_str::<Self>(&text)
            .inspect_err(|error| tracing::warn!("could not parse the saved session: {error}"))
            .ok()
            .filter(|saved| saved.version == VERSION)
    }

    /// Finds an unmatched saved window with the same desktop entry. Prefer a window of the same
    /// kind (tiled or floating). Use the desktop entry because different apps can share an app ID.
    fn find(&self, taken: &HashMap<WindowId, WindowId>, entry: &str, floating: bool) -> Option<&SavedWindow> {
        let mut waiting = self
            .windows
            .iter()
            .filter(|window| window.entry == entry)
            .filter(|window| !taken.contains_key(&window.window_id));
        let first = waiting.clone().next()?;
        waiting.find(|window| self.floats(window.window_id) == floating).or(Some(first))
    }

    fn floats(&self, window: WindowId) -> bool {
        self.areas.iter().any(|area| area.layout.floats.iter().any(|(floating, _)| *floating == window))
    }

    fn area_of(&self, window: WindowId) -> Option<&SavedArea> {
        self.areas.iter().find(|area| area.minimizes(window) || area.layout.root.contains(window))
    }
}

impl SavedArea {
    fn minimizes(&self, window: WindowId) -> bool {
        self.minimized.iter().any(|minimized| minimized.window == window)
    }

    /// Returns reopened windows assigned to this layout. Windows from disconnected screens can also
    /// be present in the area.
    fn placed(&self, matched: &HashMap<WindowId, WindowId>) -> HashMap<WindowId, WindowId> {
        let placed = matched.iter().filter(|(saved, _)| self.layout.root.contains(**saved));
        placed.map(|(saved, live)| (*saved, *live)).collect()
    }
}

/// Increments the window count for `name`.
fn count(names: &mut Vec<(String, usize)>, name: &str) {
    match names.iter_mut().find(|(known, _)| known == name) {
        Some((_, count)) => *count += 1,
        None => names.push((name.to_owned(), 1)),
    }
}

/// Formats app names and window counts in the supplied order. The prompt lists apps with the most
/// windows first.
fn list(names: &[(String, usize)]) -> String {
    const SHOWN: usize = 5;
    let mut words: Vec<String> = names
        .iter()
        .take(if names.len() > SHOWN { SHOWN - 1 } else { SHOWN })
        .map(|(name, count)| if *count > 1 { format!("{name} ({count} windows)") } else { name.clone() })
        .collect();
    if names.len() > words.len() {
        words.push(format!("{} more apps", names.len() - words.len()));
    }
    match words.split_last() {
        Some((last, [])) => last.clone(),
        Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
        None => String::new(),
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Hit {
    Fresh,
    Resume,
}

impl crate::ui::PointerAction for Hit {
    fn activate(&self, state: &mut Tileception, _rect: Rect, _point: Point) {
        match self {
            Hit::Fresh => state.start_fresh(),
            Hit::Resume => state.resume_session(),
        }
    }
}

const WIDTH: f64 = 460.0;

impl Tileception {
    /// Shows the resume prompt or starts recording the new session at startup.
    pub fn start_resume(&mut self) {
        let entries = self.pending_autostart.iter().flat_map(|entry| {
            let program = entry.app.program().map(|program| program_name(&program, &[]));
            std::iter::once(entry.app.desktop_id.clone()).chain(program)
        });
        let commands = self.config.file.general.autostart.iter().flat_map(|line| {
            let args = ["sh".into(), "-c".into(), line.clone()];
            let program = launched_program(&args).map(|program| program_name(&program, &[]));
            std::iter::once(program_name("sh", &args[1..])).chain(program)
        });
        self.resume.autostarted = entries.chain(commands).collect();
        self.apply_resume_session();
        if !matches!(self.resume.stage, Stage::Recording) {
            return;
        }
        let Some(mut saved) = SavedSession::read() else { return };
        let apps = self.launcher.apps();
        let (windows, gone) =
            std::mem::take(&mut saved.windows).into_iter().partition(|window| apps.get(&window.entry).is_some());
        saved.windows = windows;
        let gone: Vec<SavedWindow> = gone;
        saved.skipped.extend(gone.into_iter().map(|window| {
            if window.app.is_empty() { window.entry.trim_end_matches(".desktop").to_owned() } else { window.app }
        }));
        if saved.windows.is_empty() {
            return;
        }
        tracing::info!("showing the resume prompt for {} saved windows", saved.windows.len());
        self.resume.stage = Stage::Asking(saved);
        self.resume.resume_focused = true;
        self.force_keyboard_focus_sync();
        self.schedule_render();
    }

    /// Applies `general.resume_session`. Deletes saved session data when disabled.
    pub(crate) fn apply_resume_session(&mut self) {
        if !self.keeps_session() {
            return;
        }
        let wanted = self.config.file.general.resume_session;
        if wanted && matches!(self.resume.stage, Stage::Off) {
            self.resume.stage = Stage::Recording;
            self.session_changed();
        } else if !wanted {
            let asking = self.resume_asking();
            if let Some(timer) = self.resume.timer.take() {
                self.loop_handle.remove(timer);
            }
            self.resume.stage = Stage::Off;
            self.resume.written = None;
            // Wait for the pending write to finish first.
            self.resume.writer = None;
            if let Err(error) = std::fs::remove_file(path())
                && error.kind() != std::io::ErrorKind::NotFound
            {
                tracing::warn!("could not remove the saved session: {error}");
            }
            if asking {
                self.force_keyboard_focus_sync();
                self.schedule_render();
            }
        }
    }

    /// Schedules a save after a window change.
    pub(crate) fn session_changed(&mut self) {
        if matches!(self.resume.stage, Stage::Recording) && self.resume.timer.is_none() {
            self.resume_timer(SAVE_DELAY, |state| {
                state.record_session();
                TimeoutAction::Drop
            });
        }
    }

    fn resume_timer(&mut self, delay: Duration, mut run: impl FnMut(&mut Tileception) -> TimeoutAction + 'static) {
        if let Some(timer) = self.resume.timer.take() {
            self.loop_handle.remove(timer);
        }
        let inserted = self.loop_handle.insert_source(Timer::from_duration(delay), move |_, _, state| {
            let next = run(state);
            if matches!(next, TimeoutAction::Drop) {
                state.resume.timer = None;
            }
            next
        });
        match inserted {
            Ok(timer) => self.resume.timer = Some(timer),
            Err(error) => tracing::warn!("could not schedule a session save: {error}"),
        }
    }

    fn record_session(&mut self) {
        if !matches!(self.resume.stage, Stage::Recording) {
            return;
        }
        if self.session_shuts_down() {
            return;
        }
        self.resume.shutdown = None;
        // Skip saving window positions when all screens are gone.
        let Some(session) = self.session_now() else { return };
        if self.resume.written.as_ref() == Some(&session) {
            return;
        }
        if self.resume.writer.is_none() {
            match Writer::start() {
                Ok(writer) => self.resume.writer = Some(writer),
                Err(error) => return tracing::warn!("could not start the session writer: {error}"),
            }
        }
        if let Some(writer) = &self.resume.writer {
            writer.send(path(), session.clone());
        }
        self.resume.written = Some(session);
    }

    /// Captures the windows that can reopen and their positions.
    fn session_now(&mut self) -> Option<SavedSession> {
        let active = self.active_area()?;
        let mut session = SavedSession {
            version: VERSION,
            areas: Vec::new(),
            windows: Vec::new(),
            splits: self.splits(),
            skipped: Vec::new(),
        };
        for area in self.all_areas() {
            let found = self.with_area(&area, |state| {
                let mut layout = state.world.snapshot();
                layout.floats.sort_by_key(|(window, _)| *window);
                (layout, state.world.minimized_homes(), state.world.focus())
            });
            let Some((layout, minimized, focus)) = found else { continue };
            let place = SavedArea {
                screen: self.screen_key(&area.output),
                index: area.index,
                active: area == active,
                focus,
                minimized,
                layout,
            };
            let here = |window: &WindowId| place.minimizes(*window) || place.layout.root.contains(*window);
            let windows: Vec<WindowId> = self.windows.keys().copied().filter(here).collect();
            for window in windows {
                match self.reopens_as(window) {
                    Some((app, entry)) => session.windows.push(SavedWindow { window_id: window, app, entry }),
                    None => session.skipped.extend(self.cannot_reopen(window)),
                }
            }
            session.areas.push(place);
        }
        session.windows.sort_by_key(|window| window.window_id);
        session.skipped.sort();
        Some(session)
    }

    /// Returns the window's app ID and desktop entry. Look up the entry by app ID or window
    /// process. Return `None` if there is no entry or the window is not a standalone app window.
    fn reopens_as(&mut self, window: WindowId) -> Option<(String, String)> {
        if !self.is_app_window(window) {
            return None;
        }
        let opened = self.windows.get(&window)?;
        let app = crate::state::app_id(opened);
        // Cache the lookup because the window keeps the same process.
        let program = match self.resume.by_process.get(&window) {
            Some(known) => known.clone(),
            None => {
                let program = crate::game::window_program(self, opened);
                self.resume.by_process.retain(|known, _| self.windows.contains_key(known));
                self.resume.by_process.insert(window, program.clone());
                program
            }
        };
        let named = self.launcher.apps().by_window(&app, program.script.as_deref());
        let entry = named.map(|found| found.desktop_id.clone()).or(program.entry);
        Some((app, entry?))
    }

    /// Checks whether the window is local to an app, excluding dialogs, Tileception windows and
    /// remote windows.
    fn is_app_window(&self, window: WindowId) -> bool {
        !self.is_settings_window(window)
            && !self.is_updates_window(window)
            && !self.is_doctor_window(window)
            && self.parent_window(window).is_none()
            && !self.handoff.windows.is_remote(window)
    }

    /// Returns a name for an app with no desktop entry.
    fn cannot_reopen(&self, window: WindowId) -> Option<String> {
        if !self.is_app_window(window) {
            return None;
        }
        let app = crate::state::app_id(self.windows.get(&window)?);
        Some(if app.is_empty() { "An unnamed app".into() } else { app })
    }

    /// Whether a shutdown was announced and may still be under way.
    pub(crate) fn session_shuts_down(&self) -> bool {
        self.resume.shutdown.is_some_and(|since| since.elapsed() < SHUTDOWN_LIMIT)
    }

    /// Saves the session to disk synchronously before shutdown. If `fresh` is true, apps have not
    /// quit yet, so save the open windows. Otherwise keep the last saved session.
    pub(crate) fn session_shutting_down(&mut self, fresh: bool) {
        if fresh {
            self.resume.shutdown = None;
            self.record_session();
        }
        // Wait for the pending write to finish first.
        self.resume.writer = None;
        self.resume.shutdown = Some(Instant::now());
        if matches!(self.resume.stage, Stage::Recording) {
            self.resume_timer(SHUTDOWN_LIMIT, |state| {
                state.record_session();
                TimeoutAction::Drop
            });
        }
    }

    /// Resumes recording after a canceled shutdown.
    pub(crate) fn session_goes_on(&mut self) {
        if self.resume.shutdown.take().is_some() && matches!(self.resume.stage, Stage::Recording) {
            if let Some(timer) = self.resume.timer.take() {
                self.loop_handle.remove(timer);
            }
            self.session_changed();
        }
    }

    /// Saves the open windows before Tileception exits.
    pub fn flush_session(&mut self) {
        self.record_session();
        self.resume.writer = None;
    }

    pub(crate) fn resume_asking(&self) -> bool {
        matches!(self.resume.stage, Stage::Asking(_))
    }

    fn start_fresh(&mut self) {
        if !self.resume_asking() {
            return;
        }
        self.resume.stage = Stage::Recording;
        // Also forgets the old session when nothing is open yet.
        self.record_session();
        self.force_keyboard_focus_sync();
        self.schedule_render();
    }

    fn resume_session(&mut self) {
        let Stage::Asking(saved) = std::mem::take(&mut self.resume.stage) else { return };
        // `restore_layout` would arrange the same windows by its own file.
        self.forget_saved_layout();
        self.restore_splits(&saved.splits);
        let active = saved.areas.iter().find(|area| area.active).and_then(|area| self.live_area(&saved, area));
        if let Some(area) = active {
            self.activate_area(&area);
        }
        let now = Instant::now();
        let mut apps: HashMap<String, Progress> = HashMap::new();
        for window in &saved.windows {
            if apps.contains_key(&window.entry) {
                continue;
            }
            let program = self.launcher.apps().get(&window.entry).and_then(|app| app.program());
            let autostarts = self.resume.autostarted.contains(&window.entry)
                || program.is_some_and(|program| self.resume.autostarted.contains(&program_name(&program, &[])));
            apps.insert(window.entry.clone(), Progress { autostarts, ..Default::default() });
        }
        self.resume.stage = Stage::Reopening(Box::new(Reopening {
            saved,
            since: now,
            matched: HashMap::new(),
            returned: HashSet::new(),
            last_window: now,
            apps,
        }));
        self.launcher_makes_way();
        self.force_keyboard_focus_sync();
        // Include windows that opened while the prompt was visible, such as autostart windows.
        let mut open: Vec<WindowId> = self.windows.keys().copied().collect();
        open.sort();
        for window in open {
            self.place_resumed(window);
        }
        self.resume_timer(Duration::ZERO, |state| {
            if state.reopen_more() { TimeoutAction::ToDuration(TICK) } else { TimeoutAction::Drop }
        });
        self.schedule_render();
    }

    /// Starts apps that are due to launch. Returns false when all saved windows have reopened and
    /// settled or the wait expires.
    fn reopen_more(&mut self) -> bool {
        let xwayland = self.xdisplay.is_some();
        let Stage::Reopening(reopening) = &mut self.resume.stage else { return false };
        let now = Instant::now();
        let elapsed = now.duration_since(reopening.since);
        reopening.matched.retain(|_, live| self.windows.contains_key(live));
        let complete = reopening.matched.len() == reopening.saved.windows.len();
        if elapsed >= REOPEN_LIMIT || (complete && now.duration_since(reopening.last_window) >= SETTLE) {
            tracing::info!("reopened {} of {} saved windows", reopening.returned.len(), reopening.saved.windows.len());
            self.tell_not_reopened();
            self.resume.stage = Stage::Recording;
            self.record_session();
            return false;
        }
        if !xwayland && elapsed < XWAYLAND_WAIT {
            return true;
        }
        let mut due = Vec::new();
        for (entry, progress) in &mut reopening.apps {
            let windows = reopening.saved.windows.iter().filter(|window| window.entry == *entry);
            let missing = windows.clone().filter(|window| !reopening.returned.contains(&window.window_id)).count();
            if progress.is_due(missing, windows.count(), elapsed, now) {
                progress.starts += 1;
                progress.window = None;
                due.push(entry.clone());
            }
        }
        due.sort();
        for entry in due {
            tracing::info!("reopening {entry}");
            self.start_app(&entry);
        }
        true
    }

    /// Names the apps whose windows did not come back.
    fn tell_not_reopened(&mut self) {
        let Stage::Reopening(reopening) = &self.resume.stage else { return };
        let mut names = Vec::new();
        for window in &reopening.saved.windows {
            if !reopening.returned.contains(&window.window_id) {
                let app = self.launcher.apps().get(&window.entry);
                count(&mut names, app.map_or(window.app.as_str(), |app| app.name.as_str()));
            }
        }
        for name in &reopening.saved.skipped {
            count(&mut names, name);
        }
        if names.is_empty() {
            return;
        }
        names.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
        let body = format!("Reopen these apps manually: {}.", list(&names));
        self.notify_locally_with("Some windows were not reopened", &body, Urgency::Normal, vec![("OK", None)]);
    }

    pub(crate) fn is_reopening(&self) -> bool {
        matches!(self.resume.stage, Stage::Reopening(_))
    }

    /// Puts a window that just opened where it was in the last session.
    pub(crate) fn place_resumed(&mut self, window: WindowId) {
        if !self.is_reopening() {
            return;
        }
        let Some((_, entry)) = self.reopens_as(window) else { return };
        let Some(area) = self.area_for_window(window) else { return };
        let floating =
            self.with_area(&area, |state| state.world.floating_geometry(window).is_some()).unwrap_or_default();
        let Stage::Reopening(reopening) = &mut self.resume.stage else { return };
        reopening.matched.retain(|_, live| self.windows.contains_key(live));
        if reopening.matched.values().any(|live| *live == window) {
            return;
        }
        let Some(found) = reopening.saved.find(&reopening.matched, &entry, floating).cloned() else { return };
        let now = Instant::now();
        reopening.matched.insert(found.window_id, window);
        reopening.returned.insert(found.window_id);
        reopening.last_window = now;
        if let Some(progress) = reopening.apps.get_mut(&found.entry) {
            progress.window = Some(now);
        }
        let saved = reopening.saved.clone();
        let matched = reopening.matched.clone();
        let Some(place) = saved.area_of(found.window_id) else { return };
        // Leave the window where it opened if its saved screen or area is unavailable.
        let target = self.live_area(&saved, place).filter(|target| {
            if area == *target {
                return true;
            }
            self.move_window_to_area(window, target, false)
                .inspect_err(|error| tracing::warn!("could not move a reopened window to its screen: {error}"))
                .is_ok()
        });
        let minimized = place.minimizes(found.window_id);
        if minimized {
            let earlier = self.minimized_earlier(&saved, &matched, found.window_id);
            self.with_area(target.as_ref().unwrap_or(&area), |state| {
                state.minimize_window(window);
                state.world.minimized_after(window, &earlier);
            });
        }
        let Some(target) = target else { return };
        self.with_area(&target, |state| {
            if minimized {
                state.restore_homes(place, &matched);
            } else {
                state.lay_out_resumed(place, &matched, found.window_id);
            }
        });
        self.schedule_render();
    }

    /// Returns reopened windows minimized before `latest` in the saved order, regardless of launch
    /// order. Treat windows from disconnected screens as oldest because they join another screen's
    /// minimized windows.
    fn minimized_earlier(
        &self,
        saved: &SavedSession,
        matched: &HashMap<WindowId, WindowId>,
        latest: WindowId,
    ) -> Vec<WindowId> {
        let mut areas: Vec<&SavedArea> = saved.areas.iter().collect();
        areas.sort_by_key(|area| self.live_area(saved, area).is_some());
        let order = areas.into_iter().flat_map(|area| &area.minimized).map(|minimized| minimized.window);
        order.take_while(|window| *window != latest).filter_map(|window| matched.get(&window).copied()).collect()
    }

    /// Restores the layout of the reopened windows in the context area. `latest` is the saved ID of
    /// the window that just reopened.
    fn lay_out_resumed(&mut self, place: &SavedArea, matched: &HashMap<WindowId, WindowId>, latest: WindowId) {
        let Some(window) = matched.get(&latest).copied() else { return };
        let now = self.now();
        // Pass only windows assigned to this layout. `lay_out_saved` places the other windows
        // alongside them.
        let mut here = place.placed(matched);
        here.retain(|_, live| self.world.contains_window(*live) && !self.world.is_minimized(*live));
        if !self.lay_out_saved(&place.layout, &here, now) {
            return tracing::warn!("saved session layout is invalid. Leaving the windows where they opened");
        }
        let focus = place.focus.and_then(|focus| here.get(&focus)).copied().unwrap_or(window);
        self.world.focus_window(focus, now);
        self.restore_homes(place, matched);
        self.apply_layout();
    }

    /// Restores the saved positions for minimized windows alongside the windows already open.
    fn restore_homes(&mut self, place: &SavedArea, matched: &HashMap<WindowId, WindowId>) {
        for minimized in &place.minimized {
            self.world.restore_home(minimized, &place.layout.pins, matched);
        }
    }

    /// Finds the matching area on the same screen. If the saved and current sessions each have one
    /// area, use the current area.
    fn live_area(&self, saved: &SavedSession, place: &SavedArea) -> Option<AreaId> {
        let areas = self.all_areas();
        if let ([only], [_]) = (areas.as_slice(), saved.areas.as_slice()) {
            return Some(only.clone());
        }
        let screens = saved.areas.iter().map(|area| &area.screen);
        let mut distinct: Vec<&ScreenKey> = Vec::new();
        for screen in screens {
            if !distinct.contains(&screen) {
                distinct.push(screen);
            }
        }
        areas.into_iter().find(|area| {
            area.index == place.index
                && self
                    .screen_key(&area.output)
                    .find(distinct.iter().copied())
                    .is_some_and(|index| *distinct[index] == place.screen)
        })
    }

    pub(crate) fn resume_prompt_key(&mut self, sym: u32) {
        if !self.resume_asking() {
            return;
        }
        match sym {
            keysyms::KEY_Escape => self.start_fresh(),
            keysyms::KEY_Return | keysyms::KEY_KP_Enter | keysyms::KEY_space => {
                if self.resume.resume_focused {
                    self.resume_session()
                } else {
                    self.start_fresh()
                }
            }
            keysyms::KEY_Left => self.resume.resume_focused = false,
            keysyms::KEY_Right => self.resume.resume_focused = true,
            keysyms::KEY_Tab | keysyms::KEY_ISO_Left_Tab => self.resume.resume_focused ^= true,
            _ => return,
        }
        self.schedule_render();
    }

    /// Returns saved app names and window counts.
    fn resume_apps(&self) -> Vec<(String, usize)> {
        let Stage::Asking(saved) = &self.resume.stage else { return Vec::new() };
        let mut names: Vec<(String, usize)> = Vec::new();
        for window in &saved.windows {
            if let Some(app) = self.launcher.apps().get(&window.entry) {
                count(&mut names, &app.name);
            }
        }
        names.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
        names
    }

    fn resume_prompt_card(&self) -> Rect {
        let out = self.output_rect();
        let width = WIDTH.min(out.w - 32.0).max(1.0);
        let height = 176.0;
        Rect::new(out.x + (out.w - width) / 2.0, out.y + (out.h - height) / 2.0, width, height)
    }

    fn resume_prompt_controls(&self) -> [(Rect, Hit); 2] {
        let card = self.resume_prompt_card();
        let top = card.bottom() - 48.0;
        [
            (Rect::new(card.right() - 244.0, top, 112.0, 32.0), Hit::Fresh),
            (Rect::new(card.right() - 124.0, top, 108.0, 32.0), Hit::Resume),
        ]
    }

    pub(crate) fn resume_prompt_pointer_target(&self, point: Point) -> Option<PointerTarget> {
        self.resume_prompt_controls()
            .into_iter()
            .find(|(rect, _)| rect.contains(point))
            .map(|(rect, hit)| PointerTarget::button(rect, hit))
    }

    pub(crate) fn resume_prompt_elements(&self, renderer: &mut GlesRenderer) -> Vec<OutputElement> {
        if !self.resume_asking() {
            return Vec::new();
        }
        let theme = &self.theme;
        let card = self.resume_prompt_card();
        let mut painter = Painter::new(self, renderer);
        painter.fill(self.output_rect(), Colour([0.0, 0.0, 0.0, 0.5]), 0.0);
        painter.popup(card);
        let inner = Rect::new(card.x + 20.0, card.y, card.w - 40.0, card.h);
        painter.glyph(glyph::RESTART, Rect::new(inner.x, card.y + 18.0, 20.0, 24.0), 18, theme.accent);
        painter.text(
            "Resume where you left off?",
            Rect::new(inner.x + 30.0, card.y + 18.0, inner.w - 30.0, 24.0),
            Style::new(theme.font_size * 1.1, theme.text).bold(),
        );
        painter.text(
            &format!("Reopen {} and restore their positions.", list(&self.resume_apps())),
            Rect::new(inner.x, card.y + 52.0, inner.w, 64.0),
            Style::new(theme.font_size * 0.9, theme.text).lines(3),
        );
        for (rect, hit) in self.resume_prompt_controls() {
            let button = match hit {
                Hit::Fresh => Button::plain("Start fresh").focused(!self.resume.resume_focused),
                Hit::Resume => Button::primary("Resume").focused(self.resume.resume_focused),
            };
            painter.button(rect, button, rect.contains(Point::new(self.pointer.x, self.pointer.y)));
        }
        painter.finish()
    }
}

fn path() -> PathBuf {
    crate::persistence::state_file("session.toml")
}

#[cfg(test)]
mod tests {
    use tileception_core::{Axis, Side, tree::LayoutNode, world::Home};

    use super::*;

    fn window(number: u64, app: &str) -> SavedWindow {
        SavedWindow { window_id: WindowId(number), app: app.into(), entry: format!("{app}.desktop") }
    }

    /// Windows 1 and 2 tiled, 3 floating and 4 minimized.
    fn session() -> SavedSession {
        let root = LayoutNode::Split {
            axis: Axis::Horizontal,
            children: vec![
                LayoutNode::Tile { views: vec![WindowId(1), WindowId(2)], selected: 1 },
                LayoutNode::Desktop { floats: vec![WindowId(3)], shown: false },
            ],
            weights: vec![1.0, 1.0],
        };
        let layout = LayoutSnapshot {
            root,
            floats: vec![(WindowId(3), Rect::new(10.0, 20.0, 300.0, 200.0))],
            framed: vec![WindowId(1)],
            saved: Vec::new(),
            pins: Vec::new(),
        };
        let minimized = vec![SavedMinimized {
            window: WindowId(4),
            home: Home::Beside { windows: vec![WindowId(1)], side: Side::Right, share: 0.25 },
        }];
        let screen = ScreenKey { connector: "DP-1".into(), monitor: None };
        let area = SavedArea { screen, index: 0, active: true, focus: None, minimized, layout };
        let windows = vec![window(1, "foot"), window(2, "foot"), window(3, "foot"), window(4, "mpv")];
        SavedSession { version: VERSION, areas: vec![area], windows, splits: Vec::new(), skipped: vec!["thing".into()] }
    }

    #[test]
    fn a_session_survives_its_file() {
        let saved = session();
        let text = toml::to_string(&saved).expect("a session is TOML");
        assert_eq!(toml::from_str::<SavedSession>(&text).expect("the same session"), saved);
    }

    #[test]
    fn windows_take_the_place_of_their_own_kind_first() {
        let saved = session();
        let mut taken = HashMap::new();
        let mut take = |app: &str, floating: bool| {
            let found = saved.find(&taken, &format!("{app}.desktop"), floating)?.window_id;
            taken.insert(found, WindowId(100 + found.0));
            Some(found)
        };
        assert_eq!(take("foot", true), Some(WindowId(3)));
        assert_eq!(take("foot", true), Some(WindowId(1)));
        assert_eq!(take("foot", false), Some(WindowId(2)));
        assert_eq!(take("foot", false), None);
        assert_eq!(take("gimp", false), None);
        assert!(saved.find(&HashMap::new(), "mpv.desktop", false).is_some());
    }

    #[test]
    fn windows_are_told_apart_by_their_entry() {
        // Test two apps sharing an app ID, then two apps with empty IDs.
        for app in ["Tk", ""] {
            let mut saved = session();
            saved.windows = vec![window(1, "first"), window(4, "second")];
            saved.windows.iter_mut().for_each(|window| window.app = app.into());
            let find =
                |taken: &HashMap<_, _>, entry: &str| saved.find(taken, entry, false).map(|found| found.window_id);
            // The second comes back first.
            assert_eq!(find(&HashMap::new(), "second.desktop"), Some(WindowId(4)));
            let taken = HashMap::from([(WindowId(4), WindowId(10))]);
            assert_eq!(find(&taken, "second.desktop"), None);
            assert_eq!(find(&taken, "first.desktop"), Some(WindowId(1)));
            assert_eq!(find(&HashMap::new(), "other.desktop"), None);
        }
    }

    #[test]
    fn every_window_is_found_in_its_area() {
        let saved = session();
        for number in 1..=4 {
            assert!(saved.area_of(WindowId(number)).is_some(), "{number}");
        }
        assert!(saved.area_of(WindowId(5)).is_none());
    }

    #[test]
    fn a_window_of_a_screen_that_is_gone_has_no_place_in_another_layout() {
        let saved = session();
        // Window 9 reopened first from another screen. Window 4 was minimized here.
        let matched = HashMap::from([9, 1, 4].map(|number| (WindowId(number), WindowId(100 + number))));
        assert_eq!(saved.areas[0].placed(&matched), HashMap::from([(WindowId(1), WindowId(101))]));
    }

    #[test]
    fn an_app_is_started_again_only_after_its_window_came() {
        let start = Instant::now();
        let second = Duration::from_secs(1);
        let mut app = Progress::default();
        assert!(app.is_due(2, 2, Duration::ZERO, start));
        app.starts = 1;
        // Still loading.
        assert!(!app.is_due(2, 2, 30 * second, start + 30 * second));
        app.window = Some(start + second);
        // More of its windows may be on their way.
        assert!(!app.is_due(1, 2, 2 * second, start + 2 * second));
        assert!(app.is_due(1, 2, 5 * second, start + 5 * second));
        assert!(!app.is_due(0, 2, 5 * second, start + 5 * second));
        app.starts = 2;
        assert!(!app.is_due(1, 2, 20 * second, start + 20 * second));
    }

    #[test]
    fn an_app_that_starts_with_the_session_is_waited_for() {
        let now = Instant::now();
        let app = Progress { autostarts: true, ..Default::default() };
        assert!(!app.is_due(1, 1, Duration::ZERO, now));
        assert!(app.is_due(1, 1, AUTOSTART_WAIT, now));
    }

    #[test]
    fn names_are_listed() {
        let names = |count: usize| (1..=count).map(|index| (format!("App{index}"), 1)).collect::<Vec<_>>();
        assert_eq!(list(&names(1)), "App1");
        assert_eq!(list(&names(2)), "App1 and App2");
        assert_eq!(list(&names(5)), "App1, App2, App3, App4 and App5");
        assert_eq!(list(&names(7)), "App1, App2, App3, App4 and 3 more apps");
        assert_eq!(list(&[("Files".into(), 3), ("Foot".into(), 1)]), "Files (3 windows) and Foot");
    }
}
