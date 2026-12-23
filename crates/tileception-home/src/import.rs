//! Fetching the devices from the Tuya cloud into the device file, for the
//! command line and the Settings page.

use std::{path::Path, time::Duration};

use crate::store;

/// Fetch inventory and merge discovered or cached LAN addresses. Callers
/// decide whether to retain credentials and when to save the result.
pub fn import_devices(
    file: &Path,
    credentials: crate::cloud::Credentials,
    scan: bool,
    progress: &mut dyn FnMut(&str),
) -> Result<store::DeviceFile, String> {
    let mut imported = crate::cloud::import(credentials, progress)?;
    let heard = if scan {
        progress("Looking for devices on this network (15 seconds)...");
        crate::discovery::scan(Duration::from_secs(15))
    } else {
        progress("Using discovery from the running connection...");
        Vec::new()
    };
    let previous = store::load(file).ok();
    for device in &mut imported.devices {
        let found = heard.iter().find(|(device_id, ..)| *device_id == device.device_id);
        let earlier =
            previous.as_ref().and_then(|old| old.devices.iter().find(|old| old.device_id == device.device_id));
        if let Some((_, host, version)) = found {
            device.host = Some(host.to_string());
            device.version = version.map(|version| version.as_str().to_string());
        } else if let Some(earlier) = earlier {
            device.host = earlier.host.clone();
            device.version = earlier.version.clone();
        }
    }
    if let Some(previous) = &previous {
        imported.keep_choices(previous);
    }
    Ok(imported)
}
