//! The device file the cloud import writes: one entry per device with its
//! local key, room and data point mapping. It holds secrets, so it is
//! written readable by its owner only, and kept outside the config
//! directory, which may be shared between computers.

use std::{
    collections::BTreeMap,
    io::Write,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

/// The file name, under Tileception's private directory.
pub const FILE_NAME: &str = "home-devices.json";

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DeviceFile {
    /// Where the devices came from, for messages: "tuya" or "simulated".
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub devices: Vec<DeviceEntry>,
    /// Credentials retained at import for startup inventory refresh,
    /// cloud-only sensor readings, or both.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloud: Option<CloudAccess>,
}

/// The Tuya project's credentials and the independent uses allowed at import.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CloudAccess {
    pub client_id: String,
    pub region: String,
    pub secret: String,
    /// Older files retained credentials for sensor polling.
    #[serde(default = "enabled")]
    pub poll_sensors: bool,
    #[serde(default = "enabled")]
    pub startup_refresh: bool,
}

fn enabled() -> bool {
    true
}

impl std::fmt::Debug for CloudAccess {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CloudAccess")
            .field("client_id", &self.client_id)
            .field("region", &self.region)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DeviceEntry {
    #[serde(rename = "id")]
    pub device_id: String,
    pub name: String,
    /// The Tuya home (a place, such as a house or an office) it belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub room: Option<String>,
    /// Tuya's category code: `dj` for lights, `kt` for air conditioners...
    #[serde(default)]
    pub category: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub product: String,
    /// The local key: 16 characters.
    #[serde(default)]
    pub key: String,
    /// The last known address; announcements on the LAN update it.
    #[serde(rename = "ip", default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// Only for simulated devices: Tuya devices listen on 6668.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    /// "3.3", "3.4" or "3.5"; announcements fill it in when missing.
    /// 3.4 negotiates a session key for AES-128-ECB and HMAC-SHA256 framing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// A device behind a gateway: the gateway's id and this device's node id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<String>,
    /// Data points by number.
    #[serde(default)]
    pub mapping: BTreeMap<String, DataPoint>,
    /// Which readings its history shows, chosen in Settings; unset shows
    /// every reading it reports. Kept across imports and refreshes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub readings: Option<Readings>,
}

/// The readings chosen for a device's history, for one that reports both
/// temperature and humidity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Readings {
    Temperature,
    Humidity,
    Both,
}

impl Readings {
    pub const ALL: [Readings; 3] = [Readings::Temperature, Readings::Humidity, Readings::Both];

    pub fn label(self) -> &'static str {
        match self {
            Readings::Temperature => "Temperature",
            Readings::Humidity => "Humidity",
            Readings::Both => "Both",
        }
    }
}

impl DeviceFile {
    /// Carries what is kept locally over from an earlier file to a freshly
    /// fetched one: the readings chosen for each device's history.
    pub fn keep_choices(&mut self, earlier: &DeviceFile) {
        for device in &mut self.devices {
            if let Some(old) = earlier.devices.iter().find(|old| old.device_id == device.device_id) {
                device.readings = old.readings;
            }
        }
    }

