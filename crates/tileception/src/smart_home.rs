//! Moving users of the smart home that used to be built in to the
//! `tileception-home` plugin: installing its package, and rewriting the old
//! `[home]` section and key bindings.
//!
//! Someone with `[home] enabled = true` gets the package through the update
//! manager, which asks for a password; nothing in the config changes before
//! the plugin is there. When that fails or is called off, the next start
//! offers it again. Every step can be repeated: once the config is
//! rewritten, nothing here runs any more.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use tileception_notify::Urgency;
use toml_edit::{DocumentMut, Item, Value};

use crate::{Tileception, plugins::PluginConfig, updates::Task};

/// The plugin's id, which the built-in smart home had too.
const PLUGIN: &str = "home";
/// The plugin's program and Debian package.
const PROGRAM: &str = "tileception-home";
/// Lets a nested or headless instance move its config, for tests.
pub const VARIABLE: &str = "TILECEPTION_MOVE_SMART_HOME";
/// How long after the start the move begins, and how often it looks again
/// while something else has to finish first.
const DELAY: Duration = Duration::from_secs(5);
const SUMMARY: &str = "Smart home";

/// The old `[home]` section, still read so that it can be moved.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct HomeConfig {
    pub enabled: Option<bool>,
    /// The device file, when it is not the usual one.
    pub devices: Option<String>,
}

/// What runs as the `home` plugin now.
#[derive(Debug, PartialEq, Eq)]
enum Found {
    Missing,
    /// The `tileception-home` program.
    Ours,
    /// A plugin of the user's own with that id, which is left alone.
    Other,
}

/// Whether a program is the smart home plugin's own.
fn is_ours(command: &str) -> bool {
    Path::new(command).file_name().is_some_and(|name| name == PROGRAM)
}

/// Keeps the plugin off for someone who had switched the built-in smart home
/// off, with `[home] enabled = false`: its package is installed for everyone
/// on the computer. `[plugins.home] enabled` goes before the old switch.
/// Returns what to tell the user when it does so.
pub(crate) fn keep_off(plugin_id: &str, plugin: &mut PluginConfig) -> Option<String> {
    let ours = plugin_id == PLUGIN && plugin.command.as_deref().is_some_and(is_ours);
    if !ours || plugin.enabled.is_some() {
        return None;
    }
    plugin.enabled = Some(false);
    Some(format!(
        "Plugin {PLUGIN}: off because of [home] enabled = false; to use it, run `tileception config set \
         plugins.{PLUGIN}.enabled true`"
    ))
}

fn found(plugins: &[(String, PluginConfig)]) -> Found {
    let command = plugins.iter().find(|(plugin_id, _)| plugin_id == PLUGIN).and_then(|(_, config)| {
        // `[plugins.home]` alone, without the plugin, has no command.
        config.command.as_deref()
    });
    match command {
        None => Found::Missing,
        Some(command) if is_ours(command) => Found::Ours,
        Some(_) => Found::Other,
    }
}

/// Whether this Tileception came from its Debian package, so that the
/// plugin does too.
fn packaged() -> bool {
    crate::bundled::exe().is_ok_and(|exe| exe == "/usr/bin/tileception")
        && Path::new("/var/lib/dpkg/info/tileception.list").exists()
}

/// How to install the plugin by hand.
fn install_hint() -> String {
    if packaged() { format!("sudo apt install {PROGRAM}") } else { "SMART_HOME=yes ./install-session.sh".into() }
}

/// A key binding that used the built-in smart home, as the plugin takes it.
/// `None` for any other line.
pub fn binding(line: &str) -> Option<String> {
    let (verb, text) = line.trim().split_once(char::is_whitespace).unwrap_or((line.trim(), ""));
    if verb != "home" {
        return None;
    }
    let text = text.trim();
    Some(match text {
        "enable" => "spawn tileception config set plugins.home.enabled true".into(),
        "disable" => "spawn tileception config set plugins.home.enabled false".into(),
        text => {
            let text = if text.is_empty() { "status" } else { text };
            format!("plugin home command {}", serde_json::json!({ "text": text }))
        }
    })
}

