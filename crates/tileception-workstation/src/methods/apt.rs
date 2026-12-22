//! apt: packages, and third-party repositories with their own keys.

use std::collections::BTreeSet;

use super::Method;
use crate::action::Command;
use crate::{Action, Context, Item, Kind, Software};

pub struct Apt;

const SOURCES: &str = "/etc/apt/sources.list.d";

/// Downloads the key, saves it as `.asc` when armoured and `.gpg`
/// otherwise, and writes a deb822 sources file that is signed by it alone.
const ADD_REPOSITORY: &str = r#"set -e
tmp=$(mktemp); trap 'rm -f "$tmp"' EXIT
curl -fsSL -o "$tmp" "$2"
if grep -q 'BEGIN PGP' "$tmp"; then key=/etc/apt/keyrings/$1.asc; else key=/etc/apt/keyrings/$1.gpg; fi
install -D -m 0644 "$tmp" "$key"
{
  printf 'Types: deb\nURIs: %s\nSuites: %s\nComponents: %s\nSigned-By: %s\n' "$3" "$4" "$5" "$key"
  if [ -n "$6" ]; then printf 'Architectures: %s\n' "$6"; fi
} > "/etc/apt/sources.list.d/$1.sources.new"
mv "/etc/apt/sources.list.d/$1.sources.new" "/etc/apt/sources.list.d/$1.sources""#;

impl Method for Apt {
    fn kinds(&self) -> &'static [Kind] {
        &[Kind::Apt, Kind::AptRepository]
    }

    fn installed(&self, kind: Kind, _software: &Software, context: &Context) -> Result<BTreeSet<String>, String> {
        match kind {
            // Packages installed on purpose, not as dependencies.
            Kind::Apt => Ok(super::first_words(&context.runner.run("apt-mark", &["showmanual"])?, 0)),
            _ => Ok(context
                .list_dir(SOURCES)
                .into_iter()
                .filter_map(|file| {
                    let stem = file.strip_suffix(".sources").or_else(|| file.strip_suffix(".list"))?;
                    Some(stem.to_string())
                })
                .collect()),
        }
    }

    fn reports_extra(&self, kind: Kind) -> bool {
        kind == Kind::Apt
    }

    fn install(&self, item: &Item, software: &Software, context: &Context) -> Action {
        let commands = match item.kind {
            Kind::AptRepository => {
                match software.apt.repositories.iter().find(|repository| repository.name == item.name) {
                    Some(repository) => {
                        let suite = repository.suite.clone().unwrap_or_else(|| context.suite.clone());
                        let components = repository.components.join(" ");
                        let architectures = repository.architectures.join(" ");
                        vec![
                            Command::shell(
                                ADD_REPOSITORY,
                                &[
                                    &repository.name,
                                    &repository.key,
                                    &repository.url,
                                    &suite,
                                    &components,
                                    &architectures,
                                ],
                                true,
                            ),
                            Command::root("apt-get", &["update"]),
                        ]
                    }
                    None => Vec::new(),
                }
            }
            _ => vec![Command::root("apt-get", &["install", "-y", &item.name])],
        };
        Action { item: item.clone(), commands }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{AptRepository, Software};
    use crate::testing::{Captured, context};

    #[test]
    fn manual_packages_are_what_is_installed() {
        let runner = Captured::default().with("apt-mark showmanual", "git\nripgrep\nubuntu-desktop\n");
        let root = tempfile::tempdir().expect("temp");
        let installed = Apt.installed(Kind::Apt, &Software::default(), &context(&runner, root.path())).expect("listed");
        assert_eq!(installed, ["git", "ripgrep", "ubuntu-desktop"].map(String::from).into());
    }

    #[test]
    fn repositories_are_the_sources_files() {
        let root = tempfile::tempdir().expect("temp");
        let dir = root.path().join("etc/apt/sources.list.d");
        std::fs::create_dir_all(&dir).expect("folder");
        for file in ["docker.sources", "old.list", "note.txt"] {
            std::fs::write(dir.join(file), "").expect("file");
        }
        let runner = Captured::default();
        let installed =
            Apt.installed(Kind::AptRepository, &Software::default(), &context(&runner, root.path())).expect("listed");
        assert_eq!(installed, ["docker", "old"].map(String::from).into());
        assert!(!Apt.reports_extra(Kind::AptRepository));
    }

    #[test]
    fn a_repository_gets_its_key_sources_file_and_an_update() {
        let mut software = Software::default();
        software.apt.repositories.push(AptRepository {
            name: "docker".into(),
            url: "https://download.docker.com/linux/ubuntu".into(),
            suite: None,
            components: vec!["stable".into()],
            key: "https://download.docker.com/linux/ubuntu/gpg".into(),
            architectures: vec!["amd64".into()],
        });
        let runner = Captured::default();
        let root = tempfile::tempdir().expect("temp");
        let action = Apt.install(&Item::new(Kind::AptRepository, "docker"), &software, &context(&runner, root.path()));
        let add = &action.commands[0];
        assert!(add.root);
        assert_eq!(
            &add.args[3..],
            [
                "docker",
                "https://download.docker.com/linux/ubuntu/gpg",
                "https://download.docker.com/linux/ubuntu",
                "noble",
                "stable",
                "amd64"
            ]
        );
        assert_eq!(action.commands[1].line(), "sudo apt-get update");
    }

    /// The script writes what apt expects, run in a folder that stands in
    /// for `/etc/apt`.
    #[test]
    fn the_repository_script_writes_a_deb822_file() {
        let dir = tempfile::tempdir().expect("temp");
        let key = dir.path().join("key");
        std::fs::write(&key, "-----BEGIN PGP PUBLIC KEY BLOCK-----\n").expect("key");
        let script = ADD_REPOSITORY.replace("/etc/apt", &dir.path().to_string_lossy()).replace("curl -fsSL -o", "cp");
        let script = script.replace("cp \"$tmp\" \"$2\"", "cp \"$2\" \"$tmp\"");
        std::fs::create_dir_all(dir.path().join("sources.list.d")).expect("folder");
        let status = std::process::Command::new("sh")
            .args(["-c", &script, "sh", "docker", &key.to_string_lossy(), "https://x", "noble", "stable", ""])
            .status()
            .expect("sh runs");
        assert!(status.success());
        let written = std::fs::read_to_string(dir.path().join("sources.list.d/docker.sources")).expect("written");
        let keyring = dir.path().join("keyrings/docker.asc");
        assert_eq!(
            written,
            format!(
                "Types: deb\nURIs: https://x\nSuites: noble\nComponents: stable\nSigned-By: {}\n",
                keyring.display()
            )
        );
        assert!(keyring.exists());
    }
}
