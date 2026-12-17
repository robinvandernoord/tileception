//! The network chip in the bar and the popover it opens: the Wi-Fi
//! networks around, a switch for Wi-Fi and the wired connection, through
//! NetworkManager. A click on a network joins it; a secured one asks for its
//! password in the popover. The popover is a block in the plugin format,
//! drawn and handled by the same code as a plugin chip's popover.
//!
//! [`manager`] talks to NetworkManager on threads of its own; this side
//! keeps the latest [`Snapshot`] and draws it.

pub(crate) mod manager;

use std::sync::mpsc;

use smithay::reexports::calloop::{RegistrationToken, channel};
use tileception_core::Rect;
use zeroize::Zeroizing;

use crate::{
    Tileception,
    panel::{
        BlockKey, Builtin,
        block::{Block, Button, Field, Footer, FooterAction, Group, Item, Row, Space, Switch, Text, TextLook, Tint},
    },
    plugins::ActionKind,
    ui::{Painter, glyph},
};
use manager::{Event, Input, Link, Request, Security, Snapshot, Wifi};

/// Networks shown at once; the list scrolls for more.
const ROWS: usize = 6;
/// A popover's list header, its rows and its footer, for the prompt to keep
/// the list's height.
const LIST_HEADER: f64 = 52.0;
const ROW_H: f64 = 44.0;
const FOOTER_H: f64 = 38.0;
/// The password field's `id`.
const PASSWORD: &str = "password";

/// What the compositor knows about the network, and the card's state.
#[derive(Default)]
pub struct Network {
    pub snapshot: Snapshot,
    inputs: Option<mpsc::Sender<Input>>,
    source: Option<RegistrationToken>,
    prompt: Option<Prompt>,
    /// A line under the list: what is happening or what went wrong.
    status: Option<Status>,
    /// The network asked for, until NetworkManager says how it went.
    asked: Option<Vec<u8>>,
}

/// Asking for a network's password, which the popover's field keeps.
struct Prompt {
    network: Wifi,
}

struct Status {
    text: String,
    error: bool,
}

impl Network {
    /// Whether this network was asked for and has not answered yet.
    pub(crate) fn asked_for(&self, ssid: &[u8]) -> bool {
        self.asked.as_deref() == Some(ssid)
    }
}

impl Drop for Network {
    fn drop(&mut self) {
        if let Some(inputs) = self.inputs.take() {
            let _ = inputs.send(Input::Stop);
        }
    }
}

/// The signal icon for a strength in percent.
pub(crate) fn signal(strength: u8) -> &'static str {
    match strength {
        0..=24 => glyph::WIFI_0,
        25..=49 => glyph::WIFI_1,
        50..=74 => glyph::WIFI_2,
        _ => glyph::WIFI,
    }
}

/// WPA passwords have 8 to 63 characters, or are 64 hexadecimal digits.
pub(crate) fn valid_password(password: &str) -> bool {
    let length = password.chars().count();
    (8..=63).contains(&length) || (length == 64 && password.chars().all(|character| character.is_ascii_hexdigit()))
}

/// What a network row says under the name.
pub(crate) fn detail(network: &Wifi, asked: bool) -> &'static str {
    match network.link {
        Link::Connected => "Connected",
        Link::Connecting => "Connecting\u{2026}",
        Link::Idle if asked => "Connecting\u{2026}",
        Link::Idle if network.saved.is_some() => "Saved",
        Link::Idle => match network.security {
            Security::Open => "Open",
            Security::Password { .. } => "Secured",
            Security::Enterprise => "Enterprise, set up in Settings",
            Security::Wep => "WEP, not supported",
        },
    }
}

