//! The display backlight: read from sysfs, written through logind so no
//! special permissions are needed.

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use zbus::blocking::Connection;

use crate::{Backlight, Change, Event, Percent, Reporter, bus, changed};

const ROOT: &str = "/sys/class/backlight";
/// Changes made elsewhere (a firmware hotkey, `brightnessctl`) show up within this.
const POLL: Duration = Duration::from_secs(2);
/// Never go fully dark: some panels switch off at 0.
const MIN: Percent = 1;

pub struct Worker {
    requests: mpsc::Sender<Option<Change>>,
    reporter: Reporter,
}

impl Worker {
    pub fn start(reporter: Reporter) -> Self {
        let (requests, incoming) = mpsc::channel();
        let worker = reporter.clone();
        let started = thread::Builder::new()
            .name("tileception-backlight".into())
            .spawn(move || run(Path::new(ROOT), &worker, &incoming));
        if let Err(error) = started {
            tracing::error!("could not start the backlight worker: {error}");
        }
        Self { requests, reporter }
    }

    pub fn send(&self, change: Change) {
        let _ = self.requests.send(Some(change));
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.reporter.stop();
        let _ = self.requests.send(None);
    }
}

/// The backlight to control: firmware interfaces know the panel best, then
/// platform drivers, then raw GPU registers (the order GNOME and systemd use).
pub fn pick_device(root: &Path) -> Option<PathBuf> {
    let rank = |kind: &str| match kind.trim() {
        "firmware" => 0,
        "platform" => 1,
        "raw" => 2,
        _ => 3,
    };
    let mut found: Vec<(i32, PathBuf)> = std::fs::read_dir(root)
        .ok()?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| read_number(&path.join("max_brightness")).is_some_and(|max| max > 0))
        .map(|path| (std::fs::read_to_string(path.join("type")).map_or(3, |kind| rank(&kind)), path))
        .collect();
    found.sort();
    found.into_iter().next().map(|(_, path)| path)
}

fn read_number(path: &Path) -> Option<u32> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

fn name(device: &Path) -> String {
    device.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default()
}

/// The device's level now, as a percentage of its range.
fn level(device: &Path) -> Option<(Percent, u32, u32)> {
    let max = read_number(&device.join("max_brightness")).filter(|maximum| *maximum > 0)?;
    let now = read_number(&device.join("brightness"))?;
    let percent = (u64::from(now) * 100 + u64::from(max) / 2) / u64::from(max);
    Some((percent as Percent, max, now))
}

fn run(root: &Path, reporter: &Reporter, incoming: &mpsc::Receiver<Option<Change>>) {
    let device = pick_device(root);
    match &device {
        Some(device) => tracing::info!("backlight: {}", device.display()),
        None => tracing::info!("no adjustable backlight"),
    }
    let mut logind = None;
    while !reporter.stopped() {
        if let Some(device) = &device {
            let current = level(device).map(|(percent, ..)| Backlight { device: name(device), percent });
            reporter.update(Event::Backlight, current, |snapshot| &mut snapshot.backlight);
        }
        let change = match incoming.recv_timeout(POLL) {
            Ok(Some(change)) => change,
            Ok(None) | Err(mpsc::RecvTimeoutError::Disconnected) => return,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
        };
        let Some(device) = &device else {
            // Nothing changes, but the compositor still hears back.
            reporter.notify(Event::Backlight);
            continue;
        };
        let Some((current, max, raw)) = level(device) else { continue };
        let value = next_level(current, raw, max, change);
        if let Err(error) = set(&mut logind, &system_bus, reporter, device, value) {
            tracing::warn!("could not set the brightness: {error}");
        }
    }
}

/// The raw level after a change. Panels with few levels (15 on some
/// ThinkPads) round a small step back to where they were, so a step always
/// moves at least one level; never below 1%, so the screen stays visible.
fn next_level(current: Percent, raw: u32, max: u32, change: Change) -> u32 {
    let next = changed(current, change, 100).max(MIN);
    let value = ((u64::from(next) * u64::from(max) + 50) / 100).max(1) as u32;
    match change {
        Change::Step(step) if value == raw && step > 0 => (raw + 1).min(max),
        Change::Step(step) if value == raw && step < 0 => raw.saturating_sub(1).max(1),
        _ => value,
    }
}

fn system_bus() -> zbus::Result<Connection> {
    bus::connect(zbus::Address::system()?)
}