/// What to say to `tileception msg home ...`, which is gone.
pub fn moved_command(text: &str) -> String {
    let line = binding(&format!("home {text}")).unwrap_or_default();
    let instead = match line.strip_prefix("spawn ") {
        Some(command) => command.to_string(),
        None => match line.strip_prefix("plugin home command ") {
            Some(arguments) => {
                format!("tileception msg plugin home command '{}'", arguments.replace('\'', r"'\''"))
            }
            None => line,
        },
    };
    format!(
        "`home` has moved to the smart home plugin. Use `{instead}`. If the plugin is not installed, run `{}`.",
        install_hint()
    )
}

/// What to say to `tileception home ...`, which is gone.
pub fn moved_program(args: &[String]) -> String {
    let command = args.first().filter(|command| matches!(command.as_str(), "import" | "status" | "simulate"));
    let instead = command.map_or(PROGRAM.to_string(), |command| format!("{PROGRAM} {command}"));
    format!(
        "this has moved to the smart home plugin. Use `{instead}`. If it is not installed, run `{}`.",
        install_hint()
    )
}

/// Lines the config template once had about `[home]`. They go with the
/// section; other comments stay.
const TEMPLATE: [&str; 9] = [
    "# Tuya lights, plugs and air conditioners in the notification panel (Super+N),",
    "# controlled on the local network. Set up in Settings > Smart home, or run",
    "# `tileception home import`, once to fetch your devices, rooms and local keys",
    "# from the Tuya IoT Platform; importing switches this on.",
    "# controlled on the local network. Run `tileception home import` once to fetch",
    "# your devices, rooms and local keys from the Tuya IoT Platform.",
    "# Where the import saved them (this is the default).",
    "# Where `tileception home import` saved them (this is the default).",
    "# devices = \"~/.config/tileception/home-devices.json\"",
];

/// The device file the plugin uses when it is not told of another.
fn usual_devices() -> PathBuf {
    crate::config::path().with_file_name("home-devices.json")
}

/// The config with the old smart home moved to the plugin's settings, or
/// `None` when there is nothing to move: no `[home]`, or it is switched off.
fn moved(text: &str, usual: &Path) -> Result<Option<String>, String> {
    let doc: DocumentMut = text.parse().map_err(|error| format!("{error}"))?;
    let setting = |name: &str| doc.get(PLUGIN).and_then(|home| home.get(name)).and_then(Item::as_value);
    if setting("enabled").and_then(Value::as_bool) != Some(true) {
        return Ok(None);
    }
    let devices = setting("devices").and_then(Value::as_str).map(str::to_string);
    let mut doc: DocumentMut = without_section(text, &doc).parse().map_err(|error| format!("{error}"))?;

    if let Some(binds) = doc.get_mut("binds").and_then(Item::as_table_like_mut) {
        for (_, item) in binds.iter_mut() {
            match item.as_value_mut() {
                Some(Value::Array(lines)) => lines.iter_mut().for_each(move_binding),
                Some(value) => move_binding(value),
                None => {}
            }
        }
    }

    // The arguments of a user who overrode the built-in plugin's own.
    let own = doc
        .get("plugins")
        .and_then(|plugins| plugins.get(PLUGIN))
        .and_then(|home| home.get("args"))
        .and_then(Item::as_array)
        .map(|args| args.iter().filter_map(Value::as_str).map(str::to_string).collect::<Vec<_>>());
    let args = match own {
        Some(own) if own.first().is_some_and(|word| word == "plugin") => {
            Some(["serve".to_string()].into_iter().chain(own.into_iter().skip(2)).collect())
        }
        Some(_) => None,
        None => devices
            .filter(|devices| crate::wallpaper::expand_home(devices) != usual)
            .map(|devices| vec!["serve".to_string(), "--devices".into(), devices]),
    };
    if let Some(args) = args {
        let args: toml_edit::Array = args.iter().map(String::as_str).collect();
        crate::config_edit::plugin_table(&mut doc, PLUGIN)?["args"] = toml_edit::value(args);
    }
    Ok(Some(doc.to_string()))
}

fn move_binding(value: &mut Value) {
    if let Some(line) = value.as_str().and_then(binding) {
        let decor = value.decor().clone();
        *value = Value::from(line);
        *value.decor_mut() = decor;
    }
}

