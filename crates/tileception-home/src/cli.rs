//! Command-line interface: serving the plugin, importing and listing devices,
//! and simulating devices for testing.

use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use crate::{
    HomeService, Kind, Options, Reach,
    import::import_devices,
    plugin::{HomePlugin, device_detail},
    server, store,
};

pub const CLI_USAGE: &str = "\
Usage: tileception-home <command>

  serve       run the plugin on stdin and stdout; Tileception starts this
              itself (--devices PATH)
  import      fetch your Tuya devices (names, rooms, local keys) from the
              Tuya IoT Platform once; afterwards they are controlled on the
              LAN only. Asks for the project's Access ID, data centre and
              Access Secret. Options: --client-id ID, --region eu|we|us|ue|in|cn|sg,
              --secret-file PATH, --cloud-sensors / --no-cloud-sensors,
              --startup-refresh / --no-startup-refresh,
              --file PATH
  status      connect to the imported devices for a few seconds and list them
              (--file PATH)
  simulate    start simulated devices on localhost and write a device file
              for them (--file PATH); runs until interrupted
";

/// Runs the command in `args`.
pub fn run(args: &[String]) -> Result<(), String> {
    let flag = |name: &str| args.iter().position(|arg| arg == name).and_then(|index| args.get(index + 1)).cloned();
    let has = |name: &str| args.iter().any(|arg| arg == name);
    let file = || {
        flag("--file")
            .map(PathBuf::from)
            .or_else(store::default_path)
            .ok_or_else(|| "could not find the config directory".to_string())
    };
    match args.first().map(String::as_str) {
        Some("serve") => server::serve(&mut HomePlugin::new(flag("--devices").as_deref())),
        Some("import") => import(
            &file()?,
            flag("--client-id"),
            flag("--region"),
            flag("--secret-file"),
            match () {
                _ if has("--cloud-sensors") => Some(true),
                _ if has("--no-cloud-sensors") => Some(false),
                _ => None,
            },
            match () {
                _ if has("--startup-refresh") => Some(true),
                _ if has("--no-startup-refresh") => Some(false),
                _ => None,
            },
        ),
        Some("status") => status(&file()?),
        Some("simulate") => simulate(&file()?),
        Some("--version") => {
            println!("tileception-home {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        None | Some("-h" | "--help" | "help") => {
            print!("{CLI_USAGE}");
            Ok(())
        }
        Some(other) => Err(format!("unknown command {other:?}\n\n{CLI_USAGE}")),
    }
}

fn ask(question: &str) -> Result<String, String> {
    use std::io::Write;
    print!("{question}");
    std::io::stdout().flush().map_err(|err| err.to_string())?;
    let mut line = String::new();
    std::io::stdin().read_line(&mut line).map_err(|err| err.to_string())?;
    Ok(line.trim().to_string())
}

/// Reads a line while printing `*` for each character typed: disables terminal
/// echo and reads keys immediately, supports Backspace, Ctrl+U and Ctrl+C, and
/// always restores the terminal settings. Without a terminal (piped input),
/// reads a plain line.
fn ask_hidden(question: &str) -> Result<zeroize::Zeroizing<String>, String> {
    use std::io::{Read, Write};
    let stty = |arguments: &[&str]| {
        std::process::Command::new("stty")
            .args(arguments)
            .stdin(std::process::Stdio::inherit())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()
            .filter(|output| output.status.success())
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
    };
    let Some(saved) = stty(&["-g"]) else {
        return ask(question).map(zeroize::Zeroizing::new);
    };
    if stty(&["-echo", "-icanon", "-isig", "min", "1"]).is_none() {
        return ask(question).map(zeroize::Zeroizing::new);
    }
    let mut out = std::io::stdout();
    let mut answer = zeroize::Zeroizing::new(String::new());
    let result = (|| {
        write!(out, "{question}").and_then(|()| out.flush()).map_err(|err| err.to_string())?;
        let mut byte = [0u8; 1];
        loop {
            if std::io::stdin().read(&mut byte).map_err(|err| err.to_string())? == 0 {
                break;
            }
            match byte[0] {
                b'\n' | b'\r' => break,
                // Ctrl+C or Ctrl+D: terminal settings are restored before
                // returning.
                0x03 | 0x04 => return Err("cancelled".to_string()),
                // Backspace or Delete.
                0x08 | 0x7f => {
                    if answer.pop().is_some() {
                        write!(out, "\x08 \x08").map_err(|err| err.to_string())?;
                    }
                }
                // Ctrl+U clears the line.
                0x15 => {
                    for _ in 0..answer.chars().count() {
                        write!(out, "\x08 \x08").map_err(|err| err.to_string())?;
                    }
                    answer.clear();
                }
                printable if printable >= 0x20 => {
                    answer.push(char::from(printable));
                    write!(out, "*").map_err(|err| err.to_string())?;
                }
                _ => {}
            }
            out.flush().map_err(|err| err.to_string())?;
        }
        Ok::<(), String>(())
    })();
    stty(&[saved.as_str()]);
    println!();
    result.map(|()| answer)
}

fn import(
    file: &Path,
    client_id: Option<String>,
    region: Option<String>,
    secret_file: Option<String>,
    cloud_sensors: Option<bool>,
    startup_refresh: Option<bool>,
) -> Result<(), String> {
    println!("Importing devices from the Tuya IoT Platform (iot.tuya.com, Cloud > Development > your project).");
    let client_id = match client_id {
        Some(given) => given,
        None => ask("Access ID: ")?,
    };
    let secret = match secret_file {
        Some(path) => zeroize::Zeroizing::new(
            std::fs::read_to_string(&path).map_err(|err| format!("{path}: {err}"))?.trim().to_string(),
        ),
        None => ask_hidden("Access Secret: ")?,
    };
    if client_id.is_empty() || secret.is_empty() {
        return Err("Both Access ID and Access Secret are required".into());
    }
    let region = match region {
        Some(region) => region,
        None => {
            println!("Data centres: {}", crate::cloud::REGIONS);
            ask("Data centre (shown on the project's overview): ")?
        }
    };
    if crate::cloud::host(&region).is_none() {
        return Err(format!("unknown data centre {region:?}; use {}", crate::cloud::REGIONS));
    }
    let credentials =
        crate::cloud::Credentials { client_id: client_id.clone(), secret: secret.clone(), region: region.clone() };
    let mut imported = import_devices(file, credentials, true, &mut |line| println!("{line}"))?;
    let cloud_only: Vec<String> = imported
        .devices
        .iter()
        .filter(|device| device.host.is_none() && crate::model::Model::for_entry(device).kind == Kind::Sensor)
        .map(|device| device.name.clone())
        .collect();
    let poll_sensors = if cloud_only.is_empty() {
        false
    } else {
        match cloud_sensors {
            Some(choice) => choice,
            None => {
                let (names, verb, unheard, them) = match cloud_only.as_slice() {
                    [one] => (one.clone(), "is a sensor that only reports", "it was", "it"),
                    _ => (cloud_only.join(", "), "are sensors that only report", "they were", "them"),
                };
                println!(
                    "\n{names} {verb} to the cloud ({unheard} not found on this network). Reading {them} every 10 \
                     minutes requires storing the Access Secret in {} (readable only by you).",
                    file.display()
                );
                matches!(ask(&format!("Read {them} from the cloud? [y/N] "))?.to_lowercase().as_str(), "y" | "yes")
            }
        }
    };
    let startup_refresh = match startup_refresh {
        Some(choice) => choice,
        None => {
            if !poll_sensors {
                println!(
                    "\nRefreshing devices, homes and rooms at startup requires storing the Access Secret in {} \
                     (readable only by you).",
                    file.display()
                );
            }
            matches!(ask("Refresh devices, homes and rooms at startup? [y/N] ")?.to_lowercase().as_str(), "y" | "yes")
        }
    };
    if poll_sensors || startup_refresh {
        imported.cloud =
            Some(store::CloudAccess { client_id, region, secret: secret.to_string(), poll_sensors, startup_refresh });
    }
    store::save(file, &imported)?;

    let count = imported.devices.len();
    println!("\nSaved {count} {} to {}:", if count == 1 { "device" } else { "devices" }, file.display());
    for device in &imported.devices {
        let place = [device.home.clone(), device.room.clone()].into_iter().flatten().collect::<Vec<_>>().join(", ");
        let found = match (&device.host, &device.version) {
            (Some(host), Some(version)) => format!("on this network at {host}, protocol {version}"),
            (Some(host), None) => format!("last seen at {host}"),
            _ if cloud_only.contains(&device.name) && poll_sensors => "read from the cloud".to_string(),
            _ => "not found on this network (off or elsewhere)".to_string(),
        };
        println!("  {}  [{}]  {found}", device.name, if place.is_empty() { "-".into() } else { place });
    }
    println!("\nView them in the notification panel (Super+N).");
    Ok(())
}

fn status(file: &Path) -> Result<(), String> {
    let devices = store::load(file)?;
    let options = Options { discovery: devices.source != "simulated", history: None };
    let service = HomeService::start(&devices, options, || {});
    let until = Instant::now() + Duration::from_secs(12);
    while Instant::now() < until {
        let snapshot = service.snapshot();
        if snapshot.devices.iter().all(|device| !matches!(device.reach, Reach::Connecting)) {
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    for device in service.snapshot().devices {
        let place = [device.home.clone(), device.room.clone()].into_iter().flatten().collect::<Vec<_>>().join(", ");
        let reach = match &device.reach {
            Reach::Online => "online".to_string(),
            Reach::Connecting => "still connecting".to_string(),
            Reach::Cloud { .. } => "cloud".to_string(),
            Reach::Unreachable { why, .. } => format!("unreachable ({why})"),
            Reach::Unsupported(why) => format!("not available ({why})"),
        };
        println!("{}  [{place}]  {reach}  {}", device.name, device_detail(&device));
    }
    Ok(())
}

fn simulate(file: &Path) -> Result<(), String> {
    let household = crate::sim::household().map_err(|err| err.to_string())?;
    store::save(file, &household.file)?;
    let count = household.file.devices.len();
    println!("Simulating {count} {}; device file: {}", if count == 1 { "device" } else { "devices" }, file.display());
    println!(
        "Set args = [\"serve\", \"--devices\", \"{}\"] under [plugins.home] in a test config. Press Ctrl+C to stop.",
        file.display()
    );
    loop {
        std::thread::sleep(Duration::from_secs(3600));
    }
}