    /// The file without the readings chosen in Settings: whether two files
    /// differ in more than those choices.
    pub fn without_choices(&self) -> DeviceFile {
        let mut file = self.clone();
        for device in &mut file.devices {
            device.readings = None;
        }
        file
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DataPoint {
    /// Tuya's standard code, such as `switch_led` or `temp_set`.
    pub code: String,
    /// `Boolean`, `Integer`, `Enum`, `String` or `Json`.
    #[serde(rename = "type", default)]
    pub kind: String,
    /// For integers `min`, `max`, `scale`, `step` and `unit`; for enums `range`.
    #[serde(default)]
    pub values: serde_json::Value,
}

/// Where the device file lives: `$XDG_DATA_HOME/tileception/private` or
/// `~/.local/share/tileception/private`, which holds what must stay on this
/// computer. While a file from before is still in the config directory and
/// could not be moved (see `migrate`), that one is used.
pub fn default_path() -> Option<PathBuf> {
    resolve(None)
}

/// The device file for a `[home] devices` setting. The old default place,
/// which the default config used to show, means the default: the file was
/// moved from there at startup (`migrate`), and everything that reads it
/// must look in the same place.
pub fn resolve(configured: Option<PathBuf>) -> Option<PathBuf> {
    resolve_in(configured, legacy_path(), private_path())
}

fn resolve_in(configured: Option<PathBuf>, legacy: Option<PathBuf>, private: Option<PathBuf>) -> Option<PathBuf> {
    match configured {
        Some(path) if Some(&path) != legacy.as_ref() => Some(path),
        _ => {
            let private = private?;
            match legacy {
                Some(legacy) if !private.exists() && legacy.exists() => Some(legacy),
                _ => Some(private),
            }
        }
    }
}

fn private_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_DATA_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")))?;
    Some(base.join("tileception/private").join(FILE_NAME))
}

/// Where the device file lived before: beside `config.toml`, which is
/// meant to be shared between computers.
fn legacy_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    Some(base.join("tileception").join(FILE_NAME))
}

/// What `migrate` did with a device file in the old place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Migration {
    /// Nothing was there.
    Nothing,
    /// It is in the new place now and gone from the old one.
    Moved,
    /// It is in the new place, and the old one stays: it is a link, most
    /// likely into a folder shared with other computers, or it could not be
    /// removed.
    Copied(String),
    /// Both places have one. The new place is used and the old one left.
    Both,
    /// It could not be read or written; the old place stays in use.
    Failed(String),
}

impl Migration {
    /// One line for the log, when there is something to say.
    pub fn describe(&self, old: &Path, new: &Path) -> Option<String> {
        let (old, new) = (old.display(), new.display());
        match self {
            Migration::Nothing => None,
            Migration::Moved => Some(format!("moved the smart home devices and their keys from {old} to {new}")),
            Migration::Copied(why) => Some(format!(
                "copied the smart home devices and their keys from {old} to {new}; the old file is no longer \
                 read and holds device keys, but was left because {why}: remove it"
            )),
            Migration::Both => Some(format!(
                "the smart home devices are read from {new}; {old} is from before, is no longer read and \
                 holds device keys: remove it"
            )),
            Migration::Failed(error) => {
                Some(format!("could not move the smart home devices from {old} to {new} ({error}); still using {old}"))
            }
        }
    }

    /// Whether the user has something to do or to know is wrong.
    pub fn needs_attention(&self) -> bool {
        matches!(self, Migration::Copied(_) | Migration::Both | Migration::Failed(_))
    }
}

/// Moves a device file from the config directory to the private one, once.
/// Returns what happened and the two places.
pub fn migrate_default() -> Option<(Migration, PathBuf, PathBuf)> {
    let (old, new) = (legacy_path()?, private_path()?);
    Some((migrate(&old, &new), old, new))
}

/// Moves the device file at `old` to `new`, readable by its owner only.
/// Safe to run at every start and from several processes: the new file
/// appears whole or not at all, the old one is removed only once the new
/// one is there, and a file already at `new` is never replaced. A link is
/// copied instead of moved: its target may be shared with computers that
/// still read it there.
pub fn migrate(old: &Path, new: &Path) -> Migration {
    let Ok(metadata) = std::fs::symlink_metadata(old) else { return Migration::Nothing };
    if new.exists() {
        return finish_link(old, new);
    }
    place(old, new, &metadata)
}

