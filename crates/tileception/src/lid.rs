//! The laptop lid. Closed while another screen is on, the built-in panel
//! turns off as if it were unplugged (`[general] lid = "panel-off"`), and
//! comes back when the lid opens. Closed with no other screen, the session
//! locks; suspending is left to logind (`HandleLidSwitch`).
//!
//! What to do is decided by [`plan`] alone. The rest only keeps the lid's
//! state from libinput and hands the plan to `configure_outputs`, which
//! treats a panel the lid turns off as one disabled in `[outputs]`.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use smithay::backend::session::Session as _;

use crate::Tileception;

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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LidScreen<'name> {
    pub name: &'name str,
    /// The laptop's own panel, which the lid covers.
    pub builtin: bool,
    /// On by the configuration, as a desktop or a mirror.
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
        screens.iter().filter(|screen| screen.builtin && screen.enabled).map(|screen| screen.name.to_string()).collect()
    } else {
        Vec::new()
    };
    LidPlan { panels_off, lock: !docked }
}

#[derive(Default)]
pub struct Lid {
    /// Switch devices reporting the lid closed, by device id.
    closed: BTreeSet<String>,
    /// A settle is queued for when the input at hand has been handled.
    queued: bool,
    /// The lid was closed with no other screen on when last settled, so
    /// the session locked once and does not lock again until that ends.
    covered: bool,
}

impl Lid {
    pub fn is_closed(&self) -> bool {
        !self.closed.is_empty()
    }
}

/// The device id `tileception msg lid` stands in for.
const PRETEND: &str = "pretend";

impl Tileception {
    /// A lid switch toggled, also as libinput reports a closed lid when the
    /// device is added: at startup and when the session resumes.
    pub(crate) fn lid_switched(&mut self, device: String, closed: bool) {
        tracing::info!(device, closed, "lid switch");
        let changed =
            if closed { self.outputs.lid.closed.insert(device) } else { self.outputs.lid.closed.remove(&device) };
        if changed {
            // Opening the lid is someone sitting down: a screen idle has
            // turned off comes back on.
            if !closed {
                self.idle_activity();
            }
            self.queue_lid_settle();
        }
    }

    /// A switch device was added. libinput reports a closed lid right after,
    /// but never an open one, so until then its lid counts as open: one
    /// opened while the session was paused is open when it resumes.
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
        // As when a screen is plugged in: a preview goes back first.
        self.cancel_output_preview();
        if let Err(error) = self.configure_outputs() {
            tracing::error!("output configuration rejected after the lid switch: {error}");
        }
        self.schedule_render();
    }

    /// Whether this connector counts as the built-in panel. Headless, the
    /// first screen stands in for it, so scripts can try the lid.
    pub(crate) fn builtin_panel(&self, name: &str) -> bool {
        is_builtin_panel(name) || self.headless.is_some() && name == "headless"
    }

    /// Locks once when the lid has just been closed, or the last other
    /// screen has just gone while it is, after `configure_outputs`.
    pub(crate) fn lock_for_lid(&mut self, lock: bool) {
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

    fn screen(name: &str, enabled: bool) -> LidScreen<'_> {
        LidScreen { name, builtin: is_builtin_panel(name), enabled }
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
