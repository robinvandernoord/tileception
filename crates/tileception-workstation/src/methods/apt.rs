//! apt: packages, and third-party repositories with their own keys.

use std::collections::BTreeSet;

use super::Method;
use crate::action::Command;
use crate::{Action, Context, Item, Kind, Software};

pub struct Apt;

const SOURCES: &str = "/etc/apt/sources.list.d";

/// Downloads the key, saves it as `.asc` when armoured and `.gpg`
/// otherwise, and writes a deb822 sources file that is signed by it alone.
///
/// The file is only put in place once apt has fetched the repository's
/// index through it, so that its presence proves both: after a failed
/// refresh the repository is still missing and the whole step runs again.
/// Only this repository is refreshed, with any failure an error (apt
/// otherwise only warns about downloads), so others cannot fail it. The
/// distribution's own index is refreshed before installing packages
/// ([`refresh_first`]).
const ADD_REPOSITORY: &str = r#"set -e
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
curl -fsSL -o "$tmp/key" "$2"
if grep -q 'BEGIN PGP' "$tmp/key"; then key=/etc/apt/keyrings/$1.asc; else key=/etc/apt/keyrings/$1.gpg; fi
install -D -m 0644 "$tmp/key" "$key"
{
  printf 'Types: deb\nURIs: %s\nSuites: %s\nComponents: %s\nSigned-By: %s\n' "$3" "$4" "$5" "$key"
  if [ -n "$6" ]; then printf 'Architectures: %s\n' "$6"; fi
} > "$tmp/$1.sources"
apt-get update -o Dir::Etc::sourcelist="$tmp/$1.sources" -o Dir::Etc::sourceparts=- \
  -o APT::Get::List-Cleanup=0 -o APT::Update::Error-Mode=any
install -D -m 0644 "$tmp/$1.sources" "/etc/apt/sources.list.d/$1.sources.new"
mv "/etc/apt/sources.list.d/$1.sources.new" "/etc/apt/sources.list.d/$1.sources""#;

/// Refreshes every configured index, then installs the package. A failed
/// refresh does not stop the install: one broken source should not block
/// packages from the others, and a package that needed it fails by itself
/// and is tried again with another refresh.
const REFRESH_AND_INSTALL: &str = r#"apt-get update || true
exec apt-get install -y "$1""#;

/// Makes the first package in a plan refresh the indexes for all of them. A
/// fresh image has none, and adding a repository fetches only its own.
pub(super) fn refresh_first(actions: &mut [Action]) {
    if let Some(action) = actions.iter_mut().find(|action| action.item.kind == Kind::Apt) {
        action.commands = vec![Command::shell(REFRESH_AND_INSTALL, &[&action.item.name], true)];
    }
}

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
                        vec![Command::shell(
                            ADD_REPOSITORY,
                            &[&repository.name, &repository.key, &repository.url, &suite, &components, &architectures],
                            true,
                        )]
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
    fn a_repository_gets_its_key_and_sources_file() {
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
    }

    /// Runs commands for real, with `/etc/apt` below `root` and stand-ins
    /// for curl and apt-get from its `bin`.
    struct Sandbox {
        root: std::path::PathBuf,
    }

    impl crate::Runner for Sandbox {
        fn run(&self, program: &str, args: &[&str]) -> Result<String, String> {
            let etc = self.root.join("etc/apt").to_string_lossy().into_owned();
            let path = std::env::var("PATH").unwrap_or_default();
            let output = std::process::Command::new(program)
                .args(args.iter().map(|arg| arg.replace("/etc/apt", &etc)))
                .env("PATH", format!("{}:{path}", self.root.join("bin").display()))
                .env("SANDBOX", &self.root)
                .output()
                .map_err(|error| error.to_string())?;
            if output.status.success() { Ok(String::new()) } else { Err(format!("{program}: {}", output.status)) }
        }
    }

    /// A script in the sandbox's `bin`.
    fn stand_in(root: &std::path::Path, name: &str, script: &str) {
        use std::os::unix::fs::PermissionsExt;
        let path = root.join("bin").join(name);
        std::fs::write(&path, script).expect("written");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("executable");
    }

    #[test]
    fn packages_are_installed_from_fresh_indexes() {
        let dir = tempfile::tempdir().expect("temp");
        let root = dir.path().to_path_buf();
        std::fs::create_dir_all(root.join("bin")).expect("folder");
        // A fresh image: installing works only once `update` has succeeded.
        stand_in(
            &root,
            "apt-get",
            r#"#!/bin/sh
echo "$*" >> "$SANDBOX/ran"
case $1 in
  update) [ -e "$SANDBOX/online" ] && touch "$SANDBOX/lists" ;;
  *) [ -e "$SANDBOX/lists" ] ;;