/// `migrate` once it found no file at `new`. One may appear there at any
/// moment, and is never replaced.
fn place(old: &Path, new: &Path, metadata: &std::fs::Metadata) -> Migration {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
    let private = std::fs::Permissions::from_mode(0o600);
    let made =
        match new.parent().filter(|dir| !dir.exists()) {
            Some(dir) => dir.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| {
                match std::fs::DirBuilder::new().mode(0o700).create(dir) {
                    Err(error) if error.kind() != std::io::ErrorKind::AlreadyExists => Err(error),
                    _ => Ok(()),
                }
            }),
            None => Ok(()),
        };
    if let Err(error) = made {
        return Migration::Failed(error.to_string());
    }
    if !metadata.is_file() && !metadata.file_type().is_symlink() {
        return Migration::Failed("it is not a file".into());
    }
    let linked = metadata.file_type().is_symlink()
        || old
            .parent()
            .and_then(|dir| std::fs::symlink_metadata(dir).ok())
            .is_some_and(|dir| dir.file_type().is_symlink());
    // The same file system: a second name for the file, which fails
    // rather than replace a file put there since the check above (by an
    // import, say); then the old name goes.
    if !linked {
        match std::fs::hard_link(old, new) {
            Ok(()) => {
                if let Err(error) = std::fs::set_permissions(new, private) {
                    return Migration::Copied(format!("its permissions could not be set ({error})"));
                }
                return finish_link(old, new);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => return Migration::Both,
            // Another file system, or one without links: copied below.
            Err(_) => {}
        }
    }
    let content = match std::fs::read(old) {
        Ok(content) => content,
        // Another process moved it meanwhile.
        Err(_) if std::fs::symlink_metadata(old).is_err() && new.exists() => return Migration::Nothing,
        Err(error) => return Migration::Failed(error.to_string()),
    };
    let partial = new.with_extension(format!("json.moving-{}", std::process::id()));
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&partial)
        .and_then(|mut out| out.write_all(&content).and_then(|()| out.sync_all()))
        // Not over a file another process put there meanwhile.
        .and_then(|()| std::fs::hard_link(&partial, new));
    let _ = std::fs::remove_file(&partial);
    match written {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists && new.exists() => return Migration::Both,
        Err(error) => return Migration::Failed(error.to_string()),
    }
    if linked {
        return Migration::Copied("it is a link, perhaps into a folder shared with other computers".into());
    }
    match std::fs::remove_file(old) {
        Ok(()) => Migration::Moved,
        Err(error) => Migration::Copied(format!("it could not be removed ({error})")),
    }
}

/// Both places have a file. When they are one file under two names, as a
/// move stopped between linking and removing leaves it, the old name goes.
fn finish_link(old: &Path, new: &Path) -> Migration {
    use std::os::unix::fs::MetadataExt;
    let same = match (std::fs::symlink_metadata(old), std::fs::metadata(new)) {
        (Ok(old), Ok(new)) => old.is_file() && (old.dev(), old.ino()) == (new.dev(), new.ino()),
        _ => false,
    };
    if !same {
        return Migration::Both;
    }
    match std::fs::remove_file(old) {
        Ok(()) => Migration::Moved,
        Err(error) => Migration::Copied(format!("it could not be removed ({error})")),
    }
}

pub fn load(path: &Path) -> Result<DeviceFile, String> {
    let text = std::fs::read_to_string(path).map_err(|err| format!("{}: {err}", path.display()))?;
    serde_json::from_str(&text).map_err(|err| format!("{}: {err}", path.display()))
}

