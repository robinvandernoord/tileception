//! Bundled plugins: plugins that ship inside the `tileception` binary as
//! `tileception plugin <id>`, with manifests compiled in. They need no extra
//! packaging, work in nested and headless instances, and config changes or
//! disables them like any other plugin (`[plugins.<id>]`).

pub(crate) mod bluetooth;
mod folders;
pub(crate) mod timers;

use tileception_plugin::serve::serve;

use crate::plugins::PluginConfig;

/// The bundled plugins' ids.
pub(crate) const IDS: &[&str] = &["folders", "timers", "bluetooth"];

/// What the bundled manifests depend on in the config.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Options {
    /// `[bluetooth] reconnect = false`.
    pub bluetooth_no_reconnect: bool,
    /// Timers are not kept in the state folder: nested and headless
    /// instances share it with the desktop.
    pub timers_unsaved: bool,
}

/// The compiled-in manifests: this very executable, started as
/// `tileception plugin <id>`, highest priority first.
pub fn manifests(options: &Options) -> Result<Vec<(String, PluginConfig)>, String> {
    let exe = exe().map_err(|error| format!("Bundled plugins: {error}"))?;
    let manifest = |plugin_id: &str, extra: Vec<String>| {
        let mut args = vec!["plugin".to_string(), plugin_id.to_string()];
        args.extend(extra);
        (
            plugin_id.to_string(),
            PluginConfig { command: Some(exe.clone()), args: Some(args), ..PluginConfig::default() },
        )
    };
    let mut manifests = Vec::new();
    manifests.push(manifest("folders", Vec::new()));
    let unsaved = options.timers_unsaved.then(|| "--no-save".to_string());
    manifests.push(manifest("timers", unsaved.into_iter().collect()));
    let no_reconnect = options.bluetooth_no_reconnect.then(|| "--no-reconnect".to_string());
    let (plugin_id, mut config) = manifest("bluetooth", no_reconnect.into_iter().collect());
    config.bar = Some(crate::plugins::BarOptions::default());
    manifests.push((plugin_id, config));
    Ok(manifests)
}

/// This executable, to start again as a plugin or tool server.
pub fn exe() -> Result<String, String> {
    let exe = std::env::current_exe().map_err(|error| error.to_string())?;
    // After an upgrade replaced the binary, /proc still names the old one.
    let exe = exe.to_string_lossy();
    Ok(exe.strip_suffix(" (deleted)").unwrap_or(&exe).to_string())
}

/// Whether `config` starts this executable's bundled plugin `plugin_id`,
/// rather than a plugin installed in its place.
pub fn is_bundled(plugin_id: &str, config: &PluginConfig) -> bool {
    IDS.contains(&plugin_id)
        && config.command.as_ref().is_some_and(|command| exe().is_ok_and(|exe| *command == exe))
        && config.args.as_ref().is_some_and(|args| args.len() >= 2 && args[0] == "plugin" && args[1] == plugin_id)
}

/// Whether a plugin is Tileception's own: bundled, or the smart home's
/// own program, `tileception-home`, installed beside this executable as the
/// packages and install-session.sh put it. A plugin installed in its place
/// is not.
pub fn is_own(plugin_id: &str, config: &PluginConfig) -> bool {
    if is_bundled(plugin_id, config) {
        return true;
    }
    let Some(command) = config.command.as_deref().filter(|_| plugin_id == crate::home::PLUGIN) else { return false };
    let Some(beside) = exe().ok().and_then(|exe| Some(std::path::Path::new(&exe).parent()?.join("tileception-home")))
    else {
        return false;
    };
    let resolved = if command.contains('/') {
        Some(std::path::PathBuf::from(command))
    } else {
        std::env::var_os("PATH")
            .and_then(|path| std::env::split_paths(&path).map(|dir| dir.join(command)).find(|path| path.is_file()))
    };
    resolved.is_some_and(|path| path == beside && path.file_name().is_some_and(|name| name == "tileception-home"))
}

/// `tileception plugin <id>`: serves that plugin over stdio until stdin closes.
pub fn run(args: &[String]) -> Result<(), String> {
    match args.first().map(String::as_str) {
        Some("folders") => serve(&mut folders::Folders::default()),
        Some("bluetooth") => serve(&mut bluetooth::BluetoothPlugin::new(&args[1..])),
        Some("timers") => serve(&mut timers::TimersPlugin::new(&args[1..])),
        Some("-h" | "--help" | "help") | None => {
            println!(
                "Usage: tileception plugin <id>\n\nServes a bundled plugin over MCP on stdin and stdout; Tileception starts these itself.\nBundled plugins: {}",
                IDS.join(", ")
            );
            Ok(())
        }
        Some(other) => Err(format!("no bundled plugin {other:?}; bundled plugins: {}", IDS.join(", "))),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test assertions")]
mod tests {
    use super::*;

    #[test]
    fn manifests_start_this_binary() {
        let plain = manifests(&Options::default()).unwrap();
        let (plugin_id, config) = &plain[0];
        assert_eq!(plugin_id, "folders");
        assert_eq!(config.args.as_deref(), Some(&["plugin".to_string(), "folders".to_string()][..]));
        assert!(config.command.as_deref().is_some_and(|command| !command.is_empty()));
        assert_eq!(plain.last().unwrap().1.args.as_deref(), Some(&["plugin", "bluetooth"].map(String::from)[..]));
        assert_eq!(plain[1].1.args.as_deref(), Some(&["plugin", "timers"].map(String::from)[..]));
        // The smart home is a program of its own now.
        assert!(plain.iter().all(|(plugin_id, _)| plugin_id != "home"));
        let options = manifests(&Options { bluetooth_no_reconnect: true, timers_unsaved: true }).unwrap();
        assert_eq!(options[1].1.args.as_deref(), Some(&["plugin", "timers", "--no-save"].map(String::from)[..]));
        assert_eq!(
            options.last().unwrap().1.args.as_deref(),
            Some(&["plugin", "bluetooth", "--no-reconnect"].map(String::from)[..])
        );
    }
}
