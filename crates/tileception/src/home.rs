//! The smart home's place in the compositor: the older `[home]` settings,
//! which still switch the `home` plugin on, and `tileception msg home`, a
//! shorthand for that plugin. The plugin itself is `tileception-home`, a
//! program of its own (`crates/tileception-home`).

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::Tileception;

/// The plugin's id.
pub(crate) const PLUGIN: &str = "home";

/// The `[home]` section, from before the smart home was a plugin of its
/// own: `enabled` switches the plugin on, `devices` points it to another
/// device file. `[plugins.home]` says the same and wins.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct HomeConfig {
    /// Switch the smart home plugin on.
    pub enabled: bool,
    /// The device file; `~/.config/tileception/home-devices.json` by default.
    pub devices: Option<String>,
}

/// What `tileception msg home` asks of the compositor itself; anything else
/// is the plugin's.
#[derive(Debug, Clone, PartialEq)]
enum Own {
    Enable(bool),
    Fold(bool),
    /// `true` for one list, `false` for rooms.
    View(bool),
    Select(String),
}

fn own(text: &str) -> Option<Own> {
    let text = text.trim();
    let (word, rest) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    Some(match word {
        "enable" => Own::Enable(true),
        "disable" => Own::Enable(false),
        "fold" => Own::Fold(true),
        "unfold" => Own::Fold(false),
        "rooms" => Own::View(false),
        "all" => Own::View(true),
        "select" if !rest.trim().is_empty() => Own::Select(rest.trim().to_string()),
        _ => return None,
    })
}

/// `tileception home ...`: hands the words to `tileception-home`, the
/// plugin's own program, next to this one or on `PATH`.
pub fn run(args: &[String]) -> Result<(), String> {
    use std::os::unix::process::CommandExt;
    let beside = std::env::current_exe().ok().and_then(|exe| Some(exe.parent()?.join("tileception-home")));
    let program = beside.filter(|path| path.is_file()).unwrap_or_else(|| "tileception-home".into());
    let error = std::process::Command::new(&program).args(args).exec();
    Err(format!("{}: {error}; the smart home is the tileception-home package now", program.display()))
}

impl Tileception {
    /// `tileception msg home ...`: switching the plugin, and its block's
    /// folding, view and selection, are the compositor's; the rest goes to
    /// the plugin's `command` tool, which answers later.
    pub fn home_command(&mut self, text: &str) -> Result<String, String> {
        let command = own(text);
        if let Some(Own::Enable(wanted)) = command {
            let path = crate::config::path();
            crate::config_edit::set_plugin_enabled(&path, PLUGIN, wanted)
                .map_err(|err| format!("could not switch the smart home in {}: {err}", path.display()))?;
            // The config watcher reloads the file and applies the change.
            return Ok(format!("[plugins.home] enabled = {wanted} in {}", path.display()));
        }
        if !self.plugins.as_ref().is_some_and(|plugins| plugins.running(PLUGIN)) {
            return Err("the smart home is switched off or not installed: install tileception-home and \
                 switch it on in Settings > Plugins, or run `tileception msg home enable`"
                .into());
        }
        match command {
            Some(Own::Fold(folded)) => self.panel_fold(PLUGIN, folded).map(|()| String::new()),
            Some(Own::View(all)) => self.panel_view(PLUGIN, if all { "All" } else { "Rooms" }).map(|()| String::new()),
            Some(Own::Select(name)) => self.panel_select(PLUGIN, &name).map(|()| String::new()),
            _ => self.plugin_command(PLUGIN, "command", json!({ "text": text.trim() })),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_compositor_keeps_its_own_words() {
        assert_eq!(own("enable"), Some(Own::Enable(true)));
        assert_eq!(own("all"), Some(Own::View(true)));
        assert_eq!(own("select Desk lamp"), Some(Own::Select("Desk lamp".into())));
        // The rest is the plugin's.
        assert_eq!(own("toggle Desk lamp"), None);
        assert_eq!(own("select"), None);
        assert_eq!(own(""), None);
    }
}
