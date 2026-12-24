//! The plugin's page in Tileception's Settings: step-by-step Tuya project
//! setup, account settings, discovered devices and history reading choices.
//! Imports run on a background thread; the status line shows progress, and Stop
//! discards the result.

use std::{
    net::IpAddr,
    path::Path,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
};

use serde_json::{Value, json};
use zeroize::Zeroizing;

use crate::{
    block::{
        ActionKind, BAR, Block, Buttons, Field, FieldOption, Footer, FooterAction, Group, Item, LOCK, PANEL, Row,
        SETTINGS, Switch, Text, TextLook, View,
    },
    cloud::{self, Credentials},
    import::import_devices,
    model::Model,
    protocol::Version,
    server::Notifier,
    store::{self, CloudAccess, DeviceFile, Readings},
};

/// Page title used by `settings` actions to open this page.
pub const TITLE: &str = "Smart home";

/// Steps to set up a Tuya cloud project.
const GUIDE: &[&str] = &[
    "Create a free account on the Tuya IoT Platform (a developer account, separate from your Smart Life login).",
    "Open Cloud, Development and create a cloud project. Choose Smart Home as the industry and development \
     method, and select the data centre your Smart Life account uses (Central Europe for most of Europe).",
    "When asked for API services, keep IoT Core, Authorization Token Management and Smart Home Basic Service.",
    "Open Cloud, Cloud Services, IoT Core and start the free trial (approval can take a little while). Under \
     Authorized Projects, check that your project is listed.",
    "In your project, open Devices, Link App Account, Add App Account. In Smart Life, tap Me and the scan icon at \
     the top right, and scan the code.",
    "Copy the Access ID and Access Secret from the project's Overview, and choose the same data centre below.",
];

/// Known problems and their fixes.
const TROUBLE: &[(&str, &str)] = &[
    (
        "Linking asks for the Smart Industry app",
        "The project was created with the Smart Industry method. Create a new project with Smart Home as the \
         development method.",
    ),
    (
        "Data centers inconsistency",
        "Your app account is in another data centre. Smart Life shows your country under Me, Settings, Account \
         and Security. Add that data centre to the project and select it at the top right of the platform.",
    ),
    (
        "The data center is suspended (28841107)",
        "In the project's Overview, remove the data centre, save, add it back and save again. Also check that the \
         IoT Core trial is active.",
    ),
    (
        "No devices are found",
        "Devices only appear once your app account is linked to this project, under Devices, Link App Account.",
    ),
];
const TROUBLE_TITLE: &str = "Something went wrong?";
/// Error substrings with a fix in [`TROUBLE`].
const KNOWN: [&str; 5] = ["28841107", "data center", "permission", "inconsisten", "no devices are linked"];

const REGIONS: &[(&str, &str)] = &[
    ("eu", "Central Europe"),
    ("we", "Western Europe"),
    ("us", "Western America"),
    ("ue", "Eastern America"),
    ("in", "India"),
    ("cn", "China"),
    ("sg", "Singapore"),
];

/// Prefix for a device's readings choice key.
const READINGS: &str = "readings:";

/// Tuya project credentials and which cloud features keep the secret.
#[derive(Clone, Default)]
struct Access {
    client_id: String,
    secret: Zeroizing<String>,
    region: String,
    sensors: bool,
    refresh: bool,
}

impl Access {
    fn saved(cloud: &CloudAccess) -> Self {
        Access {
            client_id: cloud.client_id.clone(),
            secret: Zeroizing::new(cloud.secret.clone()),
            region: region(&cloud.region).into(),
            sensors: cloud.poll_sensors,
            refresh: cloud.startup_refresh,
        }
    }

    /// Merges submitted `arguments` onto `self`, keeping `self.secret` when the
    /// submitted secret is empty.
    fn sent(&self, arguments: &Value) -> Self {
        let text = |key: &str| arguments[key].as_str().map(str::trim);
        Access {
            client_id: text("client_id").unwrap_or(&self.client_id).into(),
            secret: match text("secret").filter(|secret| !secret.is_empty()) {
                Some(secret) => Zeroizing::new(secret.into()),
                None => self.secret.clone(),
            },
            region: text("region").map_or_else(|| self.region.clone(), |name| region(name).into()),
            sensors: arguments["cloud_sensors"].as_bool().unwrap_or(self.sensors),
            refresh: arguments["startup_refresh"].as_bool().unwrap_or(self.refresh),
        }
    }

