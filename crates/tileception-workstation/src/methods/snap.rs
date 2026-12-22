//! Snaps.

use std::collections::BTreeSet;

use toml_edit::{InlineTable, Value};

use super::Method;
use crate::action::Command;
use crate::store::SnapEntry;
use crate::{Action, Context, Item, Kind, Software};

pub struct Snap;

/// Snaps that other snaps bring along: bases, snapd and content snaps.
fn brought_along(name: &str, notes: &str) -> bool {
    notes.split(',').any(|note| note == "base" || note == "snapd")
        || ["core", "bare", "snapd"].contains(&name)
        || ["core", "gnome-", "gtk-common-themes", "kde-frameworks-", "mesa-", "gpu-"]
            .iter()
            .any(|prefix| name.starts_with(prefix))
}

/// `snap list`: the installed snaps, without the ones brought along.
pub fn parse_list(text: &str) -> BTreeSet<String> {
    text.lines()
        .skip(1)
        .filter_map(|line| {
            let words: Vec<&str> = line.split_whitespace().collect();
            let name = *words.first()?;
            let notes = if words.len() >= 6 { words[words.len() - 1] } else { "-" };
            (!brought_along(name, notes)).then(|| name.to_string())
        })
        .collect()
}

/// How an installed snap is declared: by name, or with the confinement and
/// channel another machine needs to install the same one.
pub fn entry(name: &str, context: &Context) -> Result<Value, String> {
    let list = context.runner.run("snap", &["list"])?;
    let words: Vec<&str> = list
        .lines()
        .skip(1)
        .map(|line| line.split_whitespace().collect::<Vec<_>>())
        .find(|words| words.first() == Some(&name))
        .ok_or_else(|| format!("snap:{name}: not installed"))?;
    let [_, _, _, tracking, _, notes] = words[..] else {
        return Err(format!("snap:{name}: could not tell how it is installed; declare it by hand"));
    };
    let has = |wanted: &str| notes.split(',').any(|note| note == wanted);
    // Sideloaded, or in a mode the store cannot declare.
    if tracking == "-" || ["devmode", "jailmode", "try"].into_iter().any(has) {
        return Err(format!(
            "snap:{name}: not installed from a channel in the usual way; install it by hand or ignore it"
        ));
    }
    // The list shortens a branch, such as Ubuntu's own, to an ellipsis: the
    // channel it branches from is what other machines can follow.
    let channel = tracking.trim_end_matches("/…").trim_end_matches("/...");
    let default = ["latest/stable", "stable"].contains(&channel);
    if default && !has("classic") {
        return Ok(name.into());
    }
    let mut table = InlineTable::new();
    table.insert("name", name.into());
    if has("classic") {
        table.insert("classic", true.into());
    }
    if !default {
        table.insert("channel", channel.into());
    }
    Ok(table.into())
}

impl Method for Snap {
    fn kinds(&self) -> &'static [Kind] {
        &[Kind::Snap]
    }

    fn installed(&self, _kind: Kind, _software: &Software, context: &Context) -> Result<BTreeSet<String>, String> {
        Ok(parse_list(&context.runner.run("snap", &["list"])?))
    }

    fn install(&self, item: &Item, software: &Software, _context: &Context) -> Action {
        let entry = software.snap.packages.iter().find(|entry| entry.name() == item.name);
        let mut args = vec!["install".to_string(), item.name.clone()];
        if let Some(SnapEntry::Full { classic, channel, .. }) = entry {
            if *classic {
                args.push("--classic".into());
            }
            if let Some(channel) = channel {
                args.push(format!("--channel={channel}"));
            }
        }
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        Action { item: item.clone(), commands: vec![Command::root("snap", &args)] }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{Captured, context};

    const LIST: &str = "\
Name               Version          Rev    Tracking         Publisher   Notes
bare               1.0              5      latest/stable    canonical✓  base
code               e170252f         159    latest/stable    vscode✓     classic
core22             20240111         1122   latest/stable    canonical✓  base
firefox            124.0.1-1        4033   latest/stable/…  mozilla✓    -
gnome-42-2204      0+git.510a601    176    latest/stable    canonical✓  -
gtk-common-themes  0.1-81-g442e511  1535   latest/stable    canonical✓  -
snapd              2.61.2           21184  latest/stable    canonical✓  snapd
";

    #[test]
    fn the_list_leaves_out_what_snaps_bring_along() {
        assert_eq!(parse_list(LIST), ["code", "firefox"].map(String::from).into());
    }

    #[test]
    fn entries_keep_what_installing_again_needs() {
        let list =
            format!("{LIST}node 22 9 22/stable openjs classic\nmine 1 x1 - - -\nraw 1 2 latest/edge someone devmode\n");
        let runner = Captured::default().with("snap list", &list);
        let root = tempfile::tempdir().expect("temp");
        let context = context(&runner, root.path());
        let written = |name: &str| entry(name, &context).map(|value| value.to_string());
        assert_eq!(written("firefox").expect("an entry"), "\"firefox\"");
        assert_eq!(written("code").expect("an entry"), r#"{ name = "code", classic = true }"#);
        assert_eq!(written("node").expect("an entry"), r#"{ name = "node", classic = true, channel = "22/stable" }"#);
        for name in ["mine", "raw", "absent"] {
            assert!(written(name).is_err(), "{name}");
        }
    }

    #[test]
    fn classic_snaps_and_channels_are_passed_on() {
        let software: Software = Software {
            snap: toml::from_str(r#"packages = [{ name = "code", classic = true, channel = "insider" }, "firefox"]"#)
                .expect("parses"),
            ..Software::default()
        };
        let runner = Captured::default();
        let root = tempfile::tempdir().expect("temp");
        let context = context(&runner, root.path());
        let code = Snap.install(&Item::new(Kind::Snap, "code"), &software, &context);
        assert_eq!(code.commands[0].line(), "sudo snap install code --classic --channel=insider");
        let firefox = Snap.install(&Item::new(Kind::Snap, "firefox"), &software, &context);
        assert_eq!(firefox.commands[0].line(), "sudo snap install firefox");
    }
}
