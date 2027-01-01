//! What `computer-mcp` reads from the accessibility bus (AT-SPI): the
//! buttons, fields and links in the windows on screen, with names and
//! places, and pressing or filling them without a pointer or keyboard.
//!
//! Programs give their controls' places relative to their own window: on
//! Wayland they do not know where it is. The compositor's window list says
//! where each window is drawn and at what scale, and which process it
//! belongs to; the window's AT-SPI frame is found by that process and its
//! title. Pressing through AT-SPI also reaches programs that do not take
//! the agent's own seat, such as Chromium-based ones.

use std::{collections::HashMap, time::Duration};

use serde_json::Value;
use zbus::{
    blocking::Connection,
    zvariant::{OwnedObjectPath, OwnedValue},
};

/// Roles an agent can act on: buttons, fields, links, menu items, tabs.
const ROLES: [u32; 17] = [43, 62, 7, 44, 88, 79, 40, 61, 11, 35, 8, 45, 37, 32, 91, 51, 52];
const SHOWING: u32 = 25;
const MATCH_ALL: i32 = 1;
const MATCH_ANY: i32 = 2;
const MATCH_NONE: i32 = 3;
const SORT_CANONICAL: u32 = 1;
const COORDS_WINDOW: u32 = 1;
/// The most objects looked at in a window that cannot be searched in one call.
const WALK_LIMIT: usize = 3000;
/// The most elements listed for a window.
const PER_WINDOW: usize = 150;

const ACCESSIBLE: &str = "org.a11y.atspi.Accessible";

/// A control in a window on screen.
#[derive(Debug, Clone, PartialEq)]
pub struct Element {
    pub window: u64,
    pub role: String,
    pub name: String,
    /// Where it is on screen, in screen coordinates: x, y, width, height.
    pub rect: (f64, f64, f64, f64),
    pub(crate) bus: String,
    pub(crate) path: OwnedObjectPath,
}

impl Element {
    pub fn centre(&self) -> (f64, f64) {
        (self.rect.0 + self.rect.2 / 2.0, self.rect.1 + self.rect.3 / 2.0)
    }
}

type Rule = (Vec<i32>, i32, HashMap<String, String>, i32, Vec<i32>, i32, Vec<String>, i32, bool);

/// The rule for `Collection.GetMatches`: showing objects in one of [`ROLES`].
fn rule() -> Rule {
    let states = bits(&[SHOWING], 2);
    let roles = bits(&ROLES, 4);
    (states, MATCH_ALL, HashMap::new(), MATCH_NONE, roles, MATCH_ANY, Vec::new(), MATCH_NONE, false)
}

/// AT-SPI's sets of states and roles: bit `n` of 32-bit word `n / 32`.
fn bits(numbers: &[u32], words: usize) -> Vec<i32> {
    let mut set = vec![0u32; words];
    for number in numbers {
        if let Some(word) = set.get_mut((number / 32) as usize) {
            *word |= 1 << (number % 32);
        }
    }
    set.into_iter().map(|word| word as i32).collect()
}

fn has(states: &[u32], state: u32) -> bool {
    states.get((state / 32) as usize).is_some_and(|word| word & (1 << (state % 32)) != 0)
}

/// Calls a method of a program on the accessibility bus.
fn call<B, R>(connection: &Connection, bus: &str, path: &str, interface: &str, method: &str, body: &B) -> Option<R>
where
    B: serde::Serialize + zbus::zvariant::DynamicType,
    R: for<'d> serde::Deserialize<'d> + zbus::zvariant::Type,
{
    let reply = connection.call_method(Some(bus), path, Some(interface), method, body).ok()?;
    reply.body().deserialize().ok()
}

/// A connection to the accessibility bus.
pub struct Atspi {
    bus: Connection,
}

