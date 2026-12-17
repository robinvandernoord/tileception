//! The smart home's page in Settings, in the page format every plugin uses
//! (`tileception://settings`): setting up a Tuya cloud project step by
//! step, importing the devices, then the devices, the cloud uses kept with
//! the Access Secret and the readings each device's history shows.
//!
//! The import runs on a thread of its own and says how far it got in the
//! page's status line; the device file it writes is picked up by the
//! watcher, which connects again.

use std::sync::Mutex;

use tileception_home::{cloud::Credentials, model::Model, store::CloudAccess};

use super::*;

/// The resource holding the page.
pub const PAGE: &str = tileception_plugin::SETTINGS;

/// Its title, which `settings` actions name.
pub const TITLE: &str = "Smart home";

/// Tuya's data centres: the value the cloud takes, and its name.
const REGIONS: &[(&str, &str)] = &[
    ("eu", "Central Europe"),
    ("we", "Western Europe"),
    ("us", "Western America"),
    ("ue", "Eastern America"),
    ("in", "India"),
    ("cn", "China"),
    ("sg", "Singapore"),
];

/// The steps of setting up a Tuya cloud project.
const GUIDE: &[&str] = &[
    "Create a free account on the Tuya IoT Platform (a developer account, separate from your Smart Life login).",
    "Open Cloud, Development and create a cloud project. Choose Smart Home as the industry and as the development \
     method, and the data centre your Smart Life account uses (Central Europe for most of Europe).",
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
        "Your app account lives in another data centre. Smart Life shows your country under Me, Settings, Account \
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

/// What an import is doing, shared with its thread.
#[derive(Default)]
pub struct Import {
    /// It runs, and is told to stop with this.
    pub running: Option<Arc<AtomicBool>>,
    /// The status line: how far it got, or how it ended.
    pub status: Option<(String, bool)>,
}

/// The import's state, as the plugin and its thread share it.
pub type Shared = Arc<Mutex<Import>>;

fn lock(shared: &Shared) -> std::sync::MutexGuard<'_, Import> {
    shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Yes or no, as the page's choices send them.
fn yes_no(key: &str, label: &str, detail: &str, chosen: bool) -> Value {
    json!({"type":"field","id":key,"label":label,"detail":detail,"value":if chosen { "yes" } else { "no" },
           "options":[{"title":"Yes","value":"yes"},{"title":"No","value":"no"}]})
}

fn tool_call(name: &str, arguments: Value) -> Value {
    json!({"type":"tool","name":name,"arguments":arguments})
}

fn note(text: &str) -> Value {
    json!({"type":"text","text":text})
}

impl HomePlugin {
    /// The page, as the device file and the import are now.
    pub(super) fn page(&mut self) -> Value {
        let file = self.path.as_ref().and_then(|path| store::load(path).ok());
        let cloud = file.as_ref().and_then(|file| file.cloud.clone());
        let running = lock(&self.import).running.is_some();
        let mut items = Vec::new();
        let account = {
            let region = cloud.as_ref().and_then(|access| {
                REGIONS.iter().find(|(region, _)| {
                    tileception_home::cloud::host(region) == tileception_home::cloud::host(&access.region)
                })
            });
            let mut fields = vec![
                note("Use the Access ID and Access Secret from your project's Overview page."),
                json!({"type":"field","id":"client_id","label":"Access ID",
                       "value":cloud.as_ref().map_or("", |access| access.client_id.as_str())}),
                json!({"type":"field","id":"secret","label":"Access Secret","secret":true,
                       "saved":cloud.as_ref().is_some_and(|access| !access.secret.is_empty()),
                       "placeholder":"From the project's Overview"}),
                json!({"type":"field","id":"region","label":"Data centre",
                       "value":region.map_or("eu", |(region, _)| *region),
                       "options":REGIONS.iter().map(|(value, title)| json!({"title":title,"value":value})).collect::<Vec<_>>()}),
                yes_no(
                    "sensors",
                    "Read cloud-only sensors",
                    "Battery sensors only report to the cloud: read them every 10 minutes. Keeps the Access \
                     Secret in the device file, readable by you only.",
                    cloud.as_ref().is_some_and(|access| access.poll_sensors),
                ),
                yes_no(
                    "refresh",
                    "Refresh devices at startup",
                    "Fetch devices, homes and rooms again when Tileception starts. Keeps the Access Secret too.",
                    cloud.as_ref().is_some_and(|access| access.startup_refresh),
                ),
            ];
            let button = if running {
                json!({"title":"Stop","enabled":true,"action":tool_call("stop", json!({}))})
            } else {
                let title = if file.is_some() { "Refresh devices" } else { "Connect" };
                json!({"title":title,"primary":true,"enabled":true,"action":tool_call("connect", json!({}))})
            };
            fields.push(json!({"type":"buttons","buttons":[button]}));
            fields
        };
        match &file {
            None => {
                let mut guide = vec![note(
                    "Devices are controlled on your own network; a free Tuya project is needed once, for their keys.",
                )];
                guide.extend(GUIDE.iter().enumerate().map(|(step, text)| note(&format!("{}. {text}", step + 1))));
                guide.push(json!({"type":"buttons","buttons":[
                    {"title":"Open Tuya IoT Platform","enabled":true,"action":{"type":"open","target":"https://iot.tuya.com"}}]}));
                items.push(json!({"type":"group","title":"1. Create a Tuya cloud project","items":guide}));
                items.push(json!({"type":"group","title":"2. Connect your Tuya account","items":account}));
            }
            Some(file) => {
                let snapshot = self.snapshot();
                let mut devices: Vec<Value> = if snapshot.is_empty() {
                    file.devices
                        .iter()
                        .map(|device| {
                            let place = [device.home.clone(), device.room.clone()]
                                .into_iter()
                                .flatten()
                                .collect::<Vec<_>>()
                                .join(", ");
                            json!({"type":"row","id":device.device_id,"title":device.name,"detail":place,
                                   "value":"Not connected","enabled":true})
                        })
                        .collect()
                } else {
                    snapshot
                        .iter()
                        .map(|device| {
                            let place = [device.home.clone(), device.room.clone()]
                                .into_iter()
                                .flatten()
                                .collect::<Vec<_>>()
                                .join(", ");
                            json!({"type":"row","id":device.device_id,"title":device.name,"detail":place,
                                   "value":device_detail(device),"dim":!reachable(device),"enabled":true})
                        })
                        .collect()
                };
                if devices.is_empty() {
                    devices.push(note("The device file has no devices. Refresh them below."));
                }
                items.push(json!({"type":"group","title":"Devices","items":devices}));
                let readings: Vec<Value> = file
                    .devices
                    .iter()
                    .filter(|device| !Model::for_entry(device).reports().choices().is_empty())
                    .map(|device| {
                        let shown = device.readings.unwrap_or(Readings::Both);
                        let key = format!("readings:{}", device.device_id);
                        json!({"type":"field","id":key,"label":device.name,"value":shown.label(),
                               "options":Readings::ALL.iter().map(|readings| json!({"title":readings.label()})).collect::<Vec<_>>(),
                               "submit":{"title":"Show","enabled":true,
                                         "action":tool_call("readings", json!({"device":device.device_id}))}})
                    })
                    .collect();
                if !readings.is_empty() {
                    let mut history = vec![note(
                        "Which 6-hour history graph to show for devices that report both temperature and humidity.",
                    )];
                    history.extend(readings);
                    items.push(json!({"type":"group","title":"History","items":history}));
                }
                if let Some(access) = &cloud {
                    let switch = |key: &str, title: &str, detail: &str, lit: bool| {
                        json!({"type":"row","id":key,"title":title,"detail":detail,"enabled":!running,
                               "switch":{"on":lit,"action":tool_call("cloud_use", json!({"use":key}))}})
                    };
                    items.push(json!({"type":"group","title":"Cloud","items":[
                        switch("sensors", "Read cloud-only sensors", "Every 10 minutes", access.poll_sensors),
                        switch("startup", "Refresh devices at startup", "Devices, homes and rooms", access.startup_refresh),
                    ]}));
                }
                items.push(json!({"type":"group","title":"Refresh devices","items":account}));
            }
        }
        let trouble: Vec<Value> =
            TROUBLE.iter().map(|(problem, fix)| json!({"type":"text","text":format!("{problem}: {fix}")})).collect();
        items.push(json!({"type":"group","title":"Something went wrong?","items":trouble}));
        let (status, good) = lock(&self.import).status.clone().unwrap_or_else(|| self.page_status(file.as_ref()));
        json!({"title":TITLE,"icon":"glyph:home","summary":"Tuya lights, plugs and air conditioners on your network",
               "views":[{"title":"Smart home","items":items}],
               "footer":{"text":status,"good":good}})
    }

    /// The status line without an import: whether the devices answer.
    fn page_status(&self, file: Option<&DeviceFile>) -> (String, bool) {
        if file.is_none() {
            return ("Not set up yet: follow the steps below.".into(), false);
        }
        if let Some(problem) = self.problem {
            return (problem.text().into(), false);
        }
        let devices = self.snapshot();
        let online = devices.iter().filter(|device| reachable(device)).count();
        (format!("{} devices; {online} online.", devices.len()), true)
    }

    /// Imports the devices with the page's credentials, in the background.
    pub(super) fn start_import(&mut self, arguments: &Value) -> Result<Value, String> {
        let text = |key: &str| arguments[key].as_str().unwrap_or_default().trim().to_string();
        if lock(&self.import).running.is_some() {
            return Ok(json!({"status":"Already importing."}));
        }
        let path = self.path.clone().ok_or("No config directory for the device file")?;
        let stored = store::load(&path).ok().and_then(|file| file.cloud);
        let client_id = text("client_id");
        let secret = match text("secret") {
            secret if !secret.is_empty() => zeroize::Zeroizing::new(secret),
            _ => match stored.as_ref().filter(|access| !access.secret.is_empty()) {
                Some(access) => zeroize::Zeroizing::new(access.secret.clone()),
                None => zeroize::Zeroizing::new(String::new()),
            },
        };
        let mut errors = serde_json::Map::new();
        if client_id.is_empty() {
            errors.insert("client_id".into(), json!("Enter the Access ID from your Tuya project."));
        }
        if secret.is_empty() {
            errors.insert("secret".into(), json!("Enter the Access Secret from your Tuya project."));
        }
        let region = text("region");
        if tileception_home::cloud::host(&region).is_none() {
            errors.insert("region".into(), json!("Choose your project's data centre."));
        }
        if !errors.is_empty() {
            return Ok(json!({"errors":errors,"status":"Nothing imported: check the fields.","good":false}));
        }
        let (sensors, refresh) = (text("sensors") == "yes", text("refresh") == "yes");
        // While connected, the running connection's discovery has the
        // addresses; scanning now would compete with it.
        let heard = self.service.as_ref().map(HomeService::discovered);
        let before = std::fs::read(&path).ok();
        let cancelled = Arc::new(AtomicBool::new(false));
        {
            let mut import = lock(&self.import);
            import.running = Some(cancelled.clone());
            import.status = Some(("Connecting to Tuya\u{2026}".into(), true));
        }
        let shared = self.import.clone();
        let notifier = self.notifier.clone();
        let tell = move |status: (String, bool), done: bool| {
            let mut import = lock(&shared);
            import.status = Some(status);
            if done {
                import.running = None;
            }
            drop(import);
            if let Some(notifier) = &notifier {
                notifier.changed(PAGE);
            }
        };
        let started = std::thread::Builder::new().name("home-import".into()).spawn(move || {
            let result = (|| {
                let credentials =
                    Credentials { client_id: client_id.clone(), secret: secret.clone(), region: region.clone() };
                let mut file = crate::cli::import_devices(&path, credentials, heard.is_none(), &mut |progress| {
                    if !cancelled.load(Ordering::Relaxed) {
                        tell((progress.to_string(), true), false);
                    }
                })?;
                if cancelled.load(Ordering::Relaxed) {
                    return Err("Stopped.".to_string());
                }
                for (device_id, host, version) in heard.unwrap_or_default() {
                    if let Some(device) = file.devices.iter_mut().find(|device| device.device_id == device_id) {
                        device.host = Some(host.to_string());
                        device.version = version.map(|version| version.as_str().to_string());
                    }
                }
                if sensors || refresh {
                    file.cloud = Some(CloudAccess {
                        client_id,
                        region,
                        secret: secret.to_string(),
                        poll_sensors: sensors,
                        startup_refresh: refresh,
                    });
                }
                if std::fs::read(&path).ok() != before {
                    return Err("The device file changed while importing. Import again to use the new file.".into());
                }
                store::save(&path, &file)?;
                Ok(file.devices.len())
            })();
            match result {
                Ok(count) => tell((format!("Imported {count} devices."), true), true),
                Err(error) => {
                    // Problems with the Tuya project have known fixes below.
                    let known = ["28841107", "data center", "permission", "inconsisten", "no devices are linked"];
                    let lower = error.to_lowercase();
                    let error = if known.iter().any(|clue| lower.contains(clue)) {
                        format!("{error}. See Something went wrong? below for how to fix this.")
                    } else {
                        error
                    };
                    tell((error, false), true);
                }
            }
        });
        if let Err(error) = started {
            lock(&self.import).running = None;
            return Err(format!("Could not start the import: {error}"));
        }
        Ok(json!({"status":"Connecting to Tuya\u{2026}"}))
    }

    /// Stops a running import.
    pub(super) fn stop_import(&mut self) -> Value {
        let mut import = lock(&self.import);
        if let Some(cancelled) = import.running.take() {
            cancelled.store(true, Ordering::Relaxed);
            import.status = Some(("Stopped.".into(), false));
        }
        json!({})
    }

    /// Switches one use of the saved cloud access: `sensors` or `startup`.
    pub(super) fn cloud_use(&mut self, arguments: &Value) -> Result<Value, String> {
        let sensors = arguments["use"] == "sensors";
        let path = self.path.clone().ok_or("No config directory for the device file")?;
        let now = crate::cli::switch_cloud_use(&path, sensors)?;
        let what = if sensors { "Reading cloud sensors" } else { "Refreshing at startup" };
        if let Some(notifier) = &self.notifier {
            notifier.changed(PAGE);
        }
        Ok(json!({"status":format!("{what} is {}.", if now { "on" } else { "off" })}))
    }

    /// Chooses the readings a device's history shows, in the device file.
    pub(super) fn choose_readings(&mut self, arguments: &Value) -> Result<Value, String> {
        let device_id = arguments["device"].as_str().ok_or("Which device?")?;
        let chosen = arguments[format!("readings:{device_id}")].as_str().unwrap_or("Both");
        let readings =
            *Readings::ALL.iter().find(|readings| readings.label() == chosen).ok_or("No such choice of readings")?;
        let path = self.path.clone().ok_or("No config directory for the device file")?;
        let mut file = store::load(&path)?;
        let entry = file
            .devices
            .iter_mut()
            .find(|entry| entry.device_id == device_id)
            .ok_or("That device is no longer in the device file")?;
        // Both is what an unset choice shows.
        entry.readings = (readings != Readings::Both).then_some(readings);
        let name = entry.name.clone();
        store::save(&path, &file)?;
        self.follow_file();
        Ok(json!({"status":format!("{name}: {} in the history", readings.label().to_lowercase())}))
    }
}

/// The page's tools, for `tools/list`.
pub(super) fn tools() -> Vec<Value> {
    vec![
        tool("connect", "Import the smart home devices from Tuya's cloud", &["client_id", "region"]),
        tool("stop", "Stop importing the smart home devices", &[]),
        tool("readings", "Choose the readings a device's history shows", &["device"]),
        tool("cloud_use", "Switch reading cloud sensors or refreshing at startup", &["use"]),
    ]
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test assertions")]
mod tests {
    use super::*;

    fn items(page: &Value) -> Vec<String> {
        page["views"][0]["items"].as_array().unwrap().iter().map(|item| item["title"].to_string()).collect()
    }

    #[test]
    fn without_devices_the_page_sets_up() {
        let dir = std::env::temp_dir().join(format!("tileception-home-page-{}", std::process::id()));
        let path = dir.join("none.json");
        let mut plugin = HomePlugin::new(&["--devices".into(), path.display().to_string()]).unwrap();
        let page = plugin.page();
        assert_eq!(page["title"], TITLE);
        assert_eq!(
            items(&page),
            ["\"1. Create a Tuya cloud project\"", "\"2. Connect your Tuya account\"", "\"Something went wrong?\""]
        );
        assert_eq!(page["footer"]["good"], false);
        // The page parses as a page.
        let block: tileception_plugin::block::Block = serde_json::from_value(page).unwrap();
        assert_eq!(block.title, TITLE);
    }

    #[test]
    fn the_import_says_what_is_missing() {
        let dir = std::env::temp_dir().join(format!("tileception-home-missing-{}", std::process::id()));
        let path = dir.join("none.json");
        let mut plugin = HomePlugin::new(&["--devices".into(), path.display().to_string()]).unwrap();
        let answer = plugin.start_import(&json!({"client_id":"","secret":"","region":"xx"})).unwrap();
        let errors = answer["errors"].as_object().unwrap();
        assert!(errors.contains_key("client_id") && errors.contains_key("secret") && errors.contains_key("region"));
        assert_eq!(answer["good"], false);
        assert!(lock(&plugin.import).running.is_none());
    }

    #[test]
    fn readings_are_chosen_in_the_device_file() {
        let (mut plugin, household) = super::super::tests::simulated();
        let page = plugin.page();
        assert!(items(&page).contains(&"\"Devices\"".to_string()));
        let both = household
            .file
            .devices
            .iter()
            .find(|device| !Model::for_entry(device).reports().choices().is_empty())
            .unwrap();
        let key = format!("readings:{}", both.device_id);
        plugin.choose_readings(&json!({"device":both.device_id, key: "Humidity"})).unwrap();
        let file = store::load(plugin.path.as_ref().unwrap()).unwrap();
        let saved = file.devices.iter().find(|device| device.device_id == both.device_id).unwrap();
        assert_eq!(saved.readings, Some(Readings::Humidity));
    }
}
