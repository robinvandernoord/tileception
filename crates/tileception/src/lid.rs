//! The laptop lid. Closed while another screen is on, the built-in panel
//! turns off as if it were unplugged (`[general] lid = "panel-off"`), and
//! comes back when the lid opens. Closed with no other screen, the session
//! locks; suspending is left to logind (`HandleLidSwitch`).
//!
//! What to do is decided by [`plan`] alone. The rest keeps the lid's state
//! and hands the plan to `configure_outputs`, which treats a panel the lid
//! turns off as one disabled in `[outputs]`.
//!
//! libinput reports a lid that is already closed when it adds the switch
//! only if it knows the switch to be reliable, and then does not report it
//! opening either. So the lid is also read from the system itself (ACPI)
//! before the screens are first set up, when the session resumes and after
//! sleep, and read again every few seconds while that reading alone says
//! the lid is closed.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use smithay::backend::session::Session as _;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};

use crate::{Tileception, scale::OutputConfig};

/// `[general] lid`: what closing the lid does to the built-in panel while
/// another screen is on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum LidPolicy {
    /// Turns the panel off, as if it were unplugged, until the lid opens.
    #[default]
    PanelOff,
    /// Leaves the panel on.
    Ignore,
}

/// Whether a connector is a laptop's own screen.
pub fn is_builtin_panel(name: &str) -> bool {
    ["eDP", "LVDS", "DSI"].iter().any(|prefix| name.starts_with(prefix))
}

/// A connected screen as the lid sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LidScreen {
    pub name: String,
    /// The laptop's own panel, which the lid covers.
    pub builtin: bool,
    /// On, as a desktop or a mirror: by the configuration for [`plan`], as
    /// it actually is for [`covered`].
    pub enabled: bool,
}

/// What the lid asks for now.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LidPlan {
    /// Built-in panels to turn off, on top of the configuration.
    pub panels_off: Vec<String>,
    /// The lid is closed and no other screen is on: nothing can be seen.
    pub lock: bool,
}

/// What a lid `closed` or open asks for with these connected `screens`.
///
/// Only panels the configuration turns on are turned off, so a panel that
/// `enabled = false` keeps off stays off when the lid opens. Another screen
/// counts while the configuration turns it on, also as a mirror: once the
/// panel is off, a mirror of it becomes a desktop of its own. When no other
/// screen is on, the panel stays on, so there is always a screen, and the
/// session locks instead.
pub fn plan(closed: bool, policy: LidPolicy, screens: &[LidScreen]) -> LidPlan {
    if !closed {
        return LidPlan::default();
    }
    let docked = screens.iter().any(|screen| !screen.builtin && screen.enabled);
    let panels_off = if docked && policy == LidPolicy::PanelOff {
        screens.iter().filter(|screen| screen.builtin && screen.enabled).map(|screen| screen.name.clone()).collect()
    } else {
        Vec::new()
    };
    LidPlan { panels_off, lock: !docked }
}

/// The `connected` screens (connector, unique monitor identity, built-in)
/// as `proposed` turns them on, through the display code's own lookup.
pub fn configured_screens(
    proposed: &BTreeMap<String, OutputConfig>,
    connected: impl IntoIterator<Item = (String, Option<String>, bool)>,
) -> Vec<LidScreen> {
    connected
        .into_iter()
        .map(|(name, identity, builtin)| {
            let enabled = crate::outputs::configured(proposed, &name, identity.as_deref()).enabled;
            LidScreen { name, builtin, enabled }
        })
        .collect()
}

/// Whether the closed lid leaves nothing to see once the screens are set:
/// the `plan` said so, or no screen but a built-in panel is actually on
/// (`shown`), whatever the plan expected. The second keeps a closed laptop
/// from staying unlocked should the display code ever settle otherwise.
pub fn covered(closed: bool, plan: &LidPlan, shown: &[LidScreen]) -> bool {
    closed && (plan.lock || !shown.iter().any(|screen| !screen.builtin && screen.enabled))
}

