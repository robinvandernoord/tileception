//! Flatpak: remotes, and apps from them.

use std::collections::BTreeSet;

use toml_edit::{InlineTable, Value};

use super::Method;
use crate::action::Command;
use crate::{Action, Context, Item, Kind, Software, store};

pub struct Flatpak;

/// The installation `flatpak.toml` is about. Listing and installing both
/// name it: a remote or app in the other one does not count.
fn scope(user: bool) -> &'static str {
    if user { "--user" } else { "--system" }
}

/// How an installed app is declared: by its ID when it comes from Flathub,
/// else with its remote. That remote must be declared already, because
/// Flatpak does not tell the `.flatpakrepo` URL (with the signing key)
/// another machine needs to add it.
pub fn entry(app: &str, declared: &store::Flatpak, context: &Context) -> Result<Value, String> {
    let list =
        context.runner.run("flatpak", &["list", "--app", scope(declared.user), "--columns=application,origin"])?;
    let origin = list
        .lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>())
        .find(|words| words.first() == Some(&app))
        .ok_or_else(|| format!("flatpak:{app}: not installed ({})", scope(declared.user)))?
        .get(1)
        .map(|origin| origin.to_string())
        .ok_or_else(|| format!("flatpak:{app}: flatpak does not say which remote it is from; declare it by hand"))?;
    if origin == "flathub" {
        return Ok(app.into());
    }
    if !declared.remotes.iter().any(|remote| remote.name == origin) {
        return Err(format!(
            "flatpak:{app}: comes from the remote {origin}, which the store does not declare; \
             add it to `remotes` with its .flatpakrepo URL first"
        ));
    }
    let mut table = InlineTable::new();
    table.insert("app", app.into());
    table.insert("remote", origin.into());
    Ok(table.into())
}

impl Method for Flatpak {
    fn kinds(&self) -> &'static [Kind] {
        &[Kind::Flatpak, Kind::FlatpakRemote]
    }

    fn installed(&self, kind: Kind, software: &Software, context: &Context) -> Result<BTreeSet<String>, String> {
        let scope = scope(software.flatpak.user);
        let args: &[&str] = match kind {
            Kind::FlatpakRemote => &["remotes", scope, "--columns=name"],
            _ => &["list", "--app", scope, "--columns=application"],
        };
        Ok(super::first_words(&context.runner.run("flatpak", args)?, 0))
    }

    fn reports_extra(&self, kind: Kind) -> bool {
        kind == Kind::Flatpak
    }

    fn install(&self, item: &Item, software: &Software, _context: &Context) -> Action {
        let user = software.flatpak.user;
        let scope = scope(user);
        let commands = match item.kind {
            Kind::FlatpakRemote => software
                .flatpak_remotes()
                .into_iter()
                .filter(|remote| remote.name == item.name)
                .map(|remote| Command {
                    root: !user,
                    ..Command::user("flatpak", &["remote-add", "--if-not-exists", scope, &remote.name, &remote.url])
                })
                .collect(),
            _ => {
                let remote = software
                    .flatpak
                    .apps
                    .iter()
                    .find(|app| app.app_id() == item.name)
                    .map_or("flathub", |app| app.remote());
                vec![Command {
                    root: !user,
                    ..Command::user("flatpak", &["install", "-y", "--noninteractive", scope, remote, &item.name])
                }]
            }
        };
        Action { item: item.clone(), commands }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{Captured, context};

    #[test]
    fn apps_and_remotes_are_listed_by_their_columns() {
        let runner = Captured::default()
            .with("flatpak list --app --system --columns=application", "org.gimp.GIMP\norg.keepassxc.KeePassXC\n")
            .with("flatpak remotes --system --columns=name", "flathub\n");
        let root = tempfile::tempdir().expect("temp");
        let context = context(&runner, root.path());
        let apps = Flatpak.installed(Kind::Flatpak, &Software::default(), &context).expect("listed");
        assert_eq!(apps.len(), 2);
        let remotes = Flatpak.installed(Kind::FlatpakRemote, &Software::default(), &context).expect("listed");
        assert_eq!(remotes, ["flathub"].map(String::from).into());
    }

    #[test]
    fn the_other_installation_does_not_count() {
        // Flathub and GIMP are there for the user only, KeePassXC only
        // system-wide.
        let runner = Captured::default()
            .with("flatpak list --app --user --columns=application", "org.gimp.GIMP\n")
            .with("flatpak list --app --system --columns=application", "org.keepassxc.KeePassXC\n")
            .with("flatpak remotes --user --columns=name", "flathub\n")
            .with("flatpak remotes --system --columns=name", "");
        let root = tempfile::tempdir().expect("temp");
        let context = context(&runner, root.path());
        let missing = |user: bool| {
            let mut software = Software::default();
            software.flatpak.user = user;
            software.flatpak.apps =
                ["org.gimp.GIMP", "org.keepassxc.KeePassXC"].map(|app| store::FlatpakEntry::App(app.into())).into();
            crate::drift(&software, &context).missing.iter().map(Item::to_string).collect::<Vec<_>>()
        };
        assert_eq!(missing(false), ["flatpak-remote:flathub", "flatpak:org.gimp.GIMP"]);
        assert_eq!(missing(true), ["flatpak:org.keepassxc.KeePassXC"]);
    }

    #[test]
    fn flathub_is_added_for_apps_that_need_it() {
        let software = Software {
            flatpak: toml::from_str(
                r#"user = true
apps = ["org.gimp.GIMP"]"#,
            )
            .expect("parses"),
            ..Software::default()
        };
        let runner = Captured::default();
        let root = tempfile::tempdir().expect("temp");
        let context = context(&runner, root.path());
        let remote = Flatpak.install(&Item::new(Kind::FlatpakRemote, "flathub"), &software, &context);
        assert_eq!(
            remote.commands[0].line(),
            "flatpak remote-add --if-not-exists --user flathub https://dl.flathub.org/repo/flathub.flatpakrepo"
        );
        let app = Flatpak.install(&Item::new(Kind::Flatpak, "org.gimp.GIMP"), &software, &context);
        assert_eq!(app.commands[0].line(), "flatpak install -y --noninteractive --user flathub org.gimp.GIMP");
    }
}