/// The text without `[home]`, keeping the user's comments in and around it.
fn without_section(text: &str, doc: &DocumentMut) -> String {
    let note = |name: &str| {
        let value = doc.get(PLUGIN)?.get(name)?.as_value()?;
        let note = value.decor().suffix()?.as_str()?.trim();
        (!note.is_empty()).then(|| note.to_string())
    };
    let mut kept: Vec<String> = Vec::new();
    let (mut inside, mut removed) = (false, false);
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            inside = trimmed.split('#').next().is_some_and(|heading| heading.trim() == "[home]");
            if inside {
                removed = true;
                continue;
            }
        }
        if inside {
            if TEMPLATE.contains(&trimmed) {
                continue;
            }
            let name = trimmed.split('=').next().unwrap_or_default().trim();
            if matches!(name, "enabled" | "devices") {
                kept.extend(note(name));
                continue;
            }
        }
        // The section leaves no double gap behind.
        if removed && trimmed.is_empty() && kept.last().is_none_or(|last| last.trim().is_empty()) {
            continue;
        }
        kept.push(line.to_string());
    }
    let mut result = kept.join("\n");
    if text.ends_with('\n') && !result.is_empty() {
        result.push('\n');
    }
    // Checked against the document: written as `home = { ... }`, or with a
    // string that looks like a heading, it is taken out as TOML instead.
    let mut expected = doc.clone();
    expected.remove(PLUGIN);
    let same = |text: &str| toml::from_str::<toml::Table>(text).ok() == toml::from_str(&expected.to_string()).ok();
    if same(&result) { result } else { expected.to_string() }
}

/// Rewrites the config at `path`; `false` when there was nothing to move.
/// An error leaves the file as it was.
fn move_config(path: &Path, usual: &Path) -> Result<bool, String> {
    let metadata = std::fs::symlink_metadata(path).map_err(|error| error.to_string())?;
    let text = std::fs::read_to_string(path).map_err(|error| error.to_string())?;
    let Some(result) = moved(&text, usual)? else { return Ok(false) };
    if metadata.is_symlink() {
        return Err("it is a link".into());
    }
    std::fs::OpenOptions::new().append(true).open(path).map_err(|error| error.to_string())?;
    // Mistakes that were there already are the user's to fix.
    let problems = |text: &str| crate::config::Config::parse_lenient(text).map(|(_, problems)| problems.len());
    if problems(&result)? > problems(&text)? {
        return Err("the result would be invalid".into());
    }
    let new = path.with_extension("toml.new");
    std::fs::write(&new, result)
        .and_then(|()| std::fs::set_permissions(&new, metadata.permissions()))
        .and_then(|()| std::fs::rename(&new, path))
        .map_err(|error| {
            let _ = std::fs::remove_file(&new);
            error.to_string()
        })?;
    Ok(true)
}

/// What to change by hand in a config that cannot be written.
fn by_hand(home: &HomeConfig, usual: &Path) -> String {
    let args = home.devices.as_ref().filter(|devices| crate::wallpaper::expand_home(devices) != usual);
    match args {
        Some(devices) => format!(
            "In config.toml, remove [home] and add args = {} under [plugins.home].",
            Value::from(["serve", "--devices", devices].into_iter().collect::<toml_edit::Array>())
        ),
        None => "In config.toml, remove the [home] section.".into(),
    }
}

impl Tileception {
    /// Starts moving a built-in smart home that was in use to the plugin,
    /// once everything it needs is running.
    pub fn start_smart_home_move(&mut self) {
        if !self.smart_home_waiting() {
            return;
        }
        let timer = Timer::from_duration(DELAY);
        let started = self.loop_handle.insert_source(timer, |_, _, state| {
            if state.smart_home_move() { TimeoutAction::Drop } else { TimeoutAction::ToDuration(DELAY) }
        });
        if let Err(error) = started {
            tracing::warn!("could not move the smart home: {error}");
        }
    }

    /// Whether the config still has a built-in smart home in use.
    fn smart_home_waiting(&self) -> bool {
        let file = &self.config.file;
        file.home.as_ref().is_some_and(|home| home.enabled == Some(true))
            && file.plugins.get(PLUGIN).and_then(|plugin| plugin.enabled) != Some(false)
    }