/// Whether the `plan` turns a panel on or off, given the panels the lid
/// keeps off now (`off_now`). When it does not, as with `lid = "ignore"`,
/// the screens stay as they are, and so does a Displays preview.
pub fn changes_screens(plan: &LidPlan, off_now: &[String]) -> bool {
    let wanted: BTreeSet<&String> = plan.panels_off.iter().collect();
    let current: BTreeSet<&String> = off_now.iter().collect();
    wanted != current
}

/// The lid as `/proc/acpi/button/lid/*/state` says (`state:      closed`).
pub fn parse_acpi_state(text: &str) -> Option<bool> {
    let state = text.trim().strip_prefix("state:")?.trim();
    match state {
        "closed" => Some(true),
        "open" => Some(false),
        _ => None,
    }
}

/// Reads the lid from ACPI: closed if any lid is, `None` without one.
fn read_system_lid() -> Option<bool> {
    let entries = std::fs::read_dir("/proc/acpi/button/lid").ok()?;
    let states: Vec<bool> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| std::fs::read_to_string(entry.path().join("state")).ok())
        .filter_map(|text| parse_acpi_state(&text))
        .collect();
    if states.is_empty() { None } else { Some(states.contains(&true)) }
}

/// How often the lid is read while only the system's reading says closed.
const POLL: Duration = Duration::from_secs(2);

#[derive(Default)]
pub struct Lid {
    /// Switch devices reporting the lid closed, by device id; [`SYSTEM`]
    /// for the system's own reading.
    closed: BTreeSet<String>,
    /// A settle is queued for when the input at hand has been handled.
    queued: bool,
    /// The lid was closed with no other screen on when last settled, so
    /// the session locked once and does not lock again until that ends.
    covered: bool,
    /// A timer reads the lid while [`SYSTEM`] says closed.
    polling: bool,
}

/// The device id `tileception msg lid` stands in for.
const PRETEND: &str = "pretend";
/// The lid as read from the system rather than reported by libinput.
const SYSTEM: &str = "system";

impl Lid {
    pub fn is_closed(&self) -> bool {
        !self.closed.is_empty()
    }

    /// A switch reports the lid `closed` or open. Opening also ends the
    /// system's reading of a closed lid, which libinput does not report.
    /// Returns whether the lid changed.
    fn switched(&mut self, device: String, closed: bool) -> bool {
        let before = self.is_closed();
        if closed {
            self.closed.insert(device);
        } else {
            if device != PRETEND {
                self.closed.remove(SYSTEM);
            }
            self.closed.remove(&device);
        }
        self.is_closed() != before
    }

    /// The system's reading of the lid (`None`: it cannot be read). What
    /// switches reported before is dropped when `stale` (the session was
    /// paused, so the lid may have opened meanwhile): with no reading the
    /// lid then counts as open, and never locks on an old "closed". Not
    /// stale, an unreadable lid keeps what the switches reported. Returns
    /// whether the lid changed.
    fn read(&mut self, reading: Option<bool>, stale: bool) -> bool {
        let before = self.is_closed();
        if reading.is_some() || stale {
            self.closed.retain(|device| device == PRETEND);
        }
        if reading == Some(true) {
            self.closed.insert(SYSTEM.into());
        }
        self.is_closed() != before
    }

    /// The timer read the lid again: only the system's own reading ends.
    fn reread(&mut self, reading: Option<bool>) -> bool {
        let before = self.is_closed();
        if reading != Some(true) {
            self.closed.remove(SYSTEM);
        }
        self.is_closed() != before
    }
}

impl Tileception {
    /// A lid switch toggled, also as libinput reports a closed lid when the
    /// device is added, which it does only for switches it knows to be
    /// reliable.
    pub(crate) fn lid_switched(&mut self, device: String, closed: bool) {
        tracing::info!(device, closed, "lid switch");
        if self.outputs.lid.switched(device, closed) {
            // Opening the lid is someone sitting down: a screen idle has
            // turned off comes back on.
            if !closed {
                self.idle_activity();
            }
            self.queue_lid_settle();
        }
    }

