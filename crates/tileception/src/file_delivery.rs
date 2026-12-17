//! What becomes of a file action once it is chosen: its job runs in the
//! background (`file_jobs.rs`), a notification offers to cancel a slow one,
//! and the result goes where the files were let go of.
//!
//! Let go of over a program's window, the result is dropped on that window
//! as a drag of Tileception's own, the way another machine's drag is
//! carried on here. A program that does not take files, an X11 program, or
//! a window that went away meanwhile leaves the result beside its original
//! instead, as does letting go over the desktop. Results are made in a
//! folder under the cache first, so a program that takes one reads it from
//! there; those folders are cleared a day later.

use std::{
    collections::HashMap,
    os::fd::OwnedFd,
    path::PathBuf,
    sync::Arc,
    time::{Duration, SystemTime},
};

use smithay::{
    backend::input::ButtonState,
    input::pointer::{ButtonEvent, GrabStartData, MotionEvent},
    reexports::{
        calloop::{
            channel,
            timer::{TimeoutAction, Timer},
        },
        wayland_server::{
            Resource,
            protocol::{wl_data_device_manager::DndAction, wl_surface::WlSurface},
        },
    },
    utils::{IsAlive, Logical, Point, SERIAL_COUNTER},
    wayland::selection::data_device::{SourceMetadata, start_dnd},
};
use tileception_notify::Urgency;

use crate::{
    Tileception,
    commands::Command,
    file_actions::{self, Effect, Family, Selection, Status},
    file_chooser::Pick,
    file_jobs::{self, Handle, Job, Outcome, Output, Recipe},
    launcher::Clip,
    local_receive,
    local_send::{self, Peer},
};

/// A job still running after this gets a notification with a way to stop it.
const SLOW: Duration = Duration::from_millis(700);
/// How long a program gets to say whether it takes what hovers over it.
const ANSWER: Duration = Duration::from_millis(160);
/// Staged results older than this are removed.
const KEEP: Duration = Duration::from_secs(24 * 60 * 60);
const BTN_LEFT: u32 = 0x110;
/// The most devices offered to send to.
const SEND_CHOICES: usize = 6;

/// Where files were let go of with an action chosen.
#[derive(Debug, Clone)]
pub struct Target {
    pub surface: WlSurface,
    pub location: Point<f64, Logical>,
}

#[derive(Default)]
pub struct FileJobs {
    next: u64,
    running: HashMap<u64, Running>,
    results: Option<channel::Sender<(u64, Outcome)>>,
    /// A result hovering over the window it is for.
    delivery: Option<Delivery>,
    /// What the last delivery hands to the program that took it, which
    /// reads it after the drop.
    served: Option<Vec<PathBuf>>,
    /// Searches for nearby devices that wait for one to be picked.
    sends: HashMap<u64, Asked>,
    /// Where the files were let go of whose password is being asked for.
    asked_target: Option<Target>,
    /// Files from LocalSend devices are being taken.
    receiving: Option<Receiving>,
}

/// Listening for files from LocalSend devices (`local_receive.rs`).
struct Receiving {
    receiver: local_receive::Receiver,
    folder: PathBuf,
    idle_minutes: u32,
    /// The notification that says so, with the button that stops it.
    notification: Option<u32>,
    events: smithay::reexports::calloop::RegistrationToken,
}

/// Files that wait for the device they go to.
struct Asked {
    files: Vec<PathBuf>,
    peers: Vec<Peer>,
    notification: u32,
}

struct Running {
    handle: Handle,
    /// "WebP: photo.png", for notifications.
    title: String,
    /// What to say when a job that makes no file is done.
    done: String,
    notification: Option<u32>,
    target: Option<Target>,
    /// For a send to a nearby device: the device, the files and whether a
    /// PIN went along, to ask for the PIN when the device wants one.
    send: Option<(Peer, Vec<PathBuf>, bool)>,
}

struct Delivery {
    title: String,
    outputs: Vec<Output>,
    target: Target,
    /// Where the pointer really was when the result was put over the window.
    pointer_at: Point<f64, Logical>,
    attempts: u8,
    refused: bool,
}