impl Tileception {
    /// Starts following NetworkManager: on `address`, a stand-in bus for
    /// tests, else on the system bus.
    pub fn start_network(&mut self, address: Option<String>) {
        let (sender, receiver) = channel::channel::<Event>();
        let token = self.loop_handle.insert_source(receiver, |event, _, state| {
            if let channel::Event::Msg(event) = event {
                state.network_event(event);
            }
        });
        let token = match token {
            Ok(token) => token,
            Err(error) => return tracing::error!("could not follow the network: {error}"),
        };
        let (inputs, incoming) = mpsc::channel();
        let watcher_inputs = inputs.clone();
        let started = std::thread::Builder::new().name("tileception-network".into()).spawn(move || {
            let bus = match &address {
                Some(address) => {
                    zbus::blocking::connection::Builder::address(address.as_str()).and_then(|builder| builder.build())
                }
                None => zbus::blocking::Connection::system(),
            };
            let bus = match bus {
                Ok(bus) => bus,
                Err(error) => return tracing::info!("network: no system bus: {error}"),
            };
            let watched = bus.clone();
            let watcher = std::thread::Builder::new().name("tileception-network-watch".into()).spawn(move || {
                if let Err(error) = manager::watch(&watched, &watcher_inputs) {
                    tracing::warn!("network: could not follow NetworkManager: {error}");
                }
            });
            if let Err(error) = watcher {
                tracing::warn!("network: could not start the watcher: {error}");
            }
            manager::run(&bus, &incoming, &|event| sender.send(event).is_ok());
        });
        if let Err(error) = started {
            return tracing::error!("could not start the network worker: {error}");
        }
        self.network.source = Some(token);
        self.network.inputs = Some(inputs);
    }

    pub(crate) fn network_request(&self, request: Request) {
        if let Some(inputs) = &self.network.inputs {
            let _ = inputs.send(Input::Request(request));
        }
    }

    fn network_event(&mut self, event: Event) {
        match event {
            Event::Snapshot(snapshot) => {
                let network = &mut self.network;
                if let Some(asked) = &network.asked
                    && snapshot
                        .networks
                        .iter()
                        .any(|candidate| &candidate.ssid == asked && candidate.link != Link::Idle)
                {
                    network.asked = None;
                    network.status = None;
                }
                network.snapshot = snapshot;
                if !network.snapshot.running {
                    self.close_network();
                }
                self.settings_network_changed();
            }
            Event::Failed { ssid, reason, password } => {
                self.network.asked = None;
                let name = String::from_utf8_lossy(&ssid).into_owned();
                let found = self.network.snapshot.networks.iter().find(|network| network.ssid == ssid).cloned();
                let retry = password
                    && found.as_ref().is_some_and(|network| matches!(network.security, Security::Password { .. }));
                if retry && self.network_open() {
                    if let Some(network) = found {
                        self.network_prompt(network);
                    }
                } else if !self.network_open() {
                    let body =
                        if retry { format!("{reason} Open the network card to try again.") } else { reason.clone() };
                    self.notify_locally(&format!("Could not join {name}"), &body, tileception_notify::Urgency::Normal);
                }
                self.network.status = Some(Status { text: format!("{name}: {reason}"), error: true });
                self.settings_network_failed(format!("Could not join {name}: {reason}"));
            }
        }
        self.schedule_render();
    }

    /// The bar's chip: its label, icon and whether it is lit. None without
    /// NetworkManager or network devices, or with `[shell] bar_network` off.
    pub(crate) fn network_chip(&self) -> Option<(String, &'static str, bool)> {
        let snapshot = &self.network.snapshot;
        if !self.shell().bar_network || !snapshot.running {
            return None;
        }
        let connecting = || ("Connecting\u{2026}".to_string(), glyph::WIFI_0, false);
        if snapshot.wired == Some(Link::Connected) {
            return Some(("Wired".into(), glyph::ETHERNET, true));
        }
        match snapshot.current() {
            Some(network) if network.link == Link::Connected => {
                return Some((network.name(), signal(network.strength), true));
            }
            Some(_) => return Some(connecting()),
            None => {}
        }
        if snapshot.wired == Some(Link::Connecting) || self.network.asked.is_some() {
            return Some(connecting());
        }
        if snapshot.wifi_device.is_some() && !(snapshot.wifi_enabled && snapshot.wifi_hardware) {
            return Some(("Wi-Fi off".into(), glyph::WIFI_DISABLED, false));
        }
        (snapshot.wifi_device.is_some() || snapshot.wired.is_some())
            .then(|| ("Offline".to_string(), glyph::WIFI_DISABLED, false))
    }