    fn same_account(&self, other: &Self) -> bool {
        self.client_id == other.client_id && self.region == other.region && self.secret == other.secret
    }

    fn same_uses(&self, other: &Self) -> bool {
        (self.sensors, self.refresh) == (other.sensors, other.refresh)
    }
}

/// Normalises a data centre name from the device file to its `REGIONS` key,
/// falling back to the first entry if unrecognised.
fn region(name: &str) -> &'static str {
    let host = cloud::host(name);
    REGIONS.iter().map(|(key, _)| *key).find(|key| host.is_some() && cloud::host(key) == host).unwrap_or(REGIONS[0].0)
}

/// State of a running or failed import.
#[derive(Default)]
struct State {
    /// Cancellation flag for the running import; set to `true` to stop it.
    running: Option<Arc<AtomicBool>>,
    progress: String,
    error: String,
    /// Credentials used to start the import (in memory only), so a failed
    /// import can be retried without re-entering them.
    typed: Option<Access>,
}

/// Current device state provided by the plugin for rendering the page.
#[derive(Default)]
pub struct Shown<'a> {
    pub path: Option<&'a Path>,
    /// Devices from the active connection, or `None` if not connected.
    pub live: Option<Vec<Listed>>,
    /// Reason there is no connection, other than a missing device file.
    pub problem: Option<&'a str>,
}

/// Device entry shown on the page.
pub struct Listed {
    pub name: String,
    pub place: String,
    pub status: String,
    pub answering: bool,
}

#[derive(Default)]
pub struct Page {
    state: Arc<Mutex<State>>,
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn text(text: impl Into<String>) -> Item {
    Item::Text(Text { text: text.into(), ..Text::default() })
}

fn button(title: &str, name: &str) -> FooterAction {
    FooterAction {
        title: title.into(),
        enabled: true,
        action: Some(ActionKind::Tool { name: name.into(), arguments: json!({}) }),
        ..FooterAction::default()
    }
}

fn link(title: &str, target: &str) -> FooterAction {
    FooterAction {
        title: title.into(),
        enabled: true,
        action: Some(ActionKind::Open { target: target.into() }),
        ..FooterAction::default()
    }
}

fn counted(count: usize) -> String {
    format!("{count} {}", if count == 1 { "device" } else { "devices" })
}

impl Page {
    /// Builds the page as a [`Block`].
    pub fn block(&self, shown: &Shown<'_>) -> Block {
        let state = lock(&self.state);
        let file = shown.path.and_then(|path| store::load(path).ok());
        let importing = state.running.is_some();
        let failed = !importing && !state.error.is_empty();
        let access = state
            .typed
            .clone()
            .or_else(|| file.as_ref()?.cloud.as_ref().map(Access::saved))
            .unwrap_or_else(|| Access { region: REGIONS[0].0.into(), ..Access::default() });
        let known = KNOWN.iter().any(|clue| state.error.to_lowercase().contains(clue));
        let group = |title: &str, folded: bool, items: Vec<Item>| {
            Item::Group(Group { title: title.into(), folded, items, ..Group::default() })
        };
        let trouble =
            group(TROUBLE_TITLE, !known, TROUBLE.iter().map(|(title, fix)| text(format!("{title}. {fix}"))).collect());

        let mut items = Vec::new();
        if let Some(problem) = shown.problem {
            items.push(Item::Text(Text { text: problem.into(), alert: true, ..Text::default() }));
        }
        let mut account = Vec::new();
        match &file {
            None => {
                items.push(group(
                    "1. Create a Tuya cloud project",
                    false,
                    vec![
                        text(
                            "Devices are controlled on your own network. You only need a free Tuya project once \
                             to get their keys.",
                        ),
                        Item::Buttons(Buttons {
                            buttons: vec![link("Open Tuya IoT Platform", "https://iot.tuya.com")],
                        }),
                    ],
                ));
                let steps = GUIDE.iter().zip(1..).map(|(step, number)| text(format!("{number}. {step}"))).collect();
                items.push(group("How to set it up", true, steps));
                items.push(trouble);
                account.push(text("Use the Access ID and Access Secret from your project's Overview page."));
                account.extend(account_fields(&access));
                account.extend(cloud_rows(&access, !importing));
                account.push(Item::Buttons(Buttons {
                    buttons: if importing {
                        vec![button("Stop", "stop_import")]
                    } else {
                        vec![FooterAction { primary: true, ..button("Connect", "connect") }]
                    },
                }));
                items.push(group("2. Connect your Tuya account", false, account));
            }
            Some(file) => {
                // Apply already submitted the page's edits when the import
                // started, so retrying needs its own button, placed first below
                // the error status line.
                if failed {
                    items.push(text(
                        "Your saved devices and account were not changed. Try again with the account below, or change \
                         it first.",
                    ));
                    items.push(Item::Buttons(Buttons {
                        buttons: vec![FooterAction { primary: true, ..button("Try again", "connect") }],
                    }));
                }
                let fetch = if importing {
                    Some(button("Stop", "stop_import"))
                } else {
                    // Skipped on failure; "Try again" already triggers
                    // `connect`.
                    (!failed).then(|| button("Refresh devices", "connect"))
                };
                items.push(group("Devices", false, device_items(shown, file, fetch)));
                let choices = readings_fields(file);
                if !choices.is_empty() {
                    let mut history = vec![text(
                        "Choose which 6-hour history graph to show for devices that report both temperature and \
                         humidity.",
                    )];
                    history.extend(choices);
                    items.push(group("History", false, history));
                }
                items.push(group("Cloud", false, cloud_rows(&access, !importing)));
                account.push(text("Applying a change here fetches the devices again."));
                account.extend(account_fields(&access));
                items.push(group("Tuya account", !importing && !failed, account));
                items.push(trouble);
            }
        }
        if let Some(path) = shown.path {
            items.push(Item::Text(Text {
                text: format!("Device file: {}", path.display()),
                look: TextLook::Caption,
                ..Text::default()
            }));
        }

        let (status, good) = match (&file, &shown.live) {
            _ if importing => (state.progress.clone(), true),
            _ if !state.error.is_empty() && known => {
                (format!("{}. See \"{TROUBLE_TITLE}\" below.", state.error.trim_end_matches('.')), false)
            }
            _ if !state.error.is_empty() => (state.error.clone(), false),
            _ if shown.problem.is_some() => ("Not connected".into(), false),
            (None, _) => ("Follow the steps below to connect your devices.".into(), true),
            (_, Some(live)) => (format!("Connected: {}", counted(live.len())), true),
            _ => ("Not connected".into(), true),
        };
        Block {
            title: TITLE.into(),
            icon: Some("glyph:home".into()),
            summary: "Smart home connection and devices.".into(),
            views: vec![View { title: String::new(), items }],
            footer: Some(Footer { text: status, good, actions: Vec::new() }),
            ..Block::default()
        }
    }

