//! Save topology and match reopened windows by app id and occurrence, without launching apps.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex},
    thread::{self, JoinHandle},
    time::Duration,
};

use serde::{Deserialize, Serialize};
use smithay::reexports::calloop::{
    RegistrationToken,
    timer::{TimeoutAction, Timer},
};
use tileception_core::{Placement, WindowId, world::LayoutSnapshot};

use crate::Tileception;

/// Coalesce rapid layout changes before serializing and writing on the worker thread.
const SAVE_DELAY: Duration = Duration::from_millis(250);

#[derive(Serialize, Deserialize)]
struct WindowRecord {
    #[serde(rename = "id")]
    window_id: WindowId,
    app: String,
}

#[derive(Serialize, Deserialize)]
struct SessionLayout {
    version: u32,
    layout: LayoutSnapshot,
    windows: Vec<WindowRecord>,
}

struct WriterState<T> {
    pending: Option<(PathBuf, T)>,
    closed: bool,
}

/// Writes the latest submitted value to the file on a dedicated thread.
pub(crate) struct Writer<T: Serialize + Send + 'static> {
    shared: Arc<(Mutex<WriterState<T>>, Condvar)>,
    thread: Option<JoinHandle<()>>,
}

impl<T: Serialize + Send + 'static> Writer<T> {
    pub(crate) fn start() -> std::io::Result<Self> {
        let shared = Arc::new((Mutex::new(WriterState { pending: None, closed: false }), Condvar::new()));
        let worker = shared.clone();
        let thread = thread::Builder::new().name("tileception-layout-writer".into()).spawn(move || {
            loop {
                let next = {
                    let mut guard = worker.0.lock().expect("layout writer mutex");
                    while guard.pending.is_none() && !guard.closed {
                        guard = worker.1.wait(guard).expect("layout writer mutex");
                    }
                    match guard.pending.take() {
                        Some(item) => item,
                        None => break,
                    }
                };
                if let Err(error) = write_layout(&next.0, &next.1) {
                    tracing::warn!("could not save layout: {error}");
                }
            }
        })?;
        Ok(Self { shared, thread: Some(thread) })
    }

    pub(crate) fn send(&self, path: PathBuf, snapshot: T) {
        let mut guard = self.shared.0.lock().expect("layout writer mutex");
        guard.pending = Some((path, snapshot));
        self.shared.1.notify_one();
    }

    fn finish(&mut self) {
        if let Some(thread) = self.thread.take() {
            {
                let mut guard = self.shared.0.lock().expect("layout writer mutex");
                guard.closed = true;
                self.shared.1.notify_one();
            }
            let _ = thread.join();
        }
    }
}

impl<T: Serialize + Send + 'static> Drop for Writer<T> {
    fn drop(&mut self) {
        self.finish();
    }
}

#[derive(Default)]
pub struct Persistence {
    saved: Option<SessionLayout>,
    matched: HashMap<WindowId, WindowId>,
    pending: Option<(PathBuf, SessionLayout)>,
    timer: Option<RegistrationToken>,
    writer: Option<Writer<SessionLayout>>,
}

impl Persistence {
    pub fn load() -> Self {
        let saved = std::fs::read_to_string(layout_path())
            .ok()
            .filter(|text| text.len() <= 1024 * 1024)
            .and_then(|text| toml::from_str::<SessionLayout>(&text).ok())
            .filter(|layout| layout.version == 1);
        Self { saved, matched: HashMap::new(), pending: None, timer: None, writer: None }
    }
}

impl Tileception {
    pub fn restore_window_layout(&mut self, window: WindowId) {
        // A resumed session places its windows itself.
        if self.is_reopening()
            || !self.config.file.general.restore_layout
            || self.all_outputs().len() > 1
            || self.has_split()
        {
            return;
        }
        self.persistence.matched.retain(|_, live| self.windows.contains_key(live));
        let Some(saved) = &self.persistence.saved else {
            self.persist_layout();
            return;
        };
        let app = self.windows.get(&window).map(crate::state::app_id).unwrap_or_default();
        if !app.is_empty()
            && let Some(record) = saved
                .windows
                .iter()
                .find(|record| record.app == app && !self.persistence.matched.contains_key(&record.window_id))
        {
            self.persistence.matched.insert(record.window_id, window);
        }
        let complete = self.persistence.matched.len() >= saved.windows.len();
        let layout = saved.layout.clone();
        let matched = self.persistence.matched.clone();
        let now = self.now();
        if !self.lay_out_saved(&layout, &matched, now) {
            tracing::warn!("saved layout is invalid; keeping the current layout");
            self.persistence.saved = None;
            return;
        }
        self.world.focus_window(window, now);
        if complete {
            self.persist_layout();
        }
    }