    /// The bar's network icon in `rect`: Wi-Fi with the strength it lacks
    /// dimmed, the cable, or Wi-Fi off, in the bar's text colour.
    pub(crate) fn draw_network_icon(&self, painter: &mut Painter, rect: Rect) {
        let theme = &self.theme;
        let Some((_, icon, lit)) = self.network_chip() else { return };
        let colour = if lit { theme.text.alpha(0.86) } else { theme.muted };
        if [glyph::WIFI_0, glyph::WIFI_1, glyph::WIFI_2, glyph::WIFI].contains(&icon) {
            painter.glyph(glyph::WIFI, rect, 15, colour.alpha(0.3));
        }
        painter.glyph(icon, rect, 15, colour);
    }

    /// What hovering the chip says: what the network is doing.
    pub(crate) fn network_tooltip(&self) -> (String, String) {
        let snapshot = &self.network.snapshot;
        let state = match self.network_chip() {
            Some((label, _, true)) if label == "Wired" => "Connected by cable".to_string(),
            Some((label, _, true)) => match snapshot.current() {
                Some(network) => format!("Connected to {label}, {}% signal", network.strength),
                None => format!("Connected to {label}"),
            },
            Some((label, ..)) => label,
            None => String::new(),
        };
        let title = if snapshot.wifi_device.is_some() { "Wi-Fi" } else { "Network" };
        (title.to_string(), format!("{state}. Click to choose a network."))
    }

    fn network_key() -> BlockKey {
        BlockKey::builtin(Builtin::Network)
    }

    pub(crate) fn network_open(&self) -> bool {
        self.popover_shows(&Self::network_key())
    }

    /// The `network` command and the chip: opens the popover or closes it.
    pub fn toggle_network(&mut self) {
        if self.network_open() {
            self.close_network();
            return;
        }
        if !self.network.snapshot.running {
            tracing::info!("the network card needs NetworkManager");
            return;
        }
        if !self.bar_shows() {
            tracing::info!("the network card needs the built-in bar");
            return;
        }
        self.close_notifications();
        self.network_cancel();
        self.network_request(Request::Scan);
        self.toggle_popover(Self::network_key());
    }

    /// Zooms the popover back into the chip. Returns whether it was open.
    pub fn close_network(&mut self) -> bool {
        let closed = self.close_popover_of(&Self::network_key());
        self.network_cancel();
        closed
    }

    /// Leaves the password prompt, forgetting what was typed.
    fn network_cancel(&mut self) {
        self.network.prompt = None;
        self.forget_field(&Self::network_key(), PASSWORD);
    }

    /// `tileception msg network ...`.
    pub fn network_command(&mut self, command: crate::commands::NetworkCommand) -> Result<String, String> {
        use crate::commands::NetworkCommand;
        if !self.network.snapshot.running {
            return Err("NetworkManager is not running".into());
        }
        match command {
            NetworkCommand::Card => self.toggle_network(),
            NetworkCommand::Status => return Ok(status_text(&self.network.snapshot)),
            NetworkCommand::Wifi(enabled) => {
                if self.network.snapshot.wifi_device.is_none() {
                    return Err("there is no Wi-Fi device".into());
                }
                self.network_set_wifi(enabled);
            }
            NetworkCommand::Disconnect => self.network_request(Request::Disconnect),
        }
        Ok("ok\n".into())
    }

    /// Switches Wi-Fi on or off; `None` flips it.
    pub(crate) fn network_set_wifi(&mut self, enabled: Option<bool>) {
        let enabled = enabled.unwrap_or(!self.network.snapshot.wifi_enabled);
        self.network.status = None;
        self.network_request(Request::Wifi(enabled));
    }