    /// Applies submitted page values and starts an import when `connect` is
    /// true or the account changed. Returns field errors without modifying
    /// state if validation fails. `heard` contains addresses discovered by the
    /// active connection, or `None` if disconnected. Returns the response and
    /// whether an import started.
    pub fn submit(
        &self,
        path: Option<&Path>,
        arguments: &Value,
        connect: bool,
        heard: Option<Vec<(String, IpAddr, Option<Version>)>>,
        notifier: Option<&Notifier>,
    ) -> Result<(Value, bool), String> {
        let path = path.ok_or("No config directory for the device file")?;
        let refuse = |errors: Value| Ok((json!({ "errors": errors }), false));
        let mut state = lock(&self.state);
        let file = store::load(path).ok();
        let saved = file.as_ref().and_then(|file| file.cloud.as_ref()).map(Access::saved);
        let base = state
            .typed
            .clone()
            .or_else(|| saved.clone())
            .unwrap_or_else(|| Access { region: REGIONS[0].0.into(), ..Access::default() });
        let mut wanted = base.sent(arguments);
        // Restore the saved secret when switching back to the saved account
        // after trying another.
        if let Some(saved) = &saved
            && wanted.secret == base.secret
            && (&wanted.client_id, &wanted.region) == (&saved.client_id, &saved.region)
            && base.client_id != saved.client_id
        {
            wanted.secret = saved.secret.clone();
        }
        // Active account: the running import's account if one is in progress,
        // otherwise the saved account. Failed or stopped attempts are not yet
        // applied.
        let current = match &saved {
            _ if state.running.is_some() => base,
            Some(saved) => saved.clone(),
            None => Access { region: REGIONS[0].0.into(), ..Access::default() },
        };
        let new_account = !wanted.same_account(&current);
        // Enabling a cloud feature requires a saved account, which an import
        // writes.
        let start = connect || new_account || saved.is_none() && !wanted.same_uses(&current);
        if start {
            if state.running.is_some() {
                return refuse(json!({ "client_id": "Stop the import before changing the account" }));
            }
            let mut errors = serde_json::Map::new();
            if wanted.client_id.is_empty() {
                errors.insert("client_id".into(), "Enter the Access ID from your Tuya project".into());
            }
            if wanted.secret.is_empty() {
                errors.insert("secret".into(), "Enter the Access Secret from your Tuya project".into());
            }
            if !errors.is_empty() {
                return refuse(errors.into());
            }
        }

        if let Some(before) = file {
            let mut file = before.clone();
            choose_readings(&mut file, arguments);
            // For a new account, the import saves `poll_sensors` and
            // `startup_refresh`.
            if state.running.is_none()
                && !new_account
                && let Some(cloud) = &mut file.cloud
            {
                (cloud.poll_sensors, cloud.startup_refresh) = (wanted.sensors, wanted.refresh);
            }
            if file != before {
                store::save(path, &file)?;
            }
        }
        if start {
            let before = contents(path)?;
            let cancelled = Arc::new(AtomicBool::new(false));
            let import = Import {
                path: path.into(),
                access: wanted.clone(),
                heard,
                before,
                cancelled: cancelled.clone(),
                state: self.state.clone(),
                notifier: notifier.cloned(),
            };
            std::thread::Builder::new()
                .name("home-import".into())
                .spawn(move || import.run())
                .map_err(|error| format!("Could not start the import: {error}"))?;
            *state = State {
                running: Some(cancelled),
                progress: "Connecting to Tuya...".into(),
                error: String::new(),
                typed: Some(wanted),
            };
        } else if state.running.is_none() {
            // The page matches the saved state, so clear any earlier import
            // attempt.
            *state = State::default();
        }
        Ok((json!({ "applied": true }), start))
    }