    /// Applies `layout` to the context area, using `matched` to map saved windows to open windows.
    /// Places other open windows alongside them. Returns false and leaves the area unchanged if the
    /// layout is invalid.
    pub(crate) fn lay_out_saved(
        &mut self,
        layout: &LayoutSnapshot,
        matched: &HashMap<WindowId, WindowId>,
        now: f64,
    ) -> bool {
        let extras: Vec<_> = self
            .world
            .tree()
            .windows_in(self.world.tree().root())
            .into_iter()
            .filter(|live| !matched.values().any(|matched| matched == live))
            .map(|live| (live, self.world.float_rect(live)))
            .collect();
        if !self.world.restore_layout(layout, matched, now) {
            return false;
        }
        for (extra, float) in extras {
            self.world.add_window(extra, if float.is_some() { Placement::Float } else { Placement::Dock }, now);
            if let Some(rect) = float {
                self.world.set_float_rect(extra, rect);
            }
        }
        true
    }

    /// Clears pending layout restore so another restore path can place the windows.
    pub(crate) fn forget_saved_layout(&mut self) {
        self.persistence.saved = None;
        self.persistence.matched.clear();
    }

    /// Checks whether this instance saves windows across sessions. Desktop instances save them.
    /// Nested and headless instances leave the files alone by default.
    pub(crate) fn keeps_session(&self) -> bool {
        !self.nested && (self.headless.is_none() || std::env::var_os("TILECEPTION_PERSIST_HEADLESS").is_some())
    }

    pub fn persist_layout(&mut self) {
        if !self.config.file.general.restore_layout || self.all_outputs().len() > 1 || self.has_split() {
            return;
        }
        // Empty desktops and application teardown at logout must not erase the layout.
        if !self.keeps_session() {
            return;
        }
        let mut ids = self.world.tree().windows_in(self.world.tree().root());
        // Settings, Updates and the doctor are Tileception's own and open fresh each time.
        ids.retain(|window| {
            !self.is_settings_window(*window) && !self.is_updates_window(*window) && !self.is_doctor_window(*window)
        });
        ids.sort();
        if ids.is_empty() {
            return;
        }
        let windows = ids
            .into_iter()
            .map(|window| WindowRecord {
                window_id: window,
                app: self.windows.get(&window).map(crate::state::app_id).unwrap_or_default(),
            })
            .collect();
        let snapshot = SessionLayout { version: 1, layout: self.world.snapshot(), windows };
        self.persistence.saved = None;
        self.persistence.matched.clear();
        self.persistence.pending = Some((layout_path(), snapshot));
        if self.persistence.timer.is_none() {
            match self.loop_handle.insert_source(Timer::from_duration(SAVE_DELAY), |_, _, state| {
                state.persistence.timer = None;
                state.dispatch_layout_write();
                TimeoutAction::Drop
            }) {
                Ok(token) => self.persistence.timer = Some(token),
                Err(error) => {
                    tracing::warn!("could not schedule layout save: {error}");
                    self.dispatch_layout_write();
                }
            }
        }
    }

    fn dispatch_layout_write(&mut self) {
        let Some((path, snapshot)) = self.persistence.pending.take() else { return };
        if self.persistence.writer.is_none() {
            match Writer::start() {
                Ok(writer) => self.persistence.writer = Some(writer),
                Err(error) => {
                    tracing::warn!("could not start layout writer: {error}");
                    if let Err(write_error) = write_layout(&path, &snapshot) {
                        tracing::warn!("could not save layout: {write_error}");
                    }
                    return;
                }
            }
        }
        if let Some(writer) = &self.persistence.writer {
            writer.send(path, snapshot);
        }
    }

    /// Writes any debounced layout snapshot synchronously and waits for the
    /// background writer to finish before exit or restart.
    pub fn flush_layout(&mut self) {
        if let Some(token) = self.persistence.timer.take() {
            self.loop_handle.remove(token);
        }
        if let Some((path, snapshot)) = self.persistence.pending.take() {
            if let Some(writer) = &self.persistence.writer {
                writer.send(path, snapshot);
            } else if let Err(error) = write_layout(&path, &snapshot) {
                tracing::warn!("could not save layout: {error}");
            }
        }
        if let Some(mut writer) = self.persistence.writer.take() {
            writer.finish();
        }
    }
}

fn write_layout(path: &Path, snapshot: &impl Serialize) -> std::io::Result<()> {
    let data = toml::to_string(snapshot).map_err(std::io::Error::other)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let temporary = path.with_extension("toml.tmp");
    std::fs::write(&temporary, data)?;
    std::fs::rename(temporary, path)
}

fn layout_path() -> PathBuf {
    state_file("layout.toml")
}

/// Returns the path to a file in Tileception's state directory.
pub(crate) fn state_file(name: &str) -> PathBuf {
    let root = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/state"));
    root.join("tileception").join(name)
}