    /// Joins the network at `index`, asking for its password first when
    /// needed. From the keyboard, the network Wi-Fi is on disconnects.
    fn network_choose(&mut self, index: usize, keyboard: bool) {
        let Some(network) = self.network.snapshot.networks.get(index).cloned() else { return };
        if network.link != Link::Idle {
            if keyboard {
                self.network_request(Request::Disconnect);
            }
            return;
        }
        match network.security {
            Security::Enterprise | Security::Wep => {
                let text = format!(
                    "{} requires extra setup \u{2014} configure it in Settings \u{2192} Network",
                    network.name()
                );
                self.network.status = Some(Status { text, error: true });
            }
            Security::Password { .. } if network.saved.is_none() => self.network_prompt(network),
            _ => self.network_connect(network, None),
        }
    }

    fn network_prompt(&mut self, network: Wifi) {
        self.network.status = None;
        self.forget_field(&Self::network_key(), PASSWORD);
        self.network.prompt = Some(Prompt { network });
        // The field takes the keyboard.
        self.force_keyboard_focus_sync();
    }

    pub(crate) fn network_connect(&mut self, network: Wifi, password: Option<Zeroizing<String>>) {
        self.network.status = Some(Status { text: format!("Joining {}\u{2026}", network.name()), error: false });
        self.network.asked = Some(network.ssid.clone());
        self.network_request(Request::Connect {
            ssid: network.ssid,
            access_point: network.access_point,
            saved: network.saved,
            security: network.security,
            password,
        });
    }

    /// Joins the network the prompt is for, with the password typed.
    fn network_join(&mut self) {
        let Some(prompt) = &self.network.prompt else { return };
        let typed = self.builtin_field_text(Builtin::Network, PASSWORD).unwrap_or_default();
        if !valid_password(typed) {
            self.network.status = Some(Status { text: "Wi-Fi passwords have 8 to 63 characters".into(), error: true });
            return;
        }
        let password = Zeroizing::new(typed.to_string());
        let mut network = prompt.network.clone();
        // A failed attempt may have deleted the profile held by the prompt.
        network.saved = self
            .network
            .snapshot
            .networks
            .iter()
            .find(|candidate| candidate.ssid == network.ssid)
            .and_then(|candidate| candidate.saved.clone());
        self.network_cancel();
        self.network_connect(network, Some(password));
        self.force_keyboard_focus_sync();
    }

    /// Whether the popover shows the list of networks, as opposed to a message.
    fn network_listing(&self) -> bool {
        let snapshot = &self.network.snapshot;
        snapshot.wifi_device.is_some() && snapshot.wifi_enabled && snapshot.wifi_hardware
    }

    /// The popover's tools, by name.
    pub(crate) fn network_tool(&mut self, name: &str, arguments: &serde_json::Value) {
        match name {
            "wifi" => self.network_set_wifi(None),
            "choose" => {
                let ssid = arguments["ssid"].as_str().and_then(from_hex);
                let networks = &self.network.snapshot.networks;
                let index = ssid.and_then(|ssid| networks.iter().position(|network| network.ssid == ssid));
                if let Some(index) = index {
                    self.network_choose(index, false);
                }
            }
            "disconnect" => self.network_request(Request::Disconnect),
            "join" => self.network_join(),
            "cancel" => {
                self.network_cancel();
                self.force_keyboard_focus_sync();
            }
            "settings" => {
                self.close_network();
                self.open_settings_named("Network");
            }
            _ => tracing::warn!("the network popover has no tool {name}"),
        }
    }

