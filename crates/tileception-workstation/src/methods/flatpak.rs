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

/// How an installed app is declared: by its ID when it is the stable branch
/// from Flathub, else with its remote and branch. That remote must be
/// declared already, because Flatpak does not tell the `.flatpakrepo` URL
/// (with the signing key) another machine needs to add it.
pub fn entry(app: &str, declared: &store::Flatpak, context: &Context) -> Result<Value, String> {
    let scope = scope(declared.user);
    let list = context.runner.run("flatpak", &["list", "--app", scope, "--columns=application,origin,branch"])?;
    let rows: Vec<Vec<&str>> = list
        .lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>())
        .filter(|words| words.first() == Some(&app))
        .collect();
    let (origin, branch) = match rows.as_slice() {
        [] => return Err(format!("flatpak:{app}: not installed ({scope})")),
        [row] => match row[..] {
            [_, origin, branch] => (origin, branch),
            _ => {
                return Err(format!(
                    "flatpak:{app}: flatpak does not say which remote and branch it is from; declare it by hand"
                ));
            }
        },
        // The store declares an app once.
        _ => return Err(format!("flatpak:{app}: several branches are installed; declare the one to keep by hand")),
    };
    if origin == "flathub" && branch == "stable" {
        return Ok(app.into());
    }
    let mut table = InlineTable::new();
    table.insert("app", app.into());
    if origin != "flathub" {
        if !declared.remotes.iter().any(|remote| remote.name == origin) {
            return Err(format!(
                "flatpak:{app}: comes from the remote {origin}, which the store does not declare; \
                 add it to `remotes` with its .flatpakrepo URL first"
            ));
        }
        table.insert("remote", origin.into());
    }
    table.insert("branch", branch.into());
    Ok(table.into())
}

/// The installed apps in `flatpak list`'s application, origin and branch
/// columns. One that is there only from another remote or in another branch
/// than the store declares does not count.
fn installed_apps(list: &str, declared: &store::Flatpak) -> BTreeSet<String> {
    list.lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let (app, origin, branch) = (words.next()?, words.next(), words.next());
            let matches = declared.apps.iter().find(|entry| entry.app_id() == app).is_none_or(|entry| {
                origin == Some(entry.remote()) && entry.branch().is_none_or(|wanted| branch == Some(wanted))
            });
            matches.then(|| app.to_string())
        })
        .collect()
}

impl Method for Flatpak {
    fn kinds(&self) -> &'static [Kind] {
        &[Kind::Flatpak, Kind::FlatpakRemote]
    }

    fn installed(&self, kind: Kind, software: &Software, context: &Context) -> Result<BTreeSet<String>, String> {
        let scope = scope(software.flatpak.user);
        let run = |args: &[&str]| context.runner.run("flatpak", args);
        Ok(match kind {
            Kind::FlatpakRemote => super::first_words(&run(&["remotes", scope, "--columns=name"])?, 0),
            _ => installed_apps(
                &run(&["list", "--app", scope, "--columns=application,origin,branch"])?,
                &software.flatpak,
            ),
        })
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
                let entry = software.flatpak.apps.iter().find(|app| app.app_id() == item.name);
                let remote = entry.map_or("flathub", |app| app.remote());
                let app = match entry.and_then(|app| app.branch()) {
                    Some(branch) => format!("{}//{branch}", item.name),
                    None => item.name.clone(),
                };
                vec![Command {
                    root: !user,
                    // Without `--reinstall` Flatpak refuses an app that is
                    // there from another remote. The app's data stays.
                    ..Command::user(
                        "flatpak",
                        &["install", "-y", "--noninteractive", "--reinstall", scope, remote, &app],
                    )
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
            .with(
                "flatpak list --app --system --columns=application,origin,branch",
                "org.gimp.GIMP\tflathub\tstable\norg.x.Y\tother\tbeta\n",
            )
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
            .with("flatpak list --app --user --columns=application,origin,branch", "org.gimp.GIMP\tflathub\tstable\n")
            .with(
                "flatpak list --app --system --columns=application,origin,branch",
                "org.keepassxc.KeePassXC\tflathub\tstable\n",
            )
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
        assert_eq!(
            app.commands[0].line(),
            "flatpak install -y --noninteractive --reinstall --user flathub org.gimp.GIMP//stable"
        );
    }

    #[test]
    fn another_branch_or_remote_does_not_count() {
        let missing = |entry: &str, installed: &str| {
            let software = Software {
                flatpak: toml::from_str(&format!("apps = [{entry}]")).expect("parses"),
                ..Software::default()
            };
            let runner = Captured::default()
                .with("flatpak list --app --system --columns=application,origin,branch", installed)
                .with("flatpak remotes --system --columns=name", "flathub\nother\n");
            let root = tempfile::tempdir().expect("temp");
            let drift = crate::drift(&software, &context(&runner, root.path()));
            assert!(drift.extra.is_empty(), "{drift:?}");
            !drift.missing.is_empty()
        };
        let beta = r#"{ app = "org.x.Y", remote = "other", branch = "beta" }"#;
        assert!(missing(beta, "org.x.Y\tother\tstable\n"));
        assert!(!missing(beta, "org.x.Y\tother\tstable\norg.x.Y\tother\tbeta\n"));
        // Both remotes offer the app in the same branch.
        assert!(missing(beta, "org.x.Y\tflathub\tbeta\n"));
        assert!(missing(r#""org.x.Y""#, "org.x.Y\tother\tstable\n"));
        assert!(!missing(r#""org.x.Y""#, "org.x.Y\tflathub\tstable\n"));
        // The declared remote and branch, but not of one installed app.
        assert!(missing(beta, "org.x.Y\tother\tstable\norg.x.Y\tflathub\tbeta\n"));
        // From Flathub it is the stable branch, from elsewhere any.
        assert!(missing(r#""org.x.Y""#, "org.x.Y\tflathub\tbeta\n"));
        assert!(!missing(r#"{ app = "org.x.Y", remote = "other" }"#, "org.x.Y\tother\tbeta\n"));
        assert!(missing(r#"{ app = "org.x.Y", remote = "other" }"#, "org.x.Y\tflathub\tbeta\n"));
    }

    #[test]
    fn entries_keep_the_remote_and_branch() {
        let declared: store::Flatpak =
            toml::from_str(r#"remotes = [{ name = "other", url = "https://x" }]"#).expect("parses");
        let runner = Captured::default().with(
            "flatpak list --app --system --columns=application,origin,branch",
            "a.Stable\tflathub\tstable\na.Old\tflathub\t23.08\na.Beta\tother\tbeta\na.Other\tother\tstable\n\
             a.Both\tother\tbeta\na.Both\tother\tstable\na.Bare\tother\n",
        );
        let root = tempfile::tempdir().expect("temp");
        let context = context(&runner, root.path());
        let written = |app: &str| entry(app, &declared, &context).map(|value| value.to_string());
        assert_eq!(written("a.Stable").expect("an entry"), r#""a.Stable""#);
        assert_eq!(written("a.Old").expect("an entry"), r#"{ app = "a.Old", branch = "23.08" }"#);
        assert_eq!(written("a.Beta").expect("an entry"), r#"{ app = "a.Beta", remote = "other", branch = "beta" }"#);
        assert_eq!(
            written("a.Other").expect("an entry"),
            r#"{ app = "a.Other", remote = "other", branch = "stable" }"#
        );
        assert!(written("a.Both").expect_err("two").contains("several branches"));
        assert!(written("a.Bare").is_err());
        assert!(written("a.Absent").expect_err("absent").contains("not installed"));
    }
}