    /// Moves the config, or asks to install the plugin first. `false` when
    /// it has to wait.
    fn smart_home_move(&mut self) -> bool {
        if !self.smart_home_waiting() {
            return true;
        }
        if self.is_locked() || self.password_prompt.is_some() || self.updates.busy() {
            return false;
        }
        match found(&crate::plugins::discover(self.plugin_settings()).0) {
            Found::Ours => self.smart_home_move_config(),
            Found::Other => {}
            Found::Missing => self.smart_home_install(),
        }
        true
    }

    fn smart_home_install(&mut self) {
        let by_hand = format!("To keep using it, run {} and log in again.", install_hint());
        if !packaged() || !self.updates_available() {
            let body = format!("Smart home is now a separate plugin. {by_hand}");
            return self.notify_locally(SUMMARY, &body, Urgency::Normal);
        }
        self.notify_locally(
            SUMMARY,
            "It is now a separate package. Enter your password to install it and keep your devices and shortcuts, or \
             cancel to decide at the next login.",
            Urgency::Normal,
        );
        if let Err(error) = self.updates_start(Task::Add(vec![PROGRAM.into()])) {
            tracing::warn!("could not install {PROGRAM}: {error}");
            self.notify_locally(
                SUMMARY,
                &format!("Could not install the package: {error}. {by_hand}"),
                Urgency::Normal,
            );
        }
    }

    /// The update manager is done installing packages. Without the plugin,
    /// nothing changes and the next start asks again.
    pub(crate) fn smart_home_installed(&mut self, task: &Task) {
        if !matches!(task, Task::Add(names) if names.iter().any(|name| name == PROGRAM)) {
            return;
        }
        if self.smart_home_waiting() && found(&crate::plugins::discover(self.plugin_settings()).0) == Found::Ours {
            self.smart_home_move_config();
        } else if let Err(error) = self.reload_plugins() {
            tracing::warn!("{error}");
        }
    }