impl Atspi {
    /// Connects, switching accessibility on as a screen reader does: some
    /// programs, Chromium among them, only show their controls then.
    pub fn connect() -> Result<Atspi, String> {
        let session = Connection::session().map_err(|error| error.to_string())?;
        let enable = zbus::zvariant::Value::from(true);
        let _ = session.call_method(
            Some("org.a11y.Bus"),
            "/org/a11y/bus",
            Some("org.freedesktop.DBus.Properties"),
            "Set",
            &("org.a11y.Status", "IsEnabled", enable),
        );
        let address: String = session
            .call_method(Some("org.a11y.Bus"), "/org/a11y/bus", Some("org.a11y.Bus"), "GetAddress", &())
            .and_then(|reply| reply.body().deserialize())
            .map_err(|error| format!("no accessibility bus: {error}"))?;
        let bus = zbus::blocking::connection::Builder::address(address.as_str())
            .and_then(|builder| builder.method_timeout(Duration::from_secs(1)).build())
            .map_err(|error| format!("accessibility bus: {error}"))?;
        Ok(Atspi { bus })
    }

    fn call<B, R>(&self, bus: &str, path: &str, interface: &str, method: &str, body: &B) -> Option<R>
    where
        B: serde::Serialize + zbus::zvariant::DynamicType,
        R: for<'d> serde::Deserialize<'d> + zbus::zvariant::Type,
    {
        call(&self.bus, bus, path, interface, method, body)
    }

    /// The controls of the windows on screen in the compositor's list. Once
    /// `cancelled`, programs are not asked anything more.
    pub fn elements(&self, windows: &[Value], cancelled: &dyn Fn() -> bool) -> Vec<Element> {
        Scan { bus: &self.bus, cancelled }.elements(windows)
    }

    /// Presses a control: its first action, a click or activation.
    pub fn press(&self, element: &Element) -> Result<(), String> {
        let done: Option<bool> =
            self.call(&element.bus, element.path.as_str(), "org.a11y.atspi.Action", "DoAction", &(0i32,));
        match done {
            Some(true) => Ok(()),
            _ => Err(format!("{} {:?} could not be pressed", element.role, element.name)),
        }
    }

    /// Replaces the text of a field.
    pub fn fill(&self, element: &Element, text: &str) -> Result<(), String> {
        let done: Option<bool> =
            self.call(&element.bus, element.path.as_str(), "org.a11y.atspi.EditableText", "SetTextContents", &(text,));
        match done {
            Some(true) => Ok(()),
            Some(false) => Err(format!("{} {:?} rejected the text", element.role, element.name)),
            // Chromium-based programs offer no editable text this way.
            None => Err(format!(
                "{} {:?} cannot be filled through accessibility (Chromium-based programs do not support EditableText)",
                element.role, element.name
            )),
        }
    }
}

/// A search for the controls on screen: many small questions, one at a time.
struct Scan<'a> {
    bus: &'a Connection,
    /// Once true, every question counts as unanswered, so the search runs
    /// out without asking programs anything more.
    cancelled: &'a dyn Fn() -> bool,
}