    /// A switch device was added. libinput reports a closed lid right after
    /// (if at all), but never an open one, so until then its lid counts as
    /// open: one opened while the session was paused is open when it
    /// resumes.
    pub(crate) fn lid_device_added(&mut self, device: &str) {
        if self.outputs.lid.closed.remove(device) {
            self.queue_lid_settle();
        }
    }

    /// A device went. Pausing the session takes every device away until it
    /// resumes, and the lid keeps its state meanwhile, so the panel does not
    /// come on and go off again when the session resumes still closed.
    pub(crate) fn lid_device_removed(&mut self, device: &str) {
        if !self.session_paused() && self.outputs.lid.closed.remove(device) {
            self.queue_lid_settle();
        }
    }

    /// Reads the lid from the system before the screens are scanned: at
    /// start, when the session resumes (`stale`, as libinput's reports are
    /// from before it paused) and after sleep. The scan that follows
    /// settles the screens.
    pub(crate) fn read_lid(&mut self, stale: bool) {
        let reading = read_system_lid();
        if self.outputs.lid.read(reading, stale) {
            tracing::info!(?reading, closed = self.outputs.lid.is_closed(), "lid read");
        }
        self.poll_lid();
    }

    /// While only the system's reading says the lid is closed, libinput
    /// may not report it opening, so it is read again until it does.
    fn poll_lid(&mut self) {
        if !self.outputs.lid.closed.contains(SYSTEM) || std::mem::replace(&mut self.outputs.lid.polling, true) {
            return;
        }
        let timer = self.loop_handle.insert_source(Timer::from_duration(POLL), |_, _, state| {
            if state.outputs.lid.closed.contains(SYSTEM) && state.session_paused() {
                // Resuming reads the lid anyway.
                return TimeoutAction::ToDuration(POLL);
            }
            let reading = if state.outputs.lid.closed.contains(SYSTEM) { read_system_lid() } else { None };
            if state.outputs.lid.reread(reading) {
                tracing::info!("lid read open");
                state.idle_activity();
                state.queue_lid_settle();
            }
            if state.outputs.lid.closed.contains(SYSTEM) {
                TimeoutAction::ToDuration(POLL)
            } else {
                state.outputs.lid.polling = false;
                TimeoutAction::Drop
            }
        });
        if let Err(error) = timer {
            self.outputs.lid.polling = false;
            tracing::warn!("could not watch the lid: {error}");
        }
    }

    fn session_paused(&self) -> bool {
        self.udev.as_ref().is_some_and(|udev| !udev.session.is_active())
    }

    /// `tileception msg lid close|open`, headless or nested only.
    pub(crate) fn pretend_lid(&mut self, closed: bool) {
        self.lid_switched(PRETEND.into(), closed);
    }

    /// Settles once the events at hand are handled, so a device that goes
    /// and comes back in one go does not turn the panel on and off again.
    fn queue_lid_settle(&mut self) {
        if std::mem::replace(&mut self.outputs.lid.queued, true) {
            return;
        }
        self.loop_handle.insert_idle(|state| {
            state.outputs.lid.queued = false;
            state.settle_lid();
        });
    }

    fn settle_lid(&mut self) {
        // Without the session the screens cannot change; resuming scans
        // them, which settles the lid as it is then.
        if self.session_paused() {
            return;
        }
        let plan = self.lid_plan(&self.config.file.outputs);
        if changes_screens(&plan, &self.lid_panels_off()) {
            // As when a screen is plugged in: a preview goes back first.
            self.cancel_output_preview();
            if let Err(error) = self.configure_outputs() {
                tracing::error!("output configuration rejected after the lid switch: {error}");
            }
        } else {
            // No screen changes, as with `lid = "ignore"`: a Displays
            // preview stays, and only locking is left to decide.
            let covered = covered(self.outputs.lid.is_closed(), &plan, &self.lid_screens_shown());
            self.lock_for_lid(covered);
        }
        self.schedule_render();
    }

    /// Whether this connector counts as the built-in panel. Headless, the
    /// first screen stands in for it, so scripts can try the lid.
    pub(crate) fn builtin_panel(&self, name: &str) -> bool {
        is_builtin_panel(name) || self.headless.is_some() && name == "headless"
    }