esac
"#,
        );
        let runner = Sandbox { root: root.clone() };
        let context = context(&runner, &root);
        let missing = ["git", "ripgrep"].map(|name| Item::new(Kind::Apt, name));
        let round = || {
            let report = crate::apply(
                &crate::Received::for_tests(),
                &runner,
                &crate::plan(&Software::default(), &missing, &context),
                true,
            );
            let ran = std::fs::read_to_string(root.join("ran")).expect("read");
            std::fs::remove_file(root.join("ran")).expect("removed");
            (report.done.len(), ran)
        };
        let ran = "update\ninstall -y git\ninstall -y ripgrep\n".to_string();
        assert_eq!(round(), (0, ran.clone()));
        std::fs::write(root.join("online"), "").expect("written");
        assert_eq!(round(), (2, ran.clone()));
        // A source that fails does not block packages apt already knows.
        std::fs::remove_file(root.join("online")).expect("removed");
        assert_eq!(round(), (2, ran));
    }

    #[test]
    fn a_failed_refresh_is_tried_again() {
        let dir = tempfile::tempdir().expect("temp");
        let root = dir.path().to_path_buf();
        std::fs::create_dir_all(root.join("bin")).expect("folder");
        for (name, script) in [
            ("curl", "#!/bin/sh\necho '-----BEGIN PGP PUBLIC KEY BLOCK-----' > \"$3\"\n"),
            ("apt-get", "#!/bin/sh\necho \"$1\" >> \"$SANDBOX/ran\"\n[ -e \"$SANDBOX/online\" ]\n"),
        ] {
            stand_in(&root, name, script);
        }
        let mut software = Software::default();
        software.apt.repositories.push(AptRepository {
            name: "docker".into(),
            url: "https://x".into(),
            suite: None,
            components: vec!["stable".into()],
            key: "https://x/gpg".into(),
            architectures: Vec::new(),
        });
        let runner = Sandbox { root: root.clone() };
        let context = context(&runner, &root);
        let docker = Item::new(Kind::AptRepository, "docker");
        let round = || {
            let missing = crate::drift(&software, &context).missing;
            let report =
                crate::apply(&crate::Received::for_tests(), &runner, &crate::plan(&software, &missing, &context), true);
            (missing, report.succeeded())
        };
        assert_eq!(round(), (vec![docker.clone()], false));
        // The refresh failed: still missing, so it runs again.
        std::fs::write(root.join("online"), "").expect("written");
        assert_eq!(round(), (vec![docker], true));
        assert_eq!(round(), (Vec::new(), true));
        assert_eq!(std::fs::read_to_string(root.join("ran")).expect("read"), "update\nupdate\n");
        let keyring = root.join("etc/apt/keyrings/docker.asc");
        assert!(keyring.exists());
        assert_eq!(
            std::fs::read_to_string(root.join("etc/apt/sources.list.d/docker.sources")).expect("written"),
            format!(
                "Types: deb\nURIs: https://x\nSuites: noble\nComponents: stable\nSigned-By: {}\n",
                keyring.display()
            )
        );
    }
}