impl Scan<'_> {
    fn call<B, R>(&self, bus: &str, path: &str, interface: &str, method: &str, body: &B) -> Option<R>
    where
        B: serde::Serialize + zbus::zvariant::DynamicType,
        R: for<'d> serde::Deserialize<'d> + zbus::zvariant::Type,
    {
        if (self.cancelled)() {
            return None;
        }
        call(self.bus, bus, path, interface, method, body)
    }

    fn children(&self, bus: &str, path: &str) -> Vec<(String, OwnedObjectPath)> {
        self.call(bus, path, ACCESSIBLE, "GetChildren", &()).unwrap_or_default()
    }

    fn name(&self, bus: &str, path: &str) -> String {
        let value: Option<OwnedValue> =
            self.call(bus, path, "org.freedesktop.DBus.Properties", "Get", &(ACCESSIBLE, "Name"));
        value.and_then(|value| String::try_from(value).ok()).unwrap_or_default()
    }

    fn pid(&self, bus: &str) -> Option<u32> {
        self.call(
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "GetConnectionUnixProcessID",
            &(bus,),
        )
    }

    /// The controls of the windows on screen in the compositor's list.
    fn elements(&self, windows: &[Value]) -> Vec<Element> {
        let apps: Vec<(String, u32)> = self
            .children("org.a11y.atspi.Registry", "/org/a11y/atspi/accessible/root")
            .into_iter()
            .filter_map(|(bus, _)| self.pid(&bus).map(|pid| (bus, pid)))
            .collect();
        let mut found = Vec::new();
        for window in windows {
            let Some(place) = Place::from_window(window) else { continue };
            let Some(pid) = window["pid"].as_u64() else { continue };
            let title = window["title"].as_str().unwrap_or_default();
            for (bus, _) in apps.iter().filter(|(_, app_pid)| u64::from(*app_pid) == pid) {
                if let Some(frame) = self.frame(bus, title) {
                    found.extend(self.controls(bus, &frame, &place));
                    break;
                }
            }
        }
        found
    }

    /// The window of an application that has this title.
    fn frame(&self, bus: &str, title: &str) -> Option<String> {
        let frames = self.children(bus, "/org/a11y/atspi/accessible/root");
        let named: Vec<(String, String)> =
            frames.into_iter().map(|(_, path)| (self.name(bus, path.as_str()), path.to_string())).collect();
        let exact = named.iter().find(|(name, _)| name == title);
        // Browsers add their own name to the window's title.
        let within = || named.iter().find(|(name, _)| !name.is_empty() && title.contains(name.as_str()));
        let only = || (named.len() == 1).then(|| &named[0]);
        exact.or_else(within).or_else(only).map(|(_, path)| path.clone())
    }

    /// The controls showing in a window, placed on screen.
    fn controls(&self, bus: &str, frame: &str, place: &Place) -> Vec<Element> {
        let matched: Option<Vec<(String, OwnedObjectPath)>> =
            self.call(bus, frame, "org.a11y.atspi.Collection", "GetMatches", &(rule(), SORT_CANONICAL, 0i32, true));
        let objects = match matched {
            Some(objects) => objects.into_iter().map(|(_, path)| path).collect(),
            // GTK 4 cannot be searched in one call: walk its tree.
            None => self.walk(bus, frame),
        };
        let mut elements = Vec::new();
        for path in objects {
            let path_text = path.as_str();
            let extents: Option<(i32, i32, i32, i32)> =
                self.call(bus, path_text, "org.a11y.atspi.Component", "GetExtents", &(COORDS_WINDOW,));
            let Some((x_pos, y_pos, width, height)) = extents.filter(|extents| extents.2 > 0 && extents.3 > 0) else {
                continue;
            };
            let rect = place.on_screen((x_pos, y_pos, width, height));
            if !place.shows(rect) {
                continue;
            }
            let role: String = self.call(bus, path_text, ACCESSIBLE, "GetRoleName", &()).unwrap_or_default();
            let name = self.name(bus, path_text);
            elements.push(Element { window: place.window, role, name, rect, bus: bus.to_string(), path });
            if elements.len() >= PER_WINDOW {
                break;
            }
        }
        elements
    }

    /// Showing objects in [`ROLES`] under `root`, looking at no more than
    /// [`WALK_LIMIT`] and skipping what does not show.
    fn walk(&self, bus: &str, root: &str) -> Vec<OwnedObjectPath> {
        let mut found = Vec::new();
        let mut queue = std::collections::VecDeque::from(self.children(bus, root));
        let mut looked = 0;
        while let Some((_, path)) = queue.pop_front() {
            looked += 1;
            if looked > WALK_LIMIT {
                break;
            }
            let states: Vec<u32> = self.call(bus, path.as_str(), ACCESSIBLE, "GetState", &()).unwrap_or_default();
            if !has(&states, SHOWING) {
                continue;
            }
            let role: u32 = self.call(bus, path.as_str(), ACCESSIBLE, "GetRole", &()).unwrap_or_default();
            queue.extend(self.children(bus, path.as_str()));
            if ROLES.contains(&role) {
                found.push(path);
            }
        }
        found
    }
}

/// Where a window is drawn, from the compositor's list.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Place {
    window: u64,
    rect: (f64, f64, f64, f64),
    /// Screen coordinates per window coordinate.
    scale: (f64, f64),
}

impl Place {
    fn from_window(window: &Value) -> Option<Place> {
        if window["x11"].as_bool() == Some(true) {
            // An X11 program knows its place, but it is in X's coordinates.
            return None;
        }
        let rect: Vec<f64> = window["rect"].as_array()?.iter().filter_map(Value::as_f64).collect();
        let size: Vec<f64> = window["size"].as_array()?.iter().filter_map(Value::as_f64).collect();
        let [x_pos, y_pos, width, height] = rect[..] else { return None };
        let [own_w, own_h] = size[..] else { return None };
        if own_w <= 0.0 || own_h <= 0.0 {
            return None;
        }
        Some(Place {
            window: window["id"].as_u64()?,
            rect: (x_pos, y_pos, width, height),
            scale: (width / own_w, height / own_h),
        })
    }