    /// What the lid asks of the connected screens with `proposed` settings.
    /// Whether a screen is on is decided as `proposed_outputs` decides it,
    /// monitor identity entries included, so both count the same screens.
    pub(crate) fn lid_plan(&self, proposed: &BTreeMap<String, OutputConfig>) -> LidPlan {
        let connected = self
            .outputs
            .connected
            .values()
            .map(|output| (output.name(), self.output_identity(output), self.builtin_panel(&output.name())));
        let screens = configured_screens(proposed, connected);
        plan(self.outputs.lid.is_closed(), self.config.file.general.lid, &screens)
    }

    /// The connected screens as they actually are: on with a desktop or as
    /// a mirror, or off.
    fn lid_screens_shown(&self) -> Vec<LidScreen> {
        self.outputs
            .connected
            .values()
            .map(|output| LidScreen {
                name: output.name(),
                builtin: self.builtin_panel(&output.name()),
                enabled: self.output_named(&output.name()).is_some() || self.mirror_source(output).is_some(),
            })
            .collect()
    }

    /// Built-in panels the configuration turns on that are off now, which
    /// only the lid does.
    fn lid_panels_off(&self) -> Vec<String> {
        let configured = &self.config.file.outputs;
        self.lid_screens_shown()
            .into_iter()
            .filter(|screen| screen.builtin && !screen.enabled)
            .filter(|screen| {
                self.outputs
                    .connected_named(&screen.name)
                    .is_some_and(|output| self.configured_setting(configured, &output).enabled)
            })
            .map(|screen| screen.name)
            .collect()
    }

    /// After `configure_outputs` set the screens for `plan`: locks once when
    /// the lid has just been closed with nothing else to see, or the last
    /// other screen has just gone while it is.
    pub(crate) fn settle_lid_lock(&mut self, plan: &LidPlan) {
        let covered = covered(self.outputs.lid.is_closed(), plan, &self.lid_screens_shown());
        self.lock_for_lid(covered);
    }