    /// Stops the running import and discards anything it still fetches.
    pub fn stop(&self) {
        let mut state = lock(&self.state);
        if let Some(running) = state.running.take() {
            running.store(true, Ordering::Relaxed);
            state.error = "Import stopped".into();
        }
    }
}

fn account_fields(access: &Access) -> Vec<Item> {
    vec![
        Item::Field(Field {
            key: "client_id".into(),
            label: "Access ID".into(),
            value: access.client_id.clone(),
            placeholder: "Access ID / Client ID".into(),
            ..Field::default()
        }),
        Item::Field(Field {
            key: "secret".into(),
            label: "Access Secret".into(),
            placeholder: "Access Secret / Client Secret".into(),
            secret: true,
            saved: !access.secret.is_empty(),
            ..Field::default()
        }),
        Item::Field(Field {
            key: "region".into(),
            label: "Data centre".into(),
            detail: "Shown in your project's Overview.".into(),
            value: access.region.clone(),
            options: REGIONS
                .iter()
                .map(|(key, label)| FieldOption { title: (*label).into(), value: Some((*key).into()) })
                .collect(),
            ..Field::default()
        }),
    ]
}

fn cloud_rows(access: &Access, enabled: bool) -> Vec<Item> {
    let row = |key: &str, title: &str, detail: &str, checked: bool| {
        Item::Row(Row {
            key: key.into(),
            title: title.into(),
            detail: detail.into(),
            enabled,
            switch: Some(Switch { checked, ..Switch::default() }),
            ..Row::default()
        })
    };
    vec![
        row(
            "cloud_sensors",
            "Cloud sensors",
            "Read sensors that only report to the cloud, every 10 minutes.",
            access.sensors,
        ),
        row(
            "startup_refresh",
            "Startup refresh",
            "Fetch devices, homes and rooms again when you log in.",
            access.refresh,
        ),
        text("Enabling either option stores the Access Secret in the device file, readable only by you."),
    ]
}

fn device_items(shown: &Shown<'_>, file: &DeviceFile, fetch: Option<FooterAction>) -> Vec<Item> {
    let saved;
    let listed = match &shown.live {
        Some(live) => live,
        None => {
            saved = file
                .devices
                .iter()
                .map(|device| Listed {
                    name: device.name.clone(),
                    place: [&device.home, &device.room].into_iter().flatten().cloned().collect::<Vec<_>>().join(", "),
                    status: "Not connected".into(),
                    answering: false,
                })
                .collect::<Vec<_>>();
            &saved
        }
    };
    let answering = listed.iter().filter(|device| device.answering).count();
    let mut homes: Vec<&String> = file.devices.iter().filter_map(|device| device.home.as_ref()).collect();
    homes.sort_unstable();
    homes.dedup();
    let homes = if homes.len() > 1 { format!(" in {} homes", homes.len()) } else { String::new() };
    let mut items = vec![text(format!("{}{homes}; {answering} online.", counted(listed.len())))];
    items.extend(listed.iter().map(|device| {
        let detail = [device.place.as_str(), device.status.as_str()];
        Item::Row(Row {
            title: device.name.clone(),
            detail: detail.into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" \u{b7} "),
            dim: !device.answering,
            enabled: true,
            ..Row::default()
        })
    }));
    let projects = link("Cloud projects", "https://platform.tuya.com/cloud");
    items.push(Item::Buttons(Buttons { buttons: fetch.into_iter().chain([projects]).collect() }));
    items
}