fn set(
    logind: &mut Option<Connection>,
    connect: &dyn Fn() -> zbus::Result<Connection>,
    reporter: &Reporter,
    device: &Path,
    value: u32,
) -> Result<(), String> {
    let via_logind = (|| {
        if logind.is_none() {
            *logind = Some(connect()?);
        }
        let Some(connection) = logind.as_ref() else { return Ok(()) };
        // Connecting takes time, and a newer worker may have set another
        // level meanwhile.
        if reporter.stopped() {
            return Ok(());
        }
        bus::call(
            connection,
            "org.freedesktop.login1",
            "/org/freedesktop/login1/session/auto",
            "org.freedesktop.login1.Session",
            "SetBrightness",
            &("backlight", name(device), value),
        )?;
        Ok::<_, zbus::Error>(())
    })();
    match via_logind {
        Ok(()) => Ok(()),
        // Nor may it write the level itself.
        Err(_) if reporter.stopped() => Ok(()),
        Err(error) => {
            *logind = None;
            // Writable directly when a udev rule allows it.
            std::fs::write(device.join("brightness"), value.to_string())
                .map_err(|write_error| format!("logind: {error}; sysfs: {write_error}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixStream;
    use std::sync::Arc;

    use futures_lite::StreamExt;
    use zbus::connection::Builder;

    use super::*;
    use crate::{Notifier, Shared};

    fn fake(root: &Path, name: &str, kind: &str, max: u32, now: u32) {
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).expect("create fake device");
        std::fs::write(dir.join("type"), format!("{kind}\n")).expect("write type");
        std::fs::write(dir.join("max_brightness"), format!("{max}\n")).expect("write max");
        std::fs::write(dir.join("brightness"), format!("{now}\n")).expect("write brightness");
    }

    #[test]
    fn steps_always_move_coarse_panels() {
        // 15 levels: raw 2 is 13%; up 5% would round back to 2.
        assert_eq!(next_level(13, 2, 15, Change::Step(5)), 3);
        assert_eq!(next_level(33, 5, 15, Change::Step(5)), 6);
        assert_eq!(next_level(13, 2, 15, Change::Step(-5)), 1);
        assert_eq!(next_level(7, 1, 15, Change::Step(-5)), 1);
        assert_eq!(next_level(100, 15, 15, Change::Step(5)), 15);
        // Fine-grained panels step normally.
        assert_eq!(next_level(50, 48000, 96000, Change::Step(5)), 52800);
        assert_eq!(next_level(50, 48000, 96000, Change::Set(0)), 960);
    }

    /// Sets a level through a pretend logind and gives the methods it is
    /// called with. With `stop`, the worker is stopped while connecting.
    fn set_through_logind(stop: bool) -> Vec<String> {
        let (client, server) = UnixStream::pair().expect("a socket pair");
        let serving = thread::spawn(move || {
            let builder = Builder::async_io_unix_stream(server).server(zbus::Guid::generate()).expect("a server").p2p();
            let mut calls = zbus::block_on(builder.build_message_stream()).expect("accept the worker");
            let connection = zbus::Connection::from(&calls);
            let mut methods = Vec::new();
            while let Some(Ok(message)) = zbus::block_on(calls.next()) {
                let header = message.header();
                methods.push(header.member().map(ToString::to_string).unwrap_or_default());
                zbus::block_on(connection.reply(&header, &())).expect("reply");
            }
            methods
        });
        let (events, _receiver) = mpsc::channel();
        let reporter = Reporter::new(Shared::default(), Notifier { events, wake: Arc::new(|| {}) });
        let connect = || {
            let connection =
                bus::authenticate(Duration::from_secs(5), Builder::async_io_unix_stream(client.try_clone()?).p2p());
            if stop {
                reporter.stop();
            }
            connection
        };
        let mut logind = None;
        // Not a device, so writing to it directly would fail.
        set(&mut logind, &connect, &reporter, Path::new("/nonexistent/panel"), 40).expect("logind answers");
        logind.expect("connected").close().expect("close the connection");
        serving.join().expect("logind ends")
    }

    #[test]
    fn a_worker_stopped_while_connecting_leaves_the_brightness_alone() {
        assert_eq!(set_through_logind(false), ["SetBrightness"]);
        assert!(set_through_logind(true).is_empty());
    }

    #[test]
    fn prefers_firmware_then_platform_then_raw() {
        let root = std::env::temp_dir().join(format!("tileception-backlight-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(pick_device(&root), None);
        fake(&root, "intel_backlight", "raw", 96000, 48000);
        assert_eq!(pick_device(&root).as_deref(), Some(root.join("intel_backlight").as_path()));
        fake(&root, "thinkpad_screen", "platform", 15, 15);
        assert_eq!(pick_device(&root).as_deref(), Some(root.join("thinkpad_screen").as_path()));
        fake(&root, "acpi_video0", "firmware", 100, 30);
        fake(&root, "broken", "firmware", 0, 0);
        assert_eq!(pick_device(&root).as_deref(), Some(root.join("acpi_video0").as_path()));
        assert_eq!(level(&root.join("intel_backlight")), Some((50, 96000, 48000)));
        let _ = std::fs::remove_dir_all(&root);
    }
}