    /// The popover as a block: Wi-Fi and its switch in the header, the
    /// wired connection, then the networks around (or the password asked
    /// for one), and what is happening in the footer.
    pub(crate) fn network_block(&self) -> Option<Block> {
        let snapshot = &self.network.snapshot;
        if !snapshot.running {
            return None;
        }
        let tool = |name: &str, arguments: serde_json::Value| Some(ActionKind::Tool { name: name.into(), arguments });
        let summary = match snapshot.current() {
            Some(network) if network.link == Link::Connected => network.name(),
            Some(_) => "Connecting\u{2026}".into(),
            None if snapshot.wifi_device.is_none() => String::new(),
            None if !snapshot.wifi_hardware || !snapshot.wifi_enabled => "Off".into(),
            None => "Not connected".into(),
        };
        let mut items = Vec::new();
        if let Some(link) = snapshot.wired {
            let detail = match link {
                Link::Connected => "Connected",
                Link::Connecting => "Connecting\u{2026}",
                Link::Idle => "Not connected",
            };
            items.push(Item::Row(Row {
                key: "wired".into(),
                title: "Wired".into(),
                detail: detail.into(),
                icon: Some("glyph:ethernet".into()),
                tint: if link == Link::Connected { Tint::Accent } else { Tint::Muted },
                enabled: true,
                ..Row::default()
            }));
            items.push(Item::Space(Space { height: 4.0 }));
        }
        let message = |text: &str| Item::Text(Text { text: text.into(), alert: false, look: TextLook::Message });
        if let Some(prompt) = &self.network.prompt {
            items.push(Item::Field(Field {
                key: PASSWORD.into(),
                label: format!("Password for {}", prompt.network.name()),
                placeholder: "Password".into(),
                secret: true,
                submit: Some(FooterAction {
                    title: "Join".into(),
                    enabled: true,
                    primary: true,
                    action: tool("join", serde_json::json!({})),
                    ..FooterAction::default()
                }),
                cancel: Some(FooterAction {
                    title: "Cancel".into(),
                    enabled: true,
                    action: tool("cancel", serde_json::json!({})),
                    ..FooterAction::default()
                }),
                ..Field::default()
            }));
        } else if self.network_listing() {
            if snapshot.networks.is_empty() {
                items.push(message("Looking for networks\u{2026}"));
            } else {
                let rows = snapshot.networks.iter().map(|network| {
                    let asked = self.network.asked_for(&network.ssid);
                    let idle = network.link == Link::Idle;
                    let ssid = serde_json::json!({ "ssid": to_hex(&network.ssid) });
                    let disconnect = Button {
                        title: "Disconnect".into(),
                        enabled: true,
                        action: tool("disconnect", serde_json::json!({})),
                        ..Button::default()
                    };
                    Item::Row(Row {
                        key: to_hex(&network.ssid),
                        title: network.name(),
                        detail: detail(network, asked).into(),
                        icon: Some(signal_name(network.strength).into()),
                        tint: if network.link == Link::Connected { Tint::Accent } else { Tint::Muted },
                        enabled: true,
                        action: if idle { tool("choose", ssid) } else { None },
                        buttons: if idle { Vec::new() } else { vec![disconnect] },
                        mark: (idle && network.security.secured()).then(|| "glyph:lock".into()),
                        ..Row::default()
                    })
                });
                items.push(Item::Group(Group { items: rows.collect(), visible: Some(ROWS), ..Group::default() }));
            }
        } else if snapshot.wifi_device.is_some() && !snapshot.wifi_hardware {
            items.push(message("Wi-Fi is disabled by a hardware switch or airplane mode"));
        } else if snapshot.wifi_device.is_some() {
            items.push(message("Wi-Fi is off"));
        } else if snapshot.wired.is_none() {
            items.push(message("No network devices"));
        }
        let (text, good) = match &self.network.status {
            Some(status) => (status.text.clone(), !status.error),
            None if self.network.prompt.is_some() => ("Enter to join, Esc to go back".into(), true),
            None if self.network_listing() && !snapshot.networks.is_empty() => {
                let count = snapshot.networks.len();
                (format!("{count} network{}", if count == 1 { "" } else { "s" }), true)
            }
            None => (String::new(), true),
        };
        let settings = FooterAction {
            title: "Network settings".into(),
            enabled: true,
            action: tool("settings", serde_json::json!({})),
            ..FooterAction::default()
        };
        let wifi = snapshot.wifi_device.is_some();
        // A prompt takes the list's place without changing the card's size.
        let list = LIST_HEADER
            + if snapshot.wired.is_some() { ROW_H + 4.0 } else { 0.0 }
            + ROWS as f64 * ROW_H
            + 8.0
            + FOOTER_H;
        Some(Block {
            title: if wifi { "Wi-Fi" } else { "Network" }.into(),
            summary,
            width: Some(340.0),
            inset: Some(10.0),
            rule: true,
            min_height: self.network_listing().then_some(list),
            switch: wifi.then(|| Switch {
                checked: snapshot.wifi_enabled && snapshot.wifi_hardware,
                pending: false,
                action: if snapshot.wifi_hardware { tool("wifi", serde_json::json!({})) } else { None },
            }),
            views: vec![crate::panel::block::View { title: "Networks".into(), items }],
            footer: Some(Footer { text, good, actions: vec![settings] }),
            ..Block::default()
        })
    }
}