fn subject(paths: &[PathBuf]) -> String {
    match paths {
        [one] => one.file_name().map_or_else(|| one.display().to_string(), |name| name.to_string_lossy().into_owned()),
        several => format!("{} items", several.len()),
    }
}

/// A path from the config file, with `~` for the home folder.
fn home_path(text: &str) -> PathBuf {
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    match text.strip_prefix('~') {
        Some("") => home,
        Some(rest) if rest.starts_with('/') => home.join(rest.trim_start_matches('/')),
        _ => PathBuf::from(text),
    }
}

/// The folder downloads go to: the one the desktop's settings name, or
/// `Downloads` in the home folder.
fn downloads_folder() -> PathBuf {
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    let settings = std::env::var_os("XDG_CONFIG_HOME").map_or_else(|| home.join(".config"), PathBuf::from);
    let listed = std::fs::read_to_string(settings.join("user-dirs.dirs")).unwrap_or_default();
    downloads_in(&listed, &home)
}

/// The downloads folder a `user-dirs.dirs` file names.
fn downloads_in(listed: &str, home: &std::path::Path) -> PathBuf {
    let named = listed.lines().find_map(|line| line.trim().strip_prefix("XDG_DOWNLOAD_DIR="));
    let named = named.map(|value| value.trim().trim_matches('"'));
    match named.map(|value| (value.strip_prefix("$HOME"), value)) {
        Some((Some(rest), _)) if !rest.trim_matches('/').is_empty() => home.join(rest.trim_start_matches('/')),
        Some((None, value)) if value.starts_with('/') => PathBuf::from(value),
        _ => home.join("Downloads"),
    }
}

fn stage_root() -> PathBuf {
    crate::shot::cache_dir().join("file-actions")
}