/// Writes the file readable by its owner only, replacing it in one step.
pub fn save(path: &Path, file: &DeviceFile) -> Result<(), String> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    if let Some(parent) = path.parent().filter(|parent| !parent.exists()) {
        // A folder made for the file is for its owner only too.
        use std::os::unix::fs::DirBuilderExt;
        parent
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| match std::fs::DirBuilder::new().mode(0o700).create(parent) {
                Err(error) if error.kind() != std::io::ErrorKind::AlreadyExists => Err(error),
                _ => Ok(()),
            })
            .map_err(|err| format!("{}: {err}", parent.display()))?;
    }
    let text = serde_json::to_string_pretty(file).map_err(|err| err.to_string())?;
    let partial = path.with_extension("json.partial");
    let mut out = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&partial)
        .map_err(|err| format!("{}: {err}", partial.display()))?;
    // An older partial file may have looser permissions.
    std::fs::set_permissions(&partial, std::fs::Permissions::from_mode(0o600))
        .map_err(|err| format!("{}: {err}", partial.display()))?;
    out.write_all(text.as_bytes())
        .and_then(|()| out.sync_all())
        .map_err(|err| format!("{}: {err}", partial.display()))?;
    std::fs::rename(&partial, path).map_err(|err| format!("{}: {err}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_files_are_private_and_load_back() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("tileception-home-store-{}", std::process::id()));
        let path = dir.join(FILE_NAME);
        let file = DeviceFile {
            source: "simulated".into(),
            devices: vec![DeviceEntry {
                device_id: "abc".into(),
                name: "Desk lamp".into(),
                room: Some("Office".into()),
                category: "dj".into(),
                key: "0123456789abcdef".into(),
                ..Default::default()
            }],
            cloud: None,
        };
        save(&path, &file).expect("saved");
        let mode = std::fs::metadata(&path).expect("exists").permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(load(&path).expect("loads"), file);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A folder with the old place and the new one in it.
    fn places(name: &str) -> (PathBuf, PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("tileception-home-migrate-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("config/tileception")).expect("config dir");
        let old = dir.join("config/tileception").join(FILE_NAME);
        let new = dir.join("data/tileception/private").join(FILE_NAME);
        (dir, old, new)
    }

    fn mode(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).expect("exists").permissions().mode() & 0o777
    }

    #[test]
    fn an_old_device_file_moves_to_the_private_folder_once() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, old, new) = places("move");
        assert_eq!(migrate(&old, &new), Migration::Nothing, "nothing to move");
        assert!(!new.exists() && !new.parent().expect("parent").exists(), "and nothing made");

        let file = DeviceFile { source: "simulated".into(), ..Default::default() };
        save(&old, &file).expect("saved");
        std::fs::set_permissions(&old, std::fs::Permissions::from_mode(0o644)).expect("opened up");
        assert_eq!(migrate(&old, &new), Migration::Moved);
        assert!(!old.exists(), "gone from the config directory");
        assert_eq!(load(&new).expect("loads"), file);
        assert_eq!(mode(&new), 0o600);
        assert_eq!(mode(new.parent().expect("parent")), 0o700);
        assert!(Migration::Moved.describe(&old, &new).expect("logged").contains("moved"));

        // Again, with only the new file: nothing to do, and nothing changes.
        assert_eq!(migrate(&old, &new), Migration::Nothing);
        assert_eq!(load(&new).expect("loads"), file);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_device_file_written_during_the_move_is_never_replaced() {
        // An import writes the new place after `migrate` found it empty.
        let (dir, old, new) = places("race");
        std::fs::write(&old, "{\"source\": \"simulated\"}").expect("written");
        let newer = DeviceFile { source: "tuya".into(), ..Default::default() };
        save(&new, &newer).expect("saved");
        let metadata = std::fs::symlink_metadata(&old).expect("there");
        assert_eq!(place(&old, &new, &metadata), Migration::Both);
        assert_eq!(load(&new).expect("loads"), newer, "the import's file stays");
        assert_eq!(std::fs::read_to_string(&old).expect("kept"), "{\"source\": \"simulated\"}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_move_stopped_after_linking_is_finished() {
        let (dir, old, new) = places("linked-twice");
        std::fs::write(&old, "{\"source\": \"simulated\"}").expect("written");
        std::fs::create_dir_all(new.parent().expect("parent")).expect("made");
        std::fs::hard_link(&old, &new).expect("linked");
        assert_eq!(migrate(&old, &new), Migration::Moved);
        assert!(!old.exists() && new.exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_old_default_place_in_the_setting_means_the_default() {
        let (dir, old, new) = places("resolve");
        let resolve = |configured: Option<&Path>| {
            resolve_in(configured.map(Path::to_path_buf), Some(old.clone()), Some(new.clone()))
        };
        // The old default config showed this path: it is read where it moved.
        assert_eq!(resolve(Some(&old)), Some(new.clone()));
        assert_eq!(resolve(None), Some(new.clone()));
        let elsewhere = dir.join("mine/devices.json");
        assert_eq!(resolve(Some(&elsewhere)), Some(elsewhere.clone()), "a place of your own stays");
        // While the old file could not be moved, it is read where it is.
        std::fs::write(&old, "{}").expect("written");
        assert_eq!(resolve(Some(&old)), Some(old.clone()));
        assert_eq!(resolve(None), Some(old.clone()));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_device_file_in_the_new_place_is_never_replaced() {
        let (dir, old, new) = places("both");
        let newer = DeviceFile { source: "tuya".into(), ..Default::default() };
        save(&new, &newer).expect("saved");
        std::fs::write(&old, "{\"source\": \"simulated\"}").expect("written");
        assert_eq!(migrate(&old, &new), Migration::Both);
        assert_eq!(load(&new).expect("loads"), newer);
        assert_eq!(std::fs::read_to_string(&old).expect("kept"), "{\"source\": \"simulated\"}");
        assert!(Migration::Both.needs_attention());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_linked_device_file_is_copied_and_left_for_the_other_computers() {
        let (dir, old, new) = places("link");
        let shared = dir.join("dotfiles").join(FILE_NAME);
        let file = DeviceFile { source: "tuya".into(), ..Default::default() };
        save(&shared, &file).expect("saved");
        std::os::unix::fs::symlink(&shared, &old).expect("linked");
        assert!(matches!(migrate(&old, &new), Migration::Copied(_)));
        assert_eq!(load(&new).expect("loads"), file);
        assert_eq!(mode(&new), 0o600);
        assert!(std::fs::symlink_metadata(&new).expect("exists").is_file(), "a file of its own, not the link");
        assert_eq!(load(&shared).expect("still there"), file);
        assert!(std::fs::symlink_metadata(&old).expect("still there").file_type().is_symlink());
        // From then on the new one is used and the link left alone.
        assert_eq!(migrate(&old, &new), Migration::Both);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_device_file_that_cannot_be_read_stays_where_it_is() {
        let (dir, old, new) = places("unreadable");
        // A link to nothing: there, but not readable (also as root).
        std::os::unix::fs::symlink(dir.join("missing"), &old).expect("linked");
        let result = migrate(&old, &new);
        assert!(matches!(result, Migration::Failed(_)), "{result:?}");
        assert!(!new.exists());
        assert!(std::fs::symlink_metadata(&old).is_ok(), "the old one is left");
        assert!(result.describe(&old, &new).expect("logged").contains("still using"));
        // A folder by that name is not moved either.
        std::fs::remove_file(&old).expect("removed");
        std::fs::create_dir_all(&old).expect("folder");
        assert!(matches!(migrate(&old, &new), Migration::Failed(_)));
        assert!(old.is_dir() && !new.exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn chosen_readings_are_kept_across_imports() {
        let entry = |device_id: &str, readings| DeviceEntry {
            device_id: device_id.into(),
            name: device_id.into(),
            category: "wsdcg".into(),
            readings,
            ..Default::default()
        };
        let earlier = DeviceFile {
            devices: vec![entry("a", Some(Readings::Humidity)), entry("gone", Some(Readings::Temperature))],
            ..Default::default()
        };
        // An entry without a choice does not write one.
        let text = serde_json::to_string(&earlier).expect("serialized");
        assert!(text.contains(r#""readings":"humidity""#), "{text}");
        assert_eq!(serde_json::to_value(entry("b", None)).expect("serialized").get("readings"), None);

        let mut fetched = DeviceFile { devices: vec![entry("a", None), entry("b", None)], ..Default::default() };
        fetched.keep_choices(&earlier);
        assert_eq!(fetched.devices[0].readings, Some(Readings::Humidity));
        assert_eq!(fetched.devices[1].readings, None);
        // Files that differ only in the choices are the same inventory.
        assert_eq!(
            fetched.without_choices(),
            DeviceFile { devices: vec![entry("a", None), entry("b", None)], ..Default::default() }
        );
        assert_ne!(fetched, fetched.without_choices());
    }
}