    fn lock_for_lid(&mut self, lock: bool) {
        let was = std::mem::replace(&mut self.outputs.lid.covered, lock);
        if lock && !was {
            tracing::info!("lid closed with no other screen; locking");
            self.lock_session(false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(name: &str, enabled: bool) -> LidScreen {
        LidScreen { name: name.into(), builtin: is_builtin_panel(name), enabled }
    }

    fn off(names: &[&str]) -> Vec<String> {
        names.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn builtin_panels_are_recognised_by_connector() {
        for name in ["eDP-1", "eDP-2", "LVDS-1", "DSI-1"] {
            assert!(is_builtin_panel(name), "{name}");
        }
        for name in ["DP-1", "HDMI-A-1", "DVI-D-1", "VGA-1", "Virtual-1", "headless", "winit", "*"] {
            assert!(!is_builtin_panel(name), "{name}");
        }
    }

    #[test]
    fn an_open_lid_asks_for_nothing() {
        for policy in [LidPolicy::PanelOff, LidPolicy::Ignore] {
            assert_eq!(plan(false, policy, &[screen("eDP-1", true)]), LidPlan::default());
            assert_eq!(plan(false, policy, &[screen("eDP-1", true), screen("DP-1", true)]), LidPlan::default());
            assert_eq!(plan(false, policy, &[]), LidPlan::default());
        }
    }

    #[test]
    fn closed_while_docked_turns_the_panel_off() {
        let screens = [screen("eDP-1", true), screen("DP-1", true)];
        assert_eq!(plan(true, LidPolicy::PanelOff, &screens), LidPlan { panels_off: off(&["eDP-1"]), lock: false });
        // Order does not matter, nor how many screens there are.
        let screens = [screen("HDMI-A-1", true), screen("DP-2", false), screen("eDP-1", true)];
        assert_eq!(plan(true, LidPolicy::PanelOff, &screens), LidPlan { panels_off: off(&["eDP-1"]), lock: false });
    }

    #[test]
    fn ignore_leaves_the_panel_on_and_still_locks_undocked() {
        let docked = [screen("eDP-1", true), screen("DP-1", true)];
        assert_eq!(plan(true, LidPolicy::Ignore, &docked), LidPlan::default());
        let undocked = [screen("eDP-1", true)];
        assert_eq!(plan(true, LidPolicy::Ignore, &undocked), LidPlan { panels_off: Vec::new(), lock: true });
    }

    #[test]
    fn closed_with_no_other_screen_locks_and_keeps_the_panel() {
        let expected = LidPlan { panels_off: Vec::new(), lock: true };
        // Also what is left when the last external screen is unplugged
        // while closed: the panel is no longer turned off.
        assert_eq!(plan(true, LidPolicy::PanelOff, &[screen("eDP-1", true)]), expected);
        // An external screen the configuration keeps off is no screen to see.
        assert_eq!(plan(true, LidPolicy::PanelOff, &[screen("eDP-1", true), screen("DP-1", false)]), expected);
        // Nothing connected at all.
        assert_eq!(plan(true, LidPolicy::PanelOff, &[]), expected);
    }

    #[test]
    fn a_panel_the_configuration_keeps_off_is_left_alone() {
        // Docked: nothing to turn off, and nothing to turn on when it opens.
        let screens = [screen("eDP-1", false), screen("DP-1", true)];
        assert_eq!(plan(true, LidPolicy::PanelOff, &screens), LidPlan::default());
        assert_eq!(plan(false, LidPolicy::PanelOff, &screens), LidPlan::default());
    }

    #[test]
    fn mirrors_count_as_screens_that_are_on() {
        // An external mirror of the panel stays on; with the panel off it
        // becomes a desktop of its own, as `proposed_outputs` settles.
        let screens = [screen("eDP-1", true), screen("HDMI-A-1", true)];
        assert_eq!(plan(true, LidPolicy::PanelOff, &screens).panels_off, off(&["eDP-1"]));
    }

    #[test]
    fn every_builtin_panel_goes_off_together() {
        let screens = [screen("eDP-1", true), screen("DSI-1", true), screen("eDP-2", false), screen("DP-3", true)];
        assert_eq!(
            plan(true, LidPolicy::PanelOff, &screens),
            LidPlan { panels_off: off(&["eDP-1", "DSI-1"]), lock: false }
        );
        // Two panels and nothing else: both stay, and the session locks.
        let screens = [screen("eDP-1", true), screen("DSI-1", true)];
        assert_eq!(plan(true, LidPolicy::PanelOff, &screens), LidPlan { panels_off: Vec::new(), lock: true });
    }

    #[test]
    fn a_desktop_without_a_panel_is_never_turned_off() {
        let screens = [screen("DP-1", true), screen("DP-2", true)];
        assert_eq!(plan(true, LidPolicy::PanelOff, &screens), LidPlan::default());
    }

    #[test]
    fn the_lid_state_is_per_device() {
        let mut lid = Lid::default();
        assert!(!lid.is_closed());
        lid.closed.insert("event3".into());
        lid.closed.insert(PRETEND.into());
        assert!(lid.is_closed());
        lid.closed.remove("event3");
        assert!(lid.is_closed());
        lid.closed.remove(PRETEND);
        assert!(!lid.is_closed());
    }

    fn configured(outputs: &BTreeMap<String, OutputConfig>, connected: &[(&str, Option<&str>)]) -> Vec<LidScreen> {
        let connected = connected
            .iter()
            .map(|(name, identity)| ((*name).to_string(), identity.map(str::to_string), is_builtin_panel(name)));
        configured_screens(outputs, connected)
    }

    fn disabled() -> OutputConfig {
        OutputConfig { enabled: false, ..OutputConfig::default() }
    }

    #[test]
    fn a_screen_its_monitor_identity_disables_is_no_other_screen() {
        // The external monitor is off by its identity although its port is
        // on: closing the lid keeps the panel and locks.
        let monitor = "DEL DELL U2720Q 8XYZ123";
        let outputs = BTreeMap::from([
            (monitor.to_string(), disabled()),
            ("DP-1".to_string(), OutputConfig::default()),
            ("eDP-1".to_string(), OutputConfig::default()),
        ]);
        let screens = configured(&outputs, &[("eDP-1", Some("BOE 0x0BCA")), ("DP-1", Some(monitor))]);
        assert_eq!(plan(true, LidPolicy::PanelOff, &screens), LidPlan { panels_off: Vec::new(), lock: true });
        // Unplugging the last usable monitor while closed, with the one its
        // identity disables still connected, locks as well.
        let screens =
            configured(&outputs, &[("eDP-1", None), ("DP-1", Some(monitor)), ("HDMI-A-1", Some("GSM LG HDR 4K"))]);
        assert_eq!(plan(true, LidPolicy::PanelOff, &screens).panels_off, off(&["eDP-1"]));
        let screens = configured(&outputs, &[("eDP-1", None), ("DP-1", Some(monitor))]);
        assert!(plan(true, LidPolicy::PanelOff, &screens).lock);
        // The wildcard counts too.
        let outputs = BTreeMap::from([("*".to_string(), disabled()), ("eDP-1".to_string(), OutputConfig::default())]);
        let screens = configured(&outputs, &[("eDP-1", None), ("DP-1", None)]);
        assert!(plan(true, LidPolicy::PanelOff, &screens).lock);
    }

    #[test]
    fn nothing_but_the_panel_shown_locks_whatever_the_plan_said() {
        // The plan expected another screen, but none is actually on.
        let docked = LidPlan { panels_off: off(&["eDP-1"]), lock: false };
        let shown = [screen("eDP-1", true), screen("DP-1", false)];
        assert!(covered(true, &docked, &shown));
        assert!(covered(true, &docked, &[screen("eDP-1", false)]));
        // Another screen on: nothing to lock.
        assert!(!covered(true, &docked, &[screen("eDP-1", false), screen("DP-1", true)]));
        // The plan's own lock stands.
        let undocked = LidPlan { panels_off: Vec::new(), lock: true };
        assert!(covered(true, &undocked, &[screen("eDP-1", true)]));
        // An open lid never locks.
        assert!(!covered(false, &undocked, &[screen("eDP-1", true)]));
        assert!(!covered(false, &LidPlan::default(), &[]));
    }

    #[test]
    fn unplugging_the_last_other_screen_while_closed_brings_the_panel_back_and_locks() {
        let mut screens = vec![screen("eDP-1", true), screen("DP-1", true)];
        let docked = plan(true, LidPolicy::PanelOff, &screens);
        assert_eq!(docked.panels_off, off(&["eDP-1"]));
        // The panel is off now; DP-1 is unplugged.
        let off_now = off(&["eDP-1"]);
        screens.pop();
        let undocked = plan(true, LidPolicy::PanelOff, &screens);
        assert_eq!(undocked, LidPlan { panels_off: Vec::new(), lock: true });
        assert!(changes_screens(&undocked, &off_now));
        // Once the display code has turned the panel back on.
        assert!(covered(true, &undocked, &[screen("eDP-1", true)]));
        // Plugging a screen in again turns the panel off.
        screens.push(screen("HDMI-A-1", true));
        assert!(changes_screens(&plan(true, LidPolicy::PanelOff, &screens), &[]));
    }

    #[test]
    fn opening_the_lid_turns_the_panel_back_on() {
        let screens = [screen("eDP-1", true), screen("DP-1", true)];
        let opened = plan(false, LidPolicy::PanelOff, &screens);
        assert!(changes_screens(&opened, &off(&["eDP-1"])));
        assert!(!covered(false, &opened, &[screen("eDP-1", true), screen("DP-1", true)]));
    }

    #[test]
    fn a_lid_that_changes_no_screen_keeps_a_preview() {
        let docked = [screen("eDP-1", true), screen("DP-1", true)];
        // Ignore: closing and opening turn nothing on or off.
        assert!(!changes_screens(&plan(true, LidPolicy::Ignore, &docked), &[]));
        assert!(!changes_screens(&plan(false, LidPolicy::Ignore, &docked), &[]));
        // Closed with no other screen: only locking.
        assert!(!changes_screens(&plan(true, LidPolicy::PanelOff, &[screen("eDP-1", true)]), &[]));
        // Turning the panel off does change the screens.
        assert!(changes_screens(&plan(true, LidPolicy::PanelOff, &docked), &[]));
        assert!(!changes_screens(&plan(true, LidPolicy::PanelOff, &docked), &off(&["eDP-1"])));
    }

    #[test]
    fn a_mirror_of_the_panel_keeps_the_lid_from_locking() {
        // The mirror is on by the configuration and stays on (as a desktop
        // once its source is off), so the closed laptop is docked.
        let screens = [screen("eDP-1", true), screen("HDMI-A-1", true)];
        let docked = plan(true, LidPolicy::PanelOff, &screens);
        assert!(!docked.lock);
        assert!(!covered(true, &docked, &[screen("eDP-1", false), screen("HDMI-A-1", true)]));
    }

    #[test]
    fn the_system_reading_counts_before_libinput_reports_the_lid() {
        // At start the lid is read before the first scan.
        let mut lid = Lid::default();
        assert!(lid.read(Some(true), false));
        assert!(lid.is_closed());
        // libinput's switch is added, and reports nothing (unreliable).
        lid.closed.remove("event3");
        assert!(lid.is_closed());
        // The lid opens: libinput says nothing, the next reading does.
        assert!(lid.reread(Some(false)));
        assert!(!lid.is_closed());
        // Or libinput does report it opening.
        lid.read(Some(true), false);
        assert!(lid.switched("event3".into(), false));
        assert!(!lid.is_closed());
        // Unreadable at start: the lid counts as open until libinput reports.
        let mut lid = Lid::default();
        assert!(!lid.read(None, false));
        assert!(!lid.is_closed());
    }

    #[test]
    fn a_lid_opened_while_the_session_was_paused_is_open_on_return() {
        // Closed when the session paused.
        let mut lid = Lid::default();
        lid.switched("event3".into(), true);
        // Opened meanwhile: the reading before the scan says so.
        assert!(lid.read(Some(false), true));
        assert!(!lid.is_closed());
        // Unreadable: no old "closed" to lock on.
        let mut lid = Lid::default();
        lid.switched("event3".into(), true);
        assert!(lid.read(None, true));
        assert!(!lid.is_closed());
        // Still closed: closed by the reading, without a flash of the panel.
        let mut lid = Lid::default();
        lid.switched("event3".into(), true);
        assert!(!lid.read(Some(true), true));
        assert!(lid.is_closed());
        // After sleep the session never paused: an unreadable lid keeps
        // what libinput reported.
        let mut lid = Lid::default();
        lid.switched("event3".into(), true);
        assert!(!lid.read(None, false));
        assert!(lid.is_closed());
    }

    #[test]
    fn pretend_and_real_lids_do_not_mix() {
        let mut lid = Lid::default();
        lid.switched(PRETEND.into(), true);
        // A reading of the real lid leaves the pretend one closed.
        assert!(!lid.read(Some(false), true));
        assert!(lid.is_closed());
        // The pretend lid opening does not end the system's reading.
        lid.read(Some(true), false);
        lid.switched(PRETEND.into(), false);
        assert!(lid.is_closed());
    }

    #[test]
    fn acpi_lid_states_parse() {
        assert_eq!(parse_acpi_state("state:      closed\n"), Some(true));
        assert_eq!(parse_acpi_state("state:      open\n"), Some(false));
        assert_eq!(parse_acpi_state("state:      unsupported\n"), None);
        assert_eq!(parse_acpi_state(""), None);
    }

    #[test]
    fn the_policy_reads_from_the_config() {
        #[derive(Deserialize)]
        struct General {
            lid: LidPolicy,
        }
        let parsed: General = toml::from_str("lid = \"ignore\"").expect("ignore parses");
        assert_eq!(parsed.lid, LidPolicy::Ignore);
        let parsed: General = toml::from_str("lid = \"panel-off\"").expect("panel-off parses");
        assert_eq!(parsed.lid, LidPolicy::PanelOff);
        assert!(toml::from_str::<General>("lid = \"suspend\"").is_err());
    }
}