/// Builds a choice field for each device whose history can show either reading
/// or both.
fn readings_fields(file: &DeviceFile) -> Vec<Item> {
    file.devices
        .iter()
        .filter(|device| !Model::for_entry(device).reports().choices().is_empty())
        .map(|device| {
            Item::Field(Field {
                key: format!("{READINGS}{}", device.device_id),
                label: device.name.clone(),
                value: device.readings.unwrap_or(Readings::Both).label().into(),
                options: Readings::ALL
                    .iter()
                    .map(|choice| FieldOption { title: choice.label().into(), value: None })
                    .collect(),
                ..Field::default()
            })
        })
        .collect()
}

/// Records the history readings selected on the page. Unset devices default to
/// `Readings::Both`.
fn choose_readings(file: &mut DeviceFile, arguments: &Value) {
    for device in &mut file.devices {
        let chosen = arguments[format!("{READINGS}{}", device.device_id)].as_str();
        let Some(chosen) = chosen.and_then(|label| Readings::ALL.into_iter().find(|choice| choice.label() == label))
        else {
            continue;
        };
        if device.readings.unwrap_or(Readings::Both) != chosen {
            device.readings = Some(chosen);
        }
    }
}

/// Raw bytes of the device file on disk, including secrets.
type Contents = Option<Zeroizing<Vec<u8>>>;

fn contents(path: &Path) -> Result<Contents, String> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(Zeroizing::new(bytes))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("{}: {error}", path.display())),
    }
}

/// Returns whether two device files hold the same devices and account, ignoring
/// differences in readings chosen on the page.
fn same_devices(before: &Contents, now: &Contents) -> bool {
    let read = |contents: &Contents| {
        serde_json::from_slice::<DeviceFile>(contents.as_ref()?).ok().map(|file| file.without_choices())
    };
    before == now || read(before).is_some_and(|file| read(now) == Some(file))
}

/// An import on its own thread.
struct Import {
    path: std::path::PathBuf,
    access: Access,
    heard: Option<Vec<(String, IpAddr, Option<Version>)>>,
    /// Device file contents when the import started.
    before: Contents,
    cancelled: Arc<AtomicBool>,
    state: Arc<Mutex<State>>,
    notifier: Option<Notifier>,
}

impl Import {
    fn run(self) {
        // Tests start imports, but never reach the cloud.
        if cfg!(test) {
            return;
        }
        let credentials = Credentials {
            client_id: self.access.client_id.clone(),
            secret: self.access.secret.clone(),
            region: self.access.region.clone(),
        };
        let result = import_devices(&self.path, credentials, self.heard.is_none(), &mut |progress| {
            let mut state = lock(&self.state);
            if !self.cancelled.load(Ordering::Relaxed) {
                state.progress = progress.into();
                self.changed(&[SETTINGS]);
            }
        });
        self.finish(result);
    }

    /// Saves the fetched device file unless the import was stopped or the file
    /// on disk changed in the meantime.
    fn finish(&self, result: Result<DeviceFile, String>) {
        let mut state = lock(&self.state);
        if self.cancelled.load(Ordering::Relaxed) {
            return;
        }
        state.running = None;
        match result.and_then(|file| self.save(file)) {
            Ok(()) => state.typed = None,
            Err(error) => state.error = error,
        }
        self.changed(&[SETTINGS, PANEL, BAR, LOCK]);
    }