/// An SSID's bytes as hex, so any SSID can travel in a tool's arguments.
fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn from_hex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len()).step_by(2).map(|start| u8::from_str_radix(text.get(start..start + 2)?, 16).ok()).collect()
}

/// The `glyph:` name of the signal icon for a strength in percent.
fn signal_name(strength: u8) -> &'static str {
    match strength {
        0..=24 => "glyph:wifi-0",
        25..=49 => "glyph:wifi-1",
        50..=74 => "glyph:wifi-2",
        _ => "glyph:wifi-3",
    }
}

/// What `tileception msg network status` prints.
fn status_text(snapshot: &Snapshot) -> String {
    let mut out = String::new();
    if let Some(link) = snapshot.wired {
        let state = match link {
            Link::Connected => "connected",
            Link::Connecting => "connecting",
            Link::Idle => "not connected",
        };
        out.push_str(&format!("Wired: {state}\n"));
    }
    if snapshot.wifi_device.is_none() {
        if snapshot.wired.is_none() {
            out.push_str("No network devices\n");
        }
        return out;
    }
    let wifi = match snapshot.current() {
        _ if !snapshot.wifi_hardware => "off (hardware switch or airplane mode)".to_string(),
        _ if !snapshot.wifi_enabled => "off".to_string(),
        Some(network) if network.link == Link::Connected => format!("connected to {}", network.name()),
        Some(network) => format!("connecting to {}", network.name()),
        None => "not connected".to_string(),
    };
    out.push_str(&format!("Wi-Fi: {wifi}\n"));
    for network in &snapshot.networks {
        let mark = if network.link == Link::Idle { ' ' } else { '*' };
        let detail = detail(network, false).to_lowercase();
        out.push_str(&format!("{mark} {:>3}%  {}  ({detail})\n", network.strength, network.name()));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_passwords_as_wpa_does() {
        assert!(!valid_password("short"));
        assert!(valid_password("eight ch"));
        assert!(valid_password(&"x".repeat(63)));
        assert!(!valid_password(&"x".repeat(64)));
        assert!(valid_password(&"ab12".repeat(16)));
        assert!(valid_password("wachtwoord\u{e9}"));
    }

    #[test]
    fn rows_say_what_a_click_would_do() {
        let network = Wifi {
            ssid: b"Cafe".to_vec(),
            access_point: "/ap/1".into(),
            strength: 80,
            security: Security::Password { sae: false },
            saved: None,
            link: Link::Idle,
        };
        assert_eq!(detail(&network, false), "Secured");
        assert_eq!(detail(&network, true), "Connecting\u{2026}");
        assert_eq!(detail(&Wifi { saved: Some("/s/1".into()), ..network.clone() }, false), "Saved");
        assert_eq!(detail(&Wifi { link: Link::Connected, ..network.clone() }, true), "Connected");
        assert_eq!(signal(10), glyph::WIFI_0);
        assert_eq!(signal(80), glyph::WIFI);
    }
}