    fn smart_home_move_config(&mut self) {
        let path = crate::config::path();
        let usual = usual_devices();
        match move_config(&path, &usual) {
            Ok(true) => {
                tracing::info!("moved [home] to the smart home plugin in {}", path.display());
                if let Err(error) = self.reload_config() {
                    tracing::warn!("config: {error}");
                }
                self.notify_locally(
                    SUMMARY,
                    "Smart home now runs as a plugin. Your settings and shortcuts were moved.",
                    Urgency::Low,
                );
            }
            Ok(false) => {}
            Err(error) => {
                tracing::warn!("could not move [home] in {}: {error}", path.display());
                let home = self.config.file.home.clone().unwrap_or_default();
                // What to do first: a banner cuts off long text.
                let body = format!("{} Tileception could not do this itself: {error}.", by_hand(&home, &usual));
                self.notify_locally(SUMMARY, &body, Urgency::Normal);
            }
        }
        if let Err(error) = self.reload_plugins() {
            tracing::warn!("{error}");
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test setup and assertions")]
mod tests {
    use super::*;
    use crate::config::Config;

    const USUAL: &str = "/home/r/.config/tileception/home-devices.json";

    fn move_text(text: &str) -> Option<String> {
        moved(text, Path::new(USUAL)).unwrap()
    }

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("tileception-smart-home-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Folder(dir)
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_config_moves_with_its_comments() {
        let text = "\
# My setup
[general]
gap = 8 # tight

# The lamps
[home]
# Tuya lights, plugs and air conditioners in the notification panel (Super+N),
enabled = true # since May
# On the NAS
devices = \"~/nas/home.json\"

[binds]
\"Super+L\" = \"home toggle Desk lamp\" # desk
\"Super+K\" = [\"home all-off\", \"lock\"]
\"Super+J\" = \"spawn home\"

[plugins.home.lock]
enabled = false
";
        let result = move_text(text).unwrap();
        for kept in
            ["# My setup", "gap = 8 # tight", "# The lamps", "# since May", "# On the NAS", "# desk", "\"spawn home\""]
        {
            assert!(result.contains(kept), "{kept} in {result}");
        }
        assert!(!result.contains("[home]") && !result.contains("Tuya"), "{result}");
        assert!(result.contains(r#"plugin home command {"text":"toggle Desk lamp"}"#), "{result}");
        let config = Config::parse(&result).unwrap();
        assert_eq!(config.file.home, None);
        let plugin = &config.file.plugins["home"];
        assert_eq!(plugin.args.as_deref().unwrap(), ["serve", "--devices", "~/nas/home.json"]);
        assert!(!plugin.on_lock_screen() && plugin.command.is_none());
        // Moved once, it stays as it is.
        assert_eq!(move_text(&result), None);
    }

    #[test]
    fn the_template_section_goes_entirely() {
        let template = "\
[theme]
radius = 12

[home]
# Tuya lights, plugs and air conditioners in the notification panel (Super+N),
# controlled on the local network. Set up in Settings > Smart home, or run
# `tileception home import`, once to fetch your devices, rooms and local keys
# from the Tuya IoT Platform; importing switches this on.
enabled = true
# Where the import saved them (this is the default).
# devices = \"~/.config/tileception/home-devices.json\"

[battery]
alerts = true
";
        assert_eq!(move_text(template).unwrap(), "[theme]\nradius = 12\n\n[battery]\nalerts = true\n");
        // The usual device file needs no argument.
        let usual = format!("[home]\nenabled = true\ndevices = \"{USUAL}\"\n");
        assert_eq!(move_text(&usual).unwrap(), "");
    }

    #[test]
    fn other_spellings_move_too() {
        for text in [
            "home = { enabled = true, devices = \"/d.json\" }\n[theme]\nradius = 12\n",
            "home.enabled = true\nhome.devices = \"/d.json\"\n[theme]\nradius = 12\n",
            "[theme]\nradius = 12\n[ home ]\nenabled = true\ndevices = \"/d.json\"\n",
        ] {
            let result = move_text(text).unwrap();
            let config = Config::parse(&result).unwrap();
            assert_eq!(config.file.home, None, "{result}");
            assert_eq!(config.file.plugins["home"].args.as_deref().unwrap(), ["serve", "--devices", "/d.json"]);
            assert!(result.contains("radius = 12"));
        }
        // Arguments given to the built-in plugin itself.
        let text = "[home]\nenabled = true\n[plugins.home]\nargs = [\"plugin\", \"home\", \"--devices\", \"/x\"]\n";
        let config = Config::parse(&move_text(text).unwrap()).unwrap();
        assert_eq!(config.file.plugins["home"].args.as_deref().unwrap(), ["serve", "--devices", "/x"]);
    }

    #[test]
    fn a_smart_home_that_is_off_is_left_alone() {
        for text in ["", "[home]\nenabled = false\ndevices = \"/d.json\"\n", "[home]\n", "[theme]\nradius = 12\n"] {
            assert_eq!(move_text(text), None, "{text}");
        }
    }

    #[test]
    fn a_file_is_moved_once_and_keeps_its_mode() {
        use std::os::unix::fs::PermissionsExt;
        let dir = Folder::new("file");
        let path = dir.0.join("config.toml");
        std::fs::write(&path, "[home]\nenabled = true\ndevices = \"/d.json\"\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        // Left by a write that was interrupted.
        std::fs::write(path.with_extension("toml.new"), "[ho").unwrap();
        assert_eq!(move_config(&path, Path::new(USUAL)), Ok(true));
        let first = std::fs::read_to_string(&path).unwrap();
        assert!(first.contains("--devices") && !first.contains("[home]"), "{first}");
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        assert!(!path.with_extension("toml.new").exists());
        assert_eq!(move_config(&path, Path::new(USUAL)), Ok(false));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), first);
    }

    #[test]
    fn a_link_or_read_only_file_is_left_alone() {
        use std::os::unix::fs::PermissionsExt;
        let dir = Folder::new("link");
        let (real, link) = (dir.0.join("real.toml"), dir.0.join("config.toml"));
        let text = "[home]\nenabled = true\n";
        std::fs::write(&real, text).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(move_config(&link, Path::new(USUAL)).unwrap_err().contains("link"));
        assert!(link.is_symlink());
        // Root writes read-only files too.
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o400)).unwrap();
        if !tileception_updates::task::is_root() {
            assert!(move_config(&real, Path::new(USUAL)).is_err());
        }
        assert_eq!(std::fs::read_to_string(&real).unwrap(), text);
        let home = HomeConfig { enabled: Some(true), devices: Some("/d.json".into()) };
        assert!(by_hand(&home, Path::new(USUAL)).contains(r#"args = ["serve", "--devices", "/d.json"]"#));
    }

    #[test]
    fn mistakes_elsewhere_do_not_stop_the_move() {
        let dir = Folder::new("mistake");
        let path = dir.0.join("config.toml");
        std::fs::write(&path, "[theme]\nradius = \"big\"\n[home]\nenabled = true\n").unwrap();
        assert_eq!(move_config(&path, Path::new(USUAL)), Ok(true));
        assert!(std::fs::read_to_string(&path).unwrap().contains("\"big\""));
    }

    #[test]
    fn only_our_plugin_counts() {
        let plugin = |command: Option<&str>| {
            vec![(PLUGIN.to_string(), PluginConfig { command: command.map(String::from), ..PluginConfig::default() })]
        };
        assert_eq!(found(&[]), Found::Missing);
        assert_eq!(found(&plugin(None)), Found::Missing);
        assert_eq!(found(&plugin(Some("tileception-home"))), Found::Ours);
        assert_eq!(found(&plugin(Some("/home/r/.local/bin/tileception-home"))), Found::Ours);
        assert_eq!(found(&plugin(Some("my-lamps"))), Found::Other);
    }

    #[test]
    fn a_smart_home_that_was_off_stays_off() {
        let plugin =
            |command: &str, enabled| PluginConfig { command: Some(command.into()), enabled, ..PluginConfig::default() };
        let mut ours = plugin("/usr/bin/tileception-home", None);
        assert!(keep_off("home", &mut ours).unwrap().contains("plugins.home.enabled true"));
        assert_eq!(ours.enabled, Some(false));
        // The plugin's own setting wins, and other plugins are not touched.
        for (plugin_id, mut other) in [
            ("home", plugin("/usr/bin/tileception-home", Some(true))),
            ("home", plugin("my-lamps", None)),
            ("lamps", plugin("/usr/bin/tileception-home", None)),
        ] {
            let before = other.clone();
            assert_eq!(keep_off(plugin_id, &mut other), None);
            assert_eq!(other, before);
        }
        // Only a switch that is written down counts.
        let enabled = |text: &str| Config::parse(text).unwrap().file.home.and_then(|home| home.enabled);
        assert_eq!(enabled("[home]\nenabled = false\n"), Some(false));
        assert_eq!(enabled("home = { enabled = false }\n"), Some(false));
        assert_eq!(enabled("[home]\n"), None);
        assert_eq!(enabled(""), None);
    }

    #[test]
    fn old_commands_name_their_replacement() {
        assert_eq!(binding("home").unwrap(), r#"plugin home command {"text":"status"}"#);
        assert_eq!(binding("home disable").unwrap(), "spawn tileception config set plugins.home.enabled false");
        assert_eq!(binding("homes"), None);
        let said = moved_command("toggle Rob's lamp");
        assert!(said.contains(r#"tileception msg plugin home command '{"text":"toggle Rob'\''s lamp"}'"#), "{said}");
        assert!(said.contains("install"), "{said}");
        assert!(moved_command("enable").contains("`tileception config set plugins.home.enabled true`"));
        assert!(moved_program(&["import".into()]).contains("`tileception-home import`"));
        assert!(moved_program(&[]).contains("`tileception-home`"));
        // Bindings from before the plugin still run.
        let config = Config::parse("[binds]\n\"Super+F9\" = \"home toggle Lamp\"\n").unwrap();
        let bound = config.binds.iter().any(|bind| {
            bind.commands.iter().any(|command| {
                matches!(command, crate::commands::Command::Plugin { plugin, tool, arguments }
                    if plugin == "home" && tool == "command" && arguments["text"] == "toggle Lamp")
            })
        });
        assert!(bound);
    }
}