    fn save(&self, mut file: DeviceFile) -> Result<(), String> {
        let now = contents(&self.path)?;
        if !same_devices(&self.before, &now) {
            return Err("The device file changed during the import. Try again to replace it.".into());
        }
        if let Ok(current) = store::load(&self.path) {
            file.keep_choices(&current);
        }
        for (device_id, host, version) in self.heard.iter().flatten() {
            if let Some(device) = file.devices.iter_mut().find(|device| device.device_id == *device_id) {
                device.host = Some(host.to_string());
                if let Some(version) = version {
                    device.version = Some(version.as_str().into());
                }
            }
        }
        if self.access.sensors || self.access.refresh {
            file.cloud = Some(CloudAccess {
                client_id: self.access.client_id.clone(),
                region: self.access.region.clone(),
                secret: self.access.secret.to_string(),
                poll_sensors: self.access.sensors,
                startup_refresh: self.access.refresh,
            });
        }
        store::save(&self.path, &file)
    }

    fn changed(&self, uris: &[&str]) {
        if let Some(notifier) = &self.notifier {
            uris.iter().for_each(|uri| notifier.changed(uri));
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test setup and assertions")]
mod tests {
    use super::*;
    use crate::store::DeviceEntry;

    struct Folder(std::path::PathBuf);

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn folder(name: &str) -> Folder {
        let dir = std::env::temp_dir().join(format!("tileception-home-page-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Folder(dir)
    }

    fn device_file(cloud: bool) -> DeviceFile {
        DeviceFile {
            source: "tuya".into(),
            devices: vec![DeviceEntry {
                device_id: "lamp".into(),
                name: "Desk lamp".into(),
                key: "0123456789abcdef".into(),
                ..DeviceEntry::default()
            }],
            cloud: cloud.then(|| CloudAccess {
                client_id: "id".into(),
                region: "eu".into(),
                secret: "s3cret".into(),
                poll_sensors: true,
                startup_refresh: true,
            }),
        }
    }

    fn import(page: &Page, path: &Path, before: Contents, sensors: bool) -> Import {
        let cancelled = Arc::new(AtomicBool::new(false));
        lock(&page.state).running = Some(cancelled.clone());
        Import {
            path: path.into(),
            access: Access {
                client_id: "id".into(),
                secret: Zeroizing::new("s3cret".into()),
                region: "eu".into(),
                sensors,
                refresh: false,
            },
            heard: Some(vec![("lamp".into(), "10.0.0.7".parse().unwrap(), None)]),
            before,
            cancelled,
            state: page.state.clone(),
            notifier: None,
        }
    }

    fn groups(block: &Block) -> Vec<(&str, bool)> {
        block.views[0]
            .items
            .iter()
            .filter_map(|item| match item {
                Item::Group(group) => Some((group.title.as_str(), group.folded)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_first_setup_shows_the_steps() {
        let page = Page::default();
        let dir = folder("steps");
        let path = dir.0.join("devices.json");
        let shown = Shown { path: Some(&path), ..Shown::default() };
        let block = page.block(&shown);
        assert_eq!(
            groups(&block),
            [
                ("1. Create a Tuya cloud project", false),
                ("How to set it up", true),
                (TROUBLE_TITLE, true),
                ("2. Connect your Tuya account", false)
            ]
        );
        // Missing Access ID and secret return field errors without starting an
        // import.
        let (answer, started) = page.submit(Some(&path), &json!({ "region": "us" }), true, None, None).unwrap();
        assert!(!started && answer["errors"]["client_id"].is_string() && answer["errors"]["secret"].is_string());
        // Enabling a cloud switch without an account also returns a secret
        // error.
        let (answer, _) = page.submit(Some(&path), &json!({ "cloud_sensors": true }), false, None, None).unwrap();
        assert!(answer["errors"]["secret"].is_string());
        assert!(!path.exists());
    }

    #[test]
    fn a_secret_never_reaches_the_page() {
        let dir = folder("secret");
        let path = dir.0.join("devices.json");
        store::save(&path, &device_file(true)).unwrap();
        let block = Page::default().block(&Shown { path: Some(&path), ..Shown::default() });
        let page = serde_json::to_string(&block).unwrap();
        assert!(!page.contains("s3cret") && !page.contains("0123456789abcdef"), "{page}");
        assert!(page.contains(r#""saved":true"#));
    }

    #[test]
    fn cloud_switches_leave_the_rest_of_the_file() {
        use std::os::unix::fs::PermissionsExt;
        let dir = folder("switches");
        let path = dir.0.join("devices.json");
        store::save(&path, &device_file(true)).unwrap();
        let page = Page::default();
        let sent =
            json!({ "client_id": "id", "secret": "", "region": "eu", "cloud_sensors": false, "startup_refresh": true });
        let (answer, started) = page.submit(Some(&path), &sent, false, None, None).unwrap();
        assert!(answer["applied"] == true && !started);
        let mut expected = device_file(true);
        expected.cloud.as_mut().unwrap().poll_sensors = false;
        assert_eq!(store::load(&path).unwrap(), expected);
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    }

    /// Puts `page` into the state left by a stopped import of `access`,
    /// matching `submit`.
    fn stopped(page: &Page, access: Access) {
        *lock(&page.state) = State { running: Some(Arc::default()), typed: Some(access), ..State::default() };
        page.stop();
    }

    /// Returns whether the page has an import in progress.
    fn running(page: &Page) -> bool {
        lock(&page.state).running.is_some()
    }

    #[test]
    fn a_stopped_account_change_can_be_applied_again() {
        let dir = folder("again");
        let path = dir.0.join("devices.json");
        let mut before = device_file(true);
        before.cloud.as_mut().unwrap().poll_sensors = false;
        store::save(&path, &before).unwrap();
        let page = Page::default();
        let other = Access {
            client_id: "other".into(),
            secret: Zeroizing::new("n3w".into()),
            region: "eu".into(),
            sensors: true,
            refresh: true,
        };
        stopped(&page, other.clone());
        let sent = json!({ "client_id": "other", "secret": "", "region": "eu", "cloud_sensors": true });
        let (answer, started) = page.submit(Some(&path), &sent, false, None, None).unwrap();
        assert!(started && answer["applied"] == true && running(&page));
        // The saved account keeps its switches until the import is done.
        page.stop();
        assert_eq!(store::load(&path).unwrap(), before);

        // Back to the saved account: nothing to fetch, and its switches apply.
        let sent = json!({ "client_id": "id", "secret": "", "region": "eu", "cloud_sensors": true });
        let (_, started) = page.submit(Some(&path), &sent, false, None, None).unwrap();
        assert!(!started && lock(&page.state).typed.is_none() && lock(&page.state).error.is_empty());
        assert_eq!(store::load(&path).unwrap(), device_file(true));
    }

    #[test]
    fn a_stopped_account_change_offers_another_try() {
        let dir = folder("retry");
        let path = dir.0.join("devices.json");
        store::save(&path, &device_file(true)).unwrap();
        let page = Page::default();
        let offered = |page: &Page| {
            let block = page.block(&Shown { path: Some(&path), ..Shown::default() });
            block.views[0].items.iter().any(|item| {
                matches!(item, Item::Buttons(Buttons { buttons }) if buttons.iter().any(|button| button.title == "Try again"))
            })
        };
        assert!(!offered(&page));
        let other = Access { client_id: "other".into(), ..Access::saved(device_file(true).cloud.as_ref().unwrap()) };
        stopped(&page, other);
        assert!(offered(&page));
        // Clicking "Try again" submits the currently shown values without
        // edits.
        let sent = json!({ "client_id": "other", "secret": "", "region": "eu" });
        let (_, started) = page.submit(Some(&path), &sent, true, None, None).unwrap();
        assert!(started && running(&page) && !offered(&page));
        assert_eq!(lock(&page.state).typed.as_ref().unwrap().client_id, "other");
        assert_eq!(store::load(&path).unwrap(), device_file(true));
    }

    #[test]
    fn applying_during_an_import_does_not_start_another() {
        let dir = folder("during");
        let path = dir.0.join("devices.json");
        store::save(&path, &device_file(true)).unwrap();
        let page = Page::default();
        let other = Access { client_id: "other".into(), ..Access::saved(device_file(true).cloud.as_ref().unwrap()) };
        *lock(&page.state) = State { running: Some(Arc::default()), typed: Some(other), ..State::default() };
        let sent = json!({ "client_id": "other", "secret": "", "region": "eu", "cloud_sensors": false });
        let (answer, started) = page.submit(Some(&path), &sent, false, None, None).unwrap();
        assert!(!started && answer["applied"] == true && running(&page));
        assert_eq!(store::load(&path).unwrap(), device_file(true));
        // Switching to another account is rejected while an import is running.
        let (answer, _) = page.submit(Some(&path), &json!({ "client_id": "third" }), false, None, None).unwrap();
        assert!(answer["errors"]["client_id"].is_string());
    }

    #[test]
    fn readings_are_chosen_per_device() {
        let household = crate::sim::household().unwrap();
        let mut file = household.file.clone();
        let fields = readings_fields(&file);
        let Some(Item::Field(field)) = fields.first() else { panic!("a choice") };
        assert_eq!(field.value, "Both");
        choose_readings(&mut file, &json!({ field.key.clone(): "Humidity" }));
        let device_id = field.key.strip_prefix(READINGS).unwrap();
        let device = file.devices.iter().find(|device| device.device_id == device_id).unwrap();
        assert_eq!(device.readings, Some(Readings::Humidity));
        // Other devices stay unset, and unknown reading values are ignored.
        assert_eq!(file.devices.iter().filter(|device| device.readings.is_some()).count(), 1);
        choose_readings(&mut file, &json!({ field.key.clone(): "Wind" }));
        assert!(matches!(&readings_fields(&file)[0], Item::Field(field) if field.value == "Humidity"));
    }

    #[test]
    fn an_import_keeps_the_secret_only_for_the_cloud() {
        let dir = folder("import");
        let path = dir.0.join("devices.json");
        let page = Page::default();
        import(&page, &path, None, false).finish(Ok(device_file(false)));
        let saved = store::load(&path).unwrap();
        assert_eq!(saved.cloud, None);
        assert_eq!(saved.devices[0].host.as_deref(), Some("10.0.0.7"));
        assert!(lock(&page.state).running.is_none() && lock(&page.state).typed.is_none());

        import(&page, &path, contents(&path).unwrap(), true).finish(Ok(device_file(false)));
        let cloud = store::load(&path).unwrap().cloud.unwrap();
        assert!(cloud.poll_sensors && !cloud.startup_refresh && cloud.secret == "s3cret");
    }

    #[test]
    fn an_import_does_not_replace_a_changed_file() {
        let dir = folder("changed");
        let path = dir.0.join("devices.json");
        let page = Page::default();
        store::save(&path, &device_file(false)).unwrap();
        let running = import(&page, &path, contents(&path).unwrap(), false);
        let mut other = device_file(false);
        other.devices[0].name = "Spots".into();
        store::save(&path, &other).unwrap();
        running.finish(Ok(device_file(false)));
        assert_eq!(store::load(&path).unwrap(), other);
        assert!(lock(&page.state).error.contains("changed during the import"));

        // Readings changed during the import do not block saving and are
        // preserved.
        let running = import(&page, &path, contents(&path).unwrap(), false);
        other.devices[0].readings = Some(Readings::Humidity);
        store::save(&path, &other).unwrap();
        running.finish(Ok(device_file(false)));
        let saved = store::load(&path).unwrap();
        assert_eq!(
            (saved.devices[0].name.as_str(), saved.devices[0].readings),
            ("Desk lamp", Some(Readings::Humidity))
        );
    }

    #[test]
    fn a_stopped_import_changes_nothing() {
        let dir = folder("stopped");
        let path = dir.0.join("devices.json");
        let page = Page::default();
        let running = import(&page, &path, None, false);
        page.stop();
        running.finish(Ok(device_file(false)));
        assert!(!path.exists());
        assert_eq!(lock(&page.state).error, "Import stopped");
    }

    #[test]
    fn known_errors_unfold_their_fixes() {
        let dir = folder("known");
        let path = dir.0.join("devices.json");
        let page = Page::default();
        import(&page, &path, None, false).finish(Err("Tuya: data center is suspended (28841107)".into()));
        let block = page.block(&Shown { path: Some(&path), ..Shown::default() });
        assert!(groups(&block).contains(&(TROUBLE_TITLE, false)));
        let footer = block.footer.unwrap();
        assert!(!footer.good && footer.text.contains(TROUBLE_TITLE), "{}", footer.text);
    }
}