    fn on_screen(&self, (x_pos, y_pos, width, height): (i32, i32, i32, i32)) -> (f64, f64, f64, f64) {
        (
            self.rect.0 + f64::from(x_pos) * self.scale.0,
            self.rect.1 + f64::from(y_pos) * self.scale.1,
            f64::from(width) * self.scale.0,
            f64::from(height) * self.scale.1,
        )
    }

    /// Whether the middle of a rectangle is inside the window.
    fn shows(&self, rect: (f64, f64, f64, f64)) -> bool {
        let (centre_x, centre_y) = (rect.0 + rect.2 / 2.0, rect.1 + rect.3 / 2.0);
        centre_x >= self.rect.0
            && centre_y >= self.rect.1
            && centre_x <= self.rect.0 + self.rect.2
            && centre_y <= self.rect.1 + self.rect.3
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test assertions should fail immediately on unexpected errors")]
mod tests {
    use std::{cell::Cell, os::unix::net::UnixStream};

    use serde_json::json;

    use super::*;

    /// A program whose every object shows and has two children, so a walk
    /// through it goes on to [`WALK_LIMIT`]. Ends when the scanner hangs up.
    fn endless_program(socket: UnixStream) {
        let bus = zbus::blocking::connection::Builder::async_io_unix_stream(socket)
            .server(zbus::Guid::generate())
            .and_then(|builder| builder.p2p().build())
            .unwrap();
        let child = || (":1.5", OwnedObjectPath::try_from("/child").unwrap());
        for message in zbus::blocking::MessageIterator::from(&bus) {
            let Ok(message) = message else { break };
            let header = message.header();
            let sent = match header.member().unwrap().as_str() {
                "GetChildren" => bus.reply(&header, &vec![child(), child()]),
                "GetState" => bus.reply(&header, &vec![1u32 << SHOWING, 0]),
                _ => bus.reply(&header, &ROLES[0]),
            };
            if sent.is_err() {
                break;
            }
        }
    }

    #[test]
    fn a_cancelled_scan_asks_nothing_more() {
        let (ours, theirs) = UnixStream::pair().unwrap();
        let program = std::thread::spawn(move || endless_program(theirs));
        let bus = zbus::blocking::connection::Builder::async_io_unix_stream(ours).p2p().build().unwrap();
        // Cancelled once ten questions were asked.
        let asked = Cell::new(0);
        let cancelled = || {
            if asked.get() == 10 {
                return true;
            }
            asked.set(asked.get() + 1);
            false
        };
        let found = Scan { bus: &bus, cancelled: &cancelled }.walk(":1.5", "/root");
        // The root's children, then three questions for each object.
        assert_eq!(found.len(), 3);
        bus.close().unwrap();
        program.join().unwrap();
    }

    #[test]
    fn states_and_roles_are_bit_sets() {
        assert_eq!(bits(&[SHOWING], 2), vec![1 << 25, 0]);
        // Links (88) and tree items (91) are in the third word.
        let roles = bits(&[88, 91], 4);
        assert_eq!(roles[2], (1 << 24) | (1 << 27));
        assert!(has(&[1 << 25, 0], SHOWING));
        assert!(!has(&[0, 0], SHOWING));
    }

    #[test]
    fn controls_are_placed_where_the_window_is_drawn_and_scaled() {
        let window = json!({ "id": 7, "rect": [100, 50, 300, 200], "size": [600, 400], "pid": 1, "x11": false });
        let place = Place::from_window(&window).unwrap();
        assert_eq!(place.scale, (0.5, 0.5));
        assert_eq!(place.on_screen((40, 20, 100, 30)), (120.0, 60.0, 50.0, 15.0));
        assert!(place.shows((120.0, 60.0, 50.0, 15.0)));
        assert!(!place.shows((500.0, 60.0, 50.0, 15.0)));
    }

    #[test]
    fn off_screen_and_x11_windows_have_no_place() {
        assert_eq!(Place::from_window(&json!({ "id": 1, "size": [10, 10] })), None);
        assert_eq!(Place::from_window(&json!({ "id": 1, "rect": [0, 0, 5, 5], "size": [10, 10], "x11": true })), None);
    }
}