/// Removes staged results nothing can still be reading.
fn prune_stages() {
    let spawned = std::thread::Builder::new().name("tileception-file-prune".into()).spawn(|| {
        let Ok(entries) = std::fs::read_dir(stage_root()) else { return };
        for entry in entries.flatten() {
            let old = entry
                .metadata()
                .and_then(|metadata| metadata.modified())
                .ok()
                .and_then(|modified| SystemTime::now().duration_since(modified).ok())
                .is_some_and(|age| age > KEEP);
            if old {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
    });
    if let Err(error) = spawned {
        tracing::warn!("file actions: cannot clear old results: {error}");
    }
}

impl Tileception {
    /// Carries out what a chosen action means. `target` is where the files
    /// were let go of, when that was over a program's window.
    pub(crate) fn carry_out_file_action(&mut self, effect: Effect, label: &str, target: Option<Target>) {
        match effect {
            Effect::CopyText(text) => self.copy_text(text),
            Effect::CopyFiles(files) => self.copy_files(&files),
            Effect::OpenTerminal(folder) => {
                if self.terminal.trim().is_empty() {
                    self.notify_locally("No terminal to open", "Set general.terminal in the config.", Urgency::Normal);
                } else {
                    self.open_terminal_in(&folder.to_string_lossy());
                }
            }
            Effect::Reveal { uris, folder } => {
                // The file manager interface selects the files; without a
                // file manager that offers it, just open their folder.
                let script = "dbus-send --session --print-reply --dest=org.freedesktop.FileManager1 \
                    /org/freedesktop/FileManager1 org.freedesktop.FileManager1.ShowItems \
                    \"array:string:$1\" string: >/dev/null 2>&1 || exec xdg-open \"$2\"";
                let args = ["-c", script, "sh", &uris.join(","), &folder.to_string_lossy()];
                self.spawn("sh", &args.map(String::from));
            }
            Effect::MoveTo { files, from } => {
                let label = label.to_string();
                self.choose_file("Move to", Pick::Folder, from, move |state, chosen| match chosen {
                    Ok(Some(folder)) => {
                        let job = Job {
                            recipe: Recipe::MoveTo(folder),
                            naming: file_jobs::Naming::Says(""),
                            inputs: files,
                            label,
                        };
                        state.start_file_job(job, None);
                    }
                    Ok(None) => {}
                    Err(error) => state.notify_locally("Could not ask where to move to", &error, Urgency::Normal),
                });
            }
            Effect::Run(job) => {
                self.start_file_job(job, target);
            }
            Effect::Edit { file, editing } => self.edit_picture(file, editing, target),
            Effect::AskPassword { files, protect, label } => {
                let title = format!("{label}: {}", subject(&files));
                let message = if protect {
                    "The copy will ask for this password when it is opened. The original stays as it is."
                } else {
                    "A copy without a password is made with it. The original stays as it is."
                };
                self.file_jobs.asked_target = target;
                let purpose = crate::password::Purpose::Pdf { files, protect, label };
                self.open_password_prompt(crate::password::Prompt::new(purpose, &title, message, ""));
            }
            Effect::Send { files } => self.find_send_devices(files),
            Effect::Nothing => {
                tracing::info!("file actions: {label} is not available; the drop was called off");
            }
        }
    }

    /// Looks for nearby devices that take files, then asks which one.
    fn find_send_devices(&mut self, files: Vec<PathBuf>) {
        let (sender, receiver) = channel::channel::<Vec<Peer>>();
        let mut files = Some(files);
        let registered = self.loop_handle.insert_source(receiver, move |event, _, state| {
            if let (channel::Event::Msg(peers), Some(files)) = (event, files.take()) {
                state.send_devices_found(files, peers);
            }
        });
        if let Err(error) = registered {
            return tracing::error!("file actions: cannot hear from the device search: {error}");
        }
        let started = std::thread::Builder::new().name("tileception-send-search".into()).spawn(move || {
            let _ = sender.send(local_send::discover(local_send::SEARCH));
        });
        if let Err(error) = started {
            tracing::error!("file actions: cannot search for devices: {error}");
        }
    }

    fn send_devices_found(&mut self, files: Vec<PathBuf>, mut peers: Vec<Peer>) {
        let what = subject(&files);
        if peers.is_empty() {
            let body = "Open LocalSend on the other device, on the same network, and try again.";
            self.notify_locally(&format!("No device found to send {what} to"), body, Urgency::Normal);
            return;
        }
        // As many as a notification has room for buttons.
        peers.truncate(SEND_CHOICES);
        self.file_jobs.next += 1;
        let asked = self.file_jobs.next;
        let labels: Vec<String> = peers.iter().map(Peer::label).collect();
        let buttons =
            labels.iter().enumerate().map(|(place, label)| (label.as_str(), Some(Command::FileSendTo(asked, place))));
        let body = "It asks there whether to accept them.";
        let notification =
            self.notify_locally_with(&format!("Send {what} to"), body, Urgency::Normal, buttons.collect());
        // Searches nobody answered are forgotten once newer ones wait.
        if self.file_jobs.sends.len() >= SEND_CHOICES
            && let Some(oldest) = self.file_jobs.sends.keys().min().copied()
        {
            self.file_jobs.sends.remove(&oldest);
        }
        self.file_jobs.sends.insert(asked, Asked { files, peers, notification });
    }

    /// A device was picked for the files of a search: send them.
    pub(crate) fn send_files_to(&mut self, asked: u64, device: usize) -> Result<(), String> {
        let waiting = self.file_jobs.sends.remove(&asked).ok_or_else(|| format!("no files wait for search {asked}"))?;
        self.close_local_notification(waiting.notification);
        let Some(peer) = waiting.peers.get(device).cloned() else {
            return Err(format!("search {asked} found {} device(s), counted from 0", waiting.peers.len()));
        };
        self.send_to_device(peer, waiting.files, None);
        Ok(())
    }

    fn send_to_device(&mut self, peer: Peer, files: Vec<PathBuf>, pin: Option<file_jobs::Secret>) {
        let label = format!("Send to {}", peer.alias);
        let job = Job { recipe: Recipe::Send(peer, pin), naming: file_jobs::Naming::Says(""), inputs: files, label };
        self.start_file_job(job, None);
    }

    /// The password prompt was answered with a device's PIN: send again.
    pub(crate) fn send_pin_given(&mut self, peer: Peer, files: Vec<PathBuf>, pin: &str) {
        self.send_to_device(peer, files, Some(file_jobs::Secret(pin.trim().to_string())));
    }

    /// A file Tileception made itself, such as an edited picture, goes
    /// where a job's result would: onto the window the original was let go
    /// of over, or beside the original.
    pub(crate) fn deliver_made(
        &mut self,
        title: &str,
        name: &str,
        bytes: &[u8],
        beside: &std::path::Path,
        target: Option<Target>,
        preview: Option<tileception_notify::Image>,
    ) {
        let Some(target) = target else {
            let path = file_jobs::unique_in(beside, name, &mut std::collections::HashSet::new());
            return match std::fs::write(&path, bytes) {
                Ok(()) => self.notify_saved(title, &path, preview),
                Err(error) => self.notify_locally(&format!("{title}: not saved"), &error.to_string(), Urgency::Normal),
            };
        };
        self.file_jobs.next += 1;
        let folder = stage_root().join(format!("{}-{}", std::process::id(), self.file_jobs.next)).join("0");
        let staged = folder.join(name);
        let written = std::fs::create_dir_all(&folder).and_then(|()| std::fs::write(&staged, bytes));
        match written {
            Ok(()) => {
                let outputs = vec![Output { staged, beside: beside.to_path_buf() }];
                self.deliver_results(title.to_string(), outputs, target);
            }
            // Without the staging folder there is still the original's.
            Err(_) => self.deliver_made(title, name, bytes, beside, None, preview),
        }
    }

    /// Starts taking files that devices with LocalSend send, into `folder`
    /// or the configured one; stops when already taking them.
    pub(crate) fn localsend_receive(&mut self, folder: Option<PathBuf>) -> Result<String, String> {
        if self.file_jobs.receiving.is_some() {
            self.localsend_stop();
            return Ok("stopping".into());
        }
        let config = self.config.file.localsend.clone();
        let folder = folder.or_else(|| config.folder.as_deref().map(home_path)).unwrap_or_else(downloads_folder);
        if !folder.is_absolute() {
            return Err(format!("{} is not a full path", folder.display()));
        }
        let identity = local_receive::Identity::load_or_make(&local_receive::identity_folder())?;
        let (sender, events) = channel::channel::<local_receive::Event>();
        let events = self
            .loop_handle
            .insert_source(events, |event, _, state| {
                if let channel::Event::Msg(event) = event {
                    state.localsend_event(event);
                }
            })
            .map_err(|error| format!("cannot hear from the receiver: {error}"))?;
        let idle_minutes = config.idle_minutes.max(1);
        let idle = Duration::from_secs(u64::from(idle_minutes) * 60);
        let sender = std::sync::Mutex::new(sender);
        let report = move |event| {
            if let Ok(sender) = sender.lock() {
                let _ = sender.send(event);
            }
        };
        let receiver = match local_receive::start(folder.clone(), idle, &identity, None, report) {
            Ok(receiver) => receiver,
            Err(error) => {
                self.loop_handle.remove(events);
                return Err(error);
            }
        };
        let said = format!("receiving into {}", folder.display());
        self.file_jobs.receiving = Some(Receiving { receiver, folder, idle_minutes, notification: None, events });
        Ok(said)
    }

    /// Stops taking files from LocalSend devices.
    pub(crate) fn localsend_stop(&mut self) {
        if let Some(receiving) = &self.file_jobs.receiving {
            receiving.receiver.stop();
        }
    }

    fn localsend_event(&mut self, event: local_receive::Event) {
        use local_receive::Event;
        match event {
            Event::Listening { alias, port } => {
                tracing::info!("localsend: listening as {alias} on port {port}");
                let Some(receiving) = &self.file_jobs.receiving else { return };
                let body = format!(
                    "This machine is listed as {alias} in LocalSend on other devices. What they send goes to {}. \
                     Stops after {} minutes without a transfer.",
                    receiving.folder.display(),
                    receiving.idle_minutes
                );
                let buttons = vec![("Stop", Some(Command::LocalSendStop))];
                let notification = self.notify_locally_with("Receiving from LocalSend", &body, Urgency::Low, buttons);
                if let Some(receiving) = &mut self.file_jobs.receiving {
                    receiving.notification = Some(notification);
                }
            }
            Event::Offered { from, count } => tracing::info!("localsend: {from} sends {count} file(s)"),
            Event::Received { from, files, complete } => {
                let Some(first) = files.first() else { return };
                let what = match files.len() {
                    1 => first.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default(),
                    count => format!("{count} files"),
                };
                let summary = if complete {
                    format!("{what} from {from}")
                } else {
                    format!("{what} from {from}; the rest did not arrive")
                };
                self.notify_saved(&summary, first, None);
            }
            Event::Stopped(ended) => {
                let Some(receiving) = self.file_jobs.receiving.take() else { return };
                self.loop_handle.remove(receiving.events);
                if let Some(notification) = receiving.notification {
                    self.close_local_notification(notification);
                }
                match ended {
                    Ok(()) => self.notify_locally("No longer receiving from LocalSend", "", Urgency::Low),
                    Err(error) => self.notify_locally("Receiving from LocalSend stopped", &error, Urgency::Normal),
                };
            }
        }
    }

    /// The password prompt was answered for PDFs: make the copies.
    pub(crate) fn pdf_password_given(&mut self, files: Vec<PathBuf>, protect: bool, label: String, password: &str) {
        let secret = file_jobs::Secret(password.to_string());
        let (recipe, word) =
            if protect { (Recipe::PdfProtect(secret), "protected") } else { (Recipe::PdfUnlock(secret), "unlocked") };
        let job = Job { recipe, naming: file_jobs::Naming::Copy(word, None), inputs: files, label };
        let target = self.file_jobs.asked_target.take();
        self.start_file_job(job, target);
    }

    /// Puts files on the clipboard the way file managers do, so they paste
    /// as files there and as their paths in a text field.
    pub(crate) fn copy_files(&mut self, files: &[PathBuf]) {
        let uris = file_jobs::uri_list(files);
        let lines: Vec<&str> = uris.lines().collect();
        let paths: Vec<String> = files.iter().map(|path| path.to_string_lossy().into_owned()).collect();
        let types: Vec<(String, Vec<u8>)> = vec![
            ("text/uri-list".into(), uris.clone().into_bytes()),
            ("x-special/gnome-copied-files".into(), format!("copy\n{}", lines.join("\n")).into_bytes()),
            ("text/plain;charset=utf-8".into(), paths.join("\n").into_bytes()),
            ("text/plain".into(), paths.join("\n").into_bytes()),
        ];
        let mime_types = types.iter().map(|(mime_type, _)| mime_type.clone()).collect();
        self.offer_clipboard(mime_types, Clip::Saved(Arc::from(types)));
    }

    /// Starts a job in the background. Returns its number, for cancelling.
    pub(crate) fn start_file_job(&mut self, job: Job, target: Option<Target>) -> u64 {
        if self.file_jobs.results.is_none() {
            let (sender, receiver) = channel::channel::<(u64, Outcome)>();
            let registered = self.loop_handle.insert_source(receiver, |event, _, state| {
                if let channel::Event::Msg((number, outcome)) = event {
                    state.file_job_finished(number, outcome);
                }
            });
            match registered {
                Ok(_) => self.file_jobs.results = Some(sender),
                Err(error) => tracing::error!("file actions: cannot hear from jobs: {error}"),
            }
            prune_stages();
        }
        self.file_jobs.next += 1;
        let number = self.file_jobs.next;
        let title = format!("{}: {}", job.label, subject(&job.inputs));
        let done = match &job.recipe {
            Recipe::Trash => "Moved to the Trash".to_string(),
            Recipe::MoveTo(folder) => format!("Moved to {}", folder.display()),
            Recipe::Send(..) => "Sent".to_string(),
            _ => "Done".to_string(),
        };
        let send = match &job.recipe {
            Recipe::Send(peer, pin) => Some((peer.clone(), job.inputs.clone(), pin.is_some())),
            _ => None,
        };
        let stage = stage_root().join(format!("{}-{number}", std::process::id()));
        let results = self.file_jobs.results.clone();
        tracing::info!("file actions: job {number} starts: {title}");
        let handle = file_jobs::start(job, stage, move |outcome| {
            if let Some(results) = results {
                let _ = results.send((number, outcome));
            }
        });
        self.file_jobs.running.insert(number, Running { handle, title, done, notification: None, target, send });
        let slow = self.loop_handle.insert_source(Timer::from_duration(SLOW), move |_, _, state| {
            state.file_job_is_slow(number);
            TimeoutAction::Drop
        });
        if let Err(error) = slow {
            tracing::warn!("file actions: cannot time a job: {error}");
        }
        number
    }

    fn file_job_is_slow(&mut self, number: u64) {
        let Some(title) = self.file_jobs.running.get(&number).map(|running| running.title.clone()) else { return };
        let buttons = vec![("Cancel", Some(Command::FileActionCancel(number)))];
        let notification = self.notify_locally_with(&title, "Working on it", Urgency::Low, buttons);
        if let Some(running) = self.file_jobs.running.get_mut(&number) {
            running.notification = Some(notification);
        }
    }

    /// Stops a running job; what it made so far is removed.
    pub(crate) fn cancel_file_job(&mut self, number: u64) -> Result<(), String> {
        let running =
            self.file_jobs.running.get(&number).ok_or_else(|| format!("no file action {number} is running"))?;
        running.handle.cancel();
        Ok(())
    }

    /// The running jobs, for `tileception msg file-action`.
    pub(crate) fn file_jobs_status(&self) -> String {
        let mut lines: Vec<String> =
            self.file_jobs.running.iter().map(|(number, running)| format!("{number}\t{}", running.title)).collect();
        lines.sort();
        if lines.is_empty() { "no file actions are running".into() } else { lines.join("\n") }
    }

    fn file_job_finished(&mut self, number: u64, outcome: Outcome) {
        let Some(running) = self.file_jobs.running.remove(&number) else { return };
        if let Some(notification) = running.notification {
            self.close_local_notification(notification);
        }
        match outcome {
            Outcome::Cancelled => tracing::info!("file actions: job {number} was cancelled"),
            Outcome::Failed(reason) if reason == local_send::PIN_ASKED && running.send.is_some() => {
                let Some((peer, files, wrong)) = running.send else { return };
                let title = format!("{}: {}", running.title, if wrong { "that PIN was not accepted" } else { "PIN" });
                let message = "The device only takes files with the PIN set in its LocalSend settings.";
                let purpose = crate::password::Purpose::SendPin { peer, files };
                self.open_password_prompt(crate::password::Prompt::new(purpose, &title, message, ""));
            }
            Outcome::Failed(reason) => {
                tracing::warn!("file actions: job {number} failed: {reason}");
                self.notify_locally(&format!("{} failed", running.title), &reason, Urgency::Normal);
            }
            Outcome::Done(outputs) if outputs.is_empty() => {
                tracing::info!("file actions: job {number} is done");
                self.notify_locally(&running.title, &running.done, Urgency::Low);
            }
            Outcome::Done(outputs) => {
                tracing::info!("file actions: job {number} made {} result(s)", outputs.len());
                match running.target {
                    Some(target) => self.deliver_results(running.title, outputs, target),
                    None => self.save_results(&running.title, &outputs),
                }
            }
        }
    }

    /// Moves results beside their originals and says where they are.
    fn save_results(&mut self, title: &str, outputs: &[Output]) {
        match file_jobs::place(outputs) {
            Ok(placed) => {
                let Some(first) = placed.first() else { return };
                let summary = match placed.len() {
                    1 => title.to_string(),
                    count => format!("{title}: {count} results"),
                };
                self.notify_saved(&summary, first, None);
            }
            Err(reason) => {
                let kept = outputs.first().map(|output| output.staged.display().to_string()).unwrap_or_default();
                self.notify_locally(
                    &format!("{title}: could not save beside the original"),
                    &format!("{reason}. The result is still at {kept}"),
                    Urgency::Normal,
                );
            }
        }
    }

    /// Puts results over the window they were let go of on, as a drag of
    /// Tileception's own, and lets go once the program had time to answer.
    fn deliver_results(&mut self, title: String, outputs: Vec<Output>, target: Target) {
        let pointer = self.seat.get_pointer().expect("seat has a pointer");
        let free = self.file_jobs.delivery.is_none()
            && self.drag.is_none()
            && !pointer.is_grabbed()
            && !self.is_locked()
            && !self.handoff.drags.carrying();
        // The window may have moved or closed while the job ran: only what
        // is still there, of the same program, gets the result.
        let under = self
            .surface_under(target.location)
            .filter(|(surface, _)| target.surface.alive() && surface.client() == target.surface.client());
        let Some((surface, origin)) = under.filter(|_| free) else {
            return self.save_results(&title, &outputs);
        };
        let mime_types = ["text/uri-list", "text/plain;charset=utf-8", "text/plain"].map(String::from).to_vec();
        let metadata = SourceMetadata { mime_types, dnd_action: DndAction::Copy };
        let start = GrabStartData { focus: None, button: BTN_LEFT, location: target.location };
        self.file_jobs.served = Some(outputs.iter().map(|output| output.staged.clone()).collect());
        self.file_jobs.delivery = Some(Delivery {
            title,
            outputs,
            target: target.clone(),
            pointer_at: self.pointer,
            attempts: 0,
            refused: false,
        });
        let (display, seat) = (self.display_handle.clone(), self.seat.clone());
        start_dnd(&display, &seat, self, SERIAL_COUNTER.next_serial(), Some(start), None, metadata);
        self.hover_delivery(surface, origin, target.location);
    }

    fn hover_delivery(&mut self, surface: WlSurface, origin: Point<f64, Logical>, location: Point<f64, Logical>) {
        let pointer = self.seat.get_pointer().expect("seat has a pointer");
        let time = self.input_time();
        let event = MotionEvent { location, serial: SERIAL_COUNTER.next_serial(), time };
        pointer.motion(self, Some((surface, origin)), &event);
        pointer.frame(self);
        let answer = self.loop_handle.insert_source(Timer::from_duration(ANSWER), |_, _, state| {
            state.release_delivery();
            TimeoutAction::Drop
        });
        if answer.is_err() {
            self.release_delivery();
        }
    }

    /// Lets go of a result over its window. A pointer that moved meanwhile
    /// took the result along, so it is put back first, a few times at most.
    fn release_delivery(&mut self) {
        let pointer_now = self.pointer;
        let Some(delivery) = self.file_jobs.delivery.as_mut() else { return };
        if delivery.pointer_at != pointer_now && delivery.attempts < 3 {
            delivery.attempts += 1;
            delivery.pointer_at = pointer_now;
            let target = delivery.target.clone();
            if let Some((surface, origin)) = self.surface_under(target.location) {
                return self.hover_delivery(surface, origin, target.location);
            }
        }
        let pointer = self.seat.get_pointer().expect("seat has a pointer");
        let time = self.input_time();
        let event =
            ButtonEvent { button: BTN_LEFT, state: ButtonState::Released, serial: SERIAL_COUNTER.next_serial(), time };
        // With a button really held, the drag stays until that is let go
        // of; `file_delivery_dropped` hears of it either way.
        pointer.button(self, &event);
        pointer.frame(self);
    }

    /// Whether Tileception's own drag is a file action's result, not
    /// another machine's drag.
    pub(crate) fn delivering_files(&self) -> bool {
        !self.handoff.drags.carrying() && (self.file_jobs.delivery.is_some() || self.file_jobs.served.is_some())
    }

    /// The result was let go of; `file_delivery_refused` has been called
    /// first if the program does not want it.
    pub(crate) fn file_delivery_dropped(&mut self) {
        // After the refusal that may follow in the same breath.
        self.loop_handle.insert_idle(Tileception::settle_delivery);
    }

    pub(crate) fn file_delivery_refused(&mut self) {
        if let Some(delivery) = self.file_jobs.delivery.as_mut() {
            delivery.refused = true;
        }
        self.file_jobs.served = None;
    }

    fn settle_delivery(&mut self) {
        let Some(delivery) = self.file_jobs.delivery.take() else { return };
        if delivery.refused {
            tracing::info!("file actions: the window did not take the result; saving it beside the original");
            self.save_results(&delivery.title, &delivery.outputs);
        } else {
            let names: Vec<PathBuf> = delivery.outputs.iter().map(|output| output.staged.clone()).collect();
            let body = format!("Dropped {} where you let go", subject(&names));
            self.notify_locally(&delivery.title, &body, Urgency::Low);
        }
        self.schedule_render();
    }

    /// The program a result was dropped on reads it.
    pub(crate) fn file_delivery_send(&mut self, mime_type: &str, pipe: OwnedFd) {
        let Some(files) = &self.file_jobs.served else { return };
        let bytes = if mime_type == "text/uri-list" {
            file_jobs::uri_list(files).into_bytes()
        } else {
            let paths: Vec<String> = files.iter().map(|path| path.to_string_lossy().into_owned()).collect();
            paths.join("\n").into_bytes()
        };
        file_jobs::serve(pipe, bytes);
    }

    /// The program is done reading.
    pub(crate) fn file_delivery_finished(&mut self) {
        self.file_jobs.served = None;
    }

    /// `tileception msg file-action`: lists what fits some files, or
    /// carries one action out on them without a drag. The result is saved
    /// beside the original.
    pub(crate) fn file_action_command(&mut self, action: Option<&str>, files: Vec<PathBuf>) -> Result<String, String> {
        if let Some(missing) = files.iter().find(|path| !path.is_absolute() || path.symlink_metadata().is_err()) {
            return Err(format!("{} is not a file here (use full paths)", missing.display()));
        }
        let selection = Selection::new(files);
        let provider = file_actions::provider();
        let families = [(Family::Convert, "convert"), (Family::Tools, "tools"), (Family::Actions, "actions")];
        let Some(action) = action else {
            let mut lines = Vec::new();
            for (family, name) in families {
                for entry in provider.actions(&selection, family) {
                    let state = match &entry.status {
                        Status::Ready => "ready".to_string(),
                        Status::Unavailable(why) => why.clone(),
                    };
                    lines.push(format!("{name}:{}\t{}\t{state}", entry.key, entry.label));
                }
            }
            return Ok(lines.join("\n"));
        };
        let (family, key) = action
            .split_once(':')
            .and_then(|(family, key)| Some((families.iter().find(|(_, name)| *name == family)?.0, key)))
            .ok_or_else(|| format!("{action:?} is not convert:<key>, tools:<key> or actions:<key>"))?;
        let entries = provider.actions(&selection, family);
        let entry = entries.iter().find(|entry| entry.key == key).ok_or_else(|| {
            format!("no action {action:?} for these files; list them with: file-action list <file>...")
        })?;
        if let Status::Unavailable(why) = &entry.status {
            return Err(format!("{}: {why}", entry.label));
        }
        match provider.run(&selection, entry) {
            Effect::Run(job) => Ok(format!("started file action {}", self.start_file_job(job, None))),
            effect => {
                self.carry_out_file_action(effect, &entry.label, None);
                Ok(String::new())
            }
        }
    }
}

/// Whether a path is inside the folder results are staged in.
#[cfg(test)]
fn staged(path: &std::path::Path) -> bool {
    path.starts_with(stage_root())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn received_files_go_to_the_downloads_folder_the_desktop_names() {
        let home = std::path::Path::new("/home/me");
        assert_eq!(downloads_in("", home), home.join("Downloads"));
        let listed = "XDG_DESKTOP_DIR=\"$HOME/Desktop\"\nXDG_DOWNLOAD_DIR=\"$HOME/Inbox\"\n";
        assert_eq!(downloads_in(listed, home), home.join("Inbox"));
        assert_eq!(downloads_in("XDG_DOWNLOAD_DIR=\"/data/in\"", home), PathBuf::from("/data/in"));
        // Set to the home folder itself means there is none.
        assert_eq!(downloads_in("XDG_DOWNLOAD_DIR=\"$HOME/\"", home), home.join("Downloads"));
    }

    #[test]
    fn notifications_name_what_is_worked_on() {
        assert_eq!(subject(&[PathBuf::from("/home/robin/photo.png")]), "photo.png");
        assert_eq!(subject(&[PathBuf::from("/a/one"), PathBuf::from("/a/two")]), "2 items");
        assert!(staged(&stage_root().join("1-1/0/photo.webp")));
    }
}
