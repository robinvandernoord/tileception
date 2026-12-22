//! Flatpak: remotes, and apps from them.

use std::collections::BTreeSet;

use super::Method;
use crate::action::Command;
use crate::{Action, Context, Item, Kind, Software};

pub struct Flatpak;

impl Method for Flatpak {
    fn kinds(&self) -> &'static [Kind] {
        &[Kind::Flatpak, Kind::FlatpakRemote]
    }

    fn installed(&self, kind: Kind, _software: &Software, context: &Context) -> Result<BTreeSet<String>, String> {
        let args: &[&str] = match kind {
            Kind::FlatpakRemote => &["remotes", "--columns=name"],
            _ => &["list", "--app", "--columns=application"],
        };
        Ok(super::first_words(&context.runner.run("flatpak", args)?, 0))
    }

    fn reports_extra(&self, kind: Kind) -> bool {
        kind == Kind::Flatpak
    }

    fn install(&self, item: &Item, software: &Software, _context: &Context) -> Action {
        let user = software.flatpak.user;
        let scope = if user { "--user" } else { "--system" };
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
            .with("flatpak list --app --columns=application", "org.gimp.GIMP\norg.keepassxc.KeePassXC\n")
            .with("flatpak remotes --columns=name", "flathub\n");
        let root = tempfile::tempdir().expect("temp");
        let context = context(&runner, root.path());
        let apps = Flatpak.installed(Kind::Flatpak, &Software::default(), &context).expect("listed");
        assert_eq!(apps.len(), 2);
        let remotes = Flatpak.installed(Kind::FlatpakRemote, &Software::default(), &context).expect("listed");
        assert_eq!(remotes, ["flathub"].map(String::from).into());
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
