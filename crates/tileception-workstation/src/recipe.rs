//! Custom recipes, for software that no single install method covers: a
//! deb, a copy in `/opt`, a command-line link and wrapper scripts, in that
//! order. `software/recipes/<name>.toml`:
//!
//! ```toml
//! description = "T3 Code"
//! # Must exist too, besides every step being done.
//! check = ["/opt/t3/t3", "/usr/local/bin/t3"]
//! # Folders that hold the app's state: kept on this machine and never synced.
//! state_dirs = ["~/.t3/userdata"]
//! # Folders it leaves behind that hold nothing worth keeping.
//! leftover_dirs = ["~/.t3/caches"]
//!
//! [[steps]]
//! archive = "https://example.org/t3-linux-x64.tar.gz"
//! sha256 = "…"
//! into = "/opt/t3"
//! [[steps]]
//! link = "/usr/local/bin/t3"
//! target = "/opt/t3/t3"
//! ```
//!
//! Files a recipe copies (`copy = "wrapper.sh"`) are in
//! `software/recipes/<name>/`.
//!
//! A recipe is installed when every step is done and every `check` path
//! exists, so one that stopped halfway is reported missing and tried again.
//! Each step therefore has to show that it is done; a `run` step does with
//! `creates`, which is required.

use std::path::PathBuf;

use serde::Deserialize;

use crate::action::Command;
use crate::{Action, Context, Item, Kind};

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Recipe {
    /// The file's name unless it says otherwise.
    pub name: String,
    pub description: String,
    pub check: Vec<String>,
    /// Folders that hold the app's state: databases, checkouts, tokens. They
    /// stay on this machine. The file layer takes no folder as a whole; a
    /// single settings file in one can still be added to the store by name.
    pub state_dirs: Vec<String>,
    pub leftover_dirs: Vec<String>,
    pub steps: Vec<Step>,
    /// `software/recipes/<name>/`, where its files are.
    #[serde(skip)]
    pub dir: PathBuf,
}

/// One step. Each says what it does by the key it has.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum Step {
    /// Downloads a deb and installs it with apt, which also installs its
    /// dependencies. Done when `package` is installed.
    Deb { deb: String, package: String, sha256: Option<String> },
    /// Downloads a tar archive and unpacks it into `into`, replacing what was
    /// there. Done when `into` exists.
    Archive {
        archive: String,
        into: String,
        sha256: Option<String>,
        /// Leading path components to drop, as `tar --strip-components`.
        #[serde(default)]
        strip: u32,
    },
    /// Copies a file from the recipe's folder. Done when `into` exists.
    Copy {
        copy: String,
        into: String,
        /// Makes it executable, for wrapper scripts.
        #[serde(default)]
        executable: bool,
    },
    /// A symbolic link. Done when `link` exists.
    Link { link: String, target: String },
    /// Any command. Done when `creates` exists. A recipe without it is
    /// refused ([`Recipe::check_steps`]).
    Run {
        run: Vec<String>,
        creates: Option<String>,
        #[serde(default)]
        root: bool,
    },
}

/// Fails when one of its arguments, the `check` paths, is not there: the steps
/// succeeded, but drift would still report the recipe missing. A link counts
/// wherever it points, as in [`Context::exists`].
const VERIFY: &str = r#"for path; do
  if ! [ -e "$path" ] && ! [ -L "$path" ]; then echo "$path is still missing after every step" >&2; exit 1; fi
done"#;

/// Installs a deb: its URL, its checksum or nothing, and the `check` paths.
const INSTALL_DEB: &str = r#"set -e
file=$(mktemp --suffix=.deb); trap 'rm -f "$file"' EXIT
curl -fsSL -o "$file" "$1"
if [ -n "$2" ]; then echo "$2  $file" | sha256sum -c --quiet; fi
shift 2
chmod 644 "$file"
# Its dependencies come from the indexes, which a fresh image does not have.
apt-get update || true
# Without --reinstall apt leaves a package it already has alone, also when its
# files are gone. It is for a step that runs again; a new package installs as
# usual. confold keeps edited configuration files, where dpkg would otherwise
# stop to ask.
apt-get install -y --reinstall -o Dpkg::Options::=--force-confold "$file"
# dpkg takes a deleted configuration file for the administrator's choice and
# leaves it out. Its confmiss option would bring back all of them, so only the
# ones the recipe requires are taken from the deb. A path that is not in it is
# left to the later steps and the check after them. A deb names its files with
# or without a leading dot.
for path; do
  for member in ".$path" "${path#/}"; do
    if [ -e "$path" ] || [ -L "$path" ]; then break; fi
    dpkg-deb --fsys-tarfile "$file" | tar -xp -C / --no-recursion -f - "$member" 2>/dev/null || rm -f "$path"
  done
done"#;

/// Whether a path needs root to write: anywhere outside the home folder.
fn needs_root(context: &Context, path: &str) -> bool {
    !context.real(path).starts_with(&context.home)
}

impl Step {
    /// The path it makes. Not known for a deb.
    fn makes(&self) -> Option<&str> {
        match self {
            Step::Deb { .. } => None,
            Step::Archive { into, .. } | Step::Copy { into, .. } => Some(into),
            Step::Link { link, .. } => Some(link),
            Step::Run { creates, .. } => creates.as_deref(),
        }
    }

    fn done(&self, context: &Context) -> bool {
        match self {
            Step::Deb { package, .. } => context
                .runner
                .run("dpkg-query", &["-W", "-f=${Status}", package])
                .is_ok_and(|status| status.contains("install ok installed")),
            _ => self.makes().is_some_and(|path| context.exists(path)),
        }
    }

    fn commands(&self, recipe: &Recipe, context: &Context) -> Vec<Command> {
        let real = |path: &str| context.real(path).to_string_lossy().into_owned();
        let sha = |sha256: &Option<String>| sha256.clone().unwrap_or_default();
        match self {
            Step::Deb { deb, sha256, .. } => {
                let mut args = vec![deb.clone(), sha(sha256)];
                args.extend(recipe.check.iter().map(|path| real(path)));
                let args: Vec<&str> = args.iter().map(String::as_str).collect();
                vec![Command::shell(INSTALL_DEB, &args, true)]
            }
            Step::Archive { archive, into, sha256, strip } => vec![Command::shell(
                concat!(
                    "set -e; file=$(mktemp); trap 'rm -f \"$file\"' EXIT; ",
                    "curl -fsSL -o \"$file\" \"$1\"; ",
                    "if [ -n \"$2\" ]; then echo \"$2  $file\" | sha256sum -c --quiet; fi; ",
                    "rm -rf \"$3.new\"; mkdir -p \"$3.new\"; ",
                    "tar -xf \"$file\" -C \"$3.new\" --strip-components=\"$4\"; ",
                    "rm -rf \"$3\"; mv \"$3.new\" \"$3\""
                ),
                &[archive, &sha(sha256), &real(into), &strip.to_string()],
                needs_root(context, into),
            )],
            Step::Copy { copy, into, executable } => {
                let mode = if *executable { "0755" } else { "0644" };
                let from = recipe.dir.join(copy).to_string_lossy().into_owned();
                // Moved into place, so that a copy that broke off does not
                // pass for a finished one.
                let (root, into) = (needs_root(context, into), real(into));
                let new = format!("{into}.new");
                vec![
                    Command { root, ..Command::user("install", &["-D", "-m", mode, &from, &new]) },
                    Command { root, ..Command::user("mv", &["-T", &new, &into]) },
                ]
            }
            Step::Link { link, target } => {
                let link = real(link);
                let dir =
                    PathBuf::from(&link).parent().map(|dir| dir.to_string_lossy().into_owned()).unwrap_or_default();
                let root = !PathBuf::from(&link).starts_with(&context.home);
                vec![
                    Command { root, ..Command::user("mkdir", &["-p", &dir]) },
                    Command { root, ..Command::user("ln", &["-sfn", &real(target), &link]) },
                ]
            }
            Step::Run { run, root, .. } => match run.split_first() {
                Some((program, args)) => {
                    let args: Vec<&str> = args.iter().map(String::as_str).collect();
                    vec![Command { root: *root, ..Command::user(program, &args) }]
                }
                None => Vec::new(),
            },
        }
    }
}

impl Recipe {
    /// Refuses a step that cannot show it is done: it would either never be
    /// tried again after a failure, or run every time.
    pub fn check_steps(&self) -> Result<(), String> {
        for step in &self.steps {
            if let Step::Run { run, creates: None, .. } = step {
                return Err(format!(
                    "the step that runs `{}` needs `creates`, a path that exists once it has succeeded",
                    run.join(" ")
                ));
            }
        }
        Ok(())
    }

    /// Installed: every step is done and every `check` path exists.
    pub fn installed(&self, context: &Context) -> bool {
        self.steps.iter().all(|step| step.done(context)) && self.check.iter().all(|path| context.exists(path))
    }

    /// The steps that are not done yet, as one action. When a `check` path is
    /// missing that none of those makes, something a done step made is gone:
    /// every step runs again. It ends by looking for the `check` paths, so
    /// that a recipe that is still missing one is reported as failed.
    pub fn plan(&self, context: &Context) -> Action {
        let mut steps: Vec<&Step> = self.steps.iter().filter(|step| !step.done(context)).collect();
        let made = |path: &str| {
            let makes =
                |step: &&Step| step.makes().is_some_and(|made| context.real(path).starts_with(context.real(made)));
            steps.iter().any(makes)
        };
        if self.check.iter().any(|path| !context.exists(path) && !made(path)) {
            steps = self.steps.iter().collect();
        }
        let mut commands: Vec<Command> = steps.into_iter().flat_map(|step| step.commands(self, context)).collect();
        if !self.check.is_empty() {
            let paths: Vec<String> =
                self.check.iter().map(|path| context.real(path).to_string_lossy().into_owned()).collect();
            let paths: Vec<&str> = paths.iter().map(String::as_str).collect();
            commands.push(Command::shell(VERIFY, &paths, false));
        }
        Action { item: Item::new(Kind::Recipe, &self.name), commands }
    }

    /// The leftover folders that are there, as commands see them.
    pub fn leftovers(&self, context: &Context) -> Vec<String> {
        self.leftover_dirs.iter().filter(|dir| context.exists(dir)).cloned().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{Captured, context};

    /// The first recipe: T3, a deb or archive in `/opt`, a command-line
    /// link, a wrapper script, and state folders apart from leftovers.
    const T3_RECIPE: &str = include_str!("../tests/store/software/recipes/t3.toml");

    fn t3_recipe() -> Recipe {
        let mut recipe: Recipe = toml::from_str(T3_RECIPE).expect("the T3 recipe parses");
        recipe.name = "t3".into();
        recipe.dir = PathBuf::from("/store/software/recipes/t3");
        recipe
    }

    #[test]
    fn the_t3_recipe_parses_into_steps() {
        let recipe = t3_recipe();
        assert!(matches!(recipe.steps[0], Step::Archive { ref into, strip: 1, .. } if into == "/opt/t3"));
        assert!(matches!(recipe.steps[1], Step::Link { ref link, .. } if link == "/usr/local/bin/t3"));
        assert!(matches!(recipe.steps[2], Step::Copy { executable: true, .. }));
        assert_eq!(recipe.state_dirs, ["~/.t3/userdata", "~/.t3/worktrees"]);
        assert_eq!(recipe.leftover_dirs, ["~/.t3/caches"]);
    }

    #[test]
    fn a_fresh_machine_gets_every_step() {
        let root = tempfile::tempdir().expect("temp");
        let runner = Captured::default();
        let context = context(&runner, root.path());
        let recipe = t3_recipe();
        assert!(!recipe.installed(&context));
        let lines: Vec<String> = recipe.plan(&context).commands.iter().map(Command::line).collect();
        assert!(lines[0].starts_with("sudo sh -c"), "{lines:?}");
        assert!(lines[0].ends_with("/opt/t3 1"), "{lines:?}");
        assert_eq!(lines[1], "sudo mkdir -p /usr/local/bin");
        assert_eq!(lines[2], "sudo ln -sfn /opt/t3/t3 /usr/local/bin/t3");
        assert_eq!(
            lines[3],
            "install -D -m 0755 /store/software/recipes/t3/t3-here /home/robin/.local/bin/t3-here.new"
        );
        assert_eq!(lines[4], "mv -T /home/robin/.local/bin/t3-here.new /home/robin/.local/bin/t3-here");
    }

    #[test]
    fn done_steps_are_skipped_until_all_are_done() {
        let root = tempfile::tempdir().expect("temp");
        std::fs::create_dir_all(root.path().join("opt/t3")).expect("folder");
        std::fs::write(root.path().join("opt/t3/t3"), "").expect("file");
        let runner = Captured::default();
        let context = context(&runner, root.path());
        let recipe = t3_recipe();
        assert!(!recipe.installed(&context));
        let plan = recipe.plan(&context);
        assert!(plan.commands.iter().all(|command| !command.line().contains("curl")), "{plan:?}");
        std::fs::create_dir_all(root.path().join("usr/local/bin")).expect("folder");
        std::os::unix::fs::symlink("/opt/t3/t3", root.path().join("usr/local/bin/t3")).expect("link");
        // Every `check` path is there, but the wrapper was never copied.
        assert!(!recipe.installed(&context));
        let programs = |plan: Action| plan.commands.into_iter().map(|command| command.program).collect::<Vec<_>>();
        assert_eq!(programs(recipe.plan(&context)), ["install", "mv", "sh"]);
        std::fs::create_dir_all(root.path().join("home/robin/.local/bin")).expect("folder");
        std::fs::write(root.path().join("home/robin/.local/bin/t3-here"), "").expect("file");
        assert!(recipe.installed(&context));
        // The program went missing from the folder that is still there.
        std::fs::remove_file(root.path().join("opt/t3/t3")).expect("removed");
        assert!(!recipe.installed(&context));
        assert_eq!(programs(recipe.plan(&context)), ["sh", "mkdir", "ln", "install", "mv", "sh"]);
    }

    /// Runs commands for real.
    struct Real;

    impl crate::Runner for Real {
        fn run(&self, program: &str, args: &[&str]) -> Result<String, String> {
            let output = std::process::Command::new(program).args(args).output().map_err(|error| error.to_string())?;
            if output.status.success() { Ok(String::new()) } else { Err(format!("{program}: {}", output.status)) }
        }
    }

    #[test]
    fn a_recipe_that_failed_halfway_is_tried_again() {
        let dir = tempfile::tempdir().expect("temp");
        let files = dir.path().join("files");
        let home = dir.path().join("home");
        std::fs::create_dir_all(&files).expect("folder");
        let context = Context { runner: &Real, root: "/".into(), home: home.clone(), suite: "noble".into() };
        let mut recipe: Recipe = toml::from_str(
            r#"check = ["~/app"]
[[steps]]
run = ["mkdir", "-p", "HOME/app"]
creates = "~/app"
[[steps]]
copy = "wrapper"
into = "~/bin/wrapper"
"#
            .replace("HOME", &home.to_string_lossy())
            .as_str(),
        )
        .expect("parses");
        recipe.name = "app".into();
        recipe.dir = files.clone();
        let software = crate::Software { recipes: vec![recipe], ..Default::default() };
        let item = Item::new(Kind::Recipe, "app");
        let round = || {
            let missing = crate::drift(&software, &context).missing;
            let report =
                crate::apply(&crate::Received::for_tests(), &Real, &crate::plan(&software, &missing, &context), true);
            (missing, report.succeeded())
        };
        // The file to copy is not there yet: it fails after `check` exists.
        assert_eq!(round(), (vec![item.clone()], false));
        assert!(home.join("app").exists());
        std::fs::write(files.join("wrapper"), "x").expect("written");
        assert_eq!(round(), (vec![item], true));
        assert_eq!(round(), (Vec::new(), true));
        assert_eq!(std::fs::read_to_string(home.join("bin/wrapper")).expect("copied"), "x");
    }

    #[test]
    fn a_missing_check_is_repaired_along_with_a_missing_step() {
        let dir = tempfile::tempdir().expect("temp");
        let home = dir.path().join("home");
        let files = dir.path().join("files");
        std::fs::create_dir_all(files.join("t3-1.0")).expect("folder");
        std::fs::write(files.join("t3-1.0/t3"), "x").expect("written");
        std::fs::write(files.join("t3-here"), "x").expect("written");
        let archive = files.join("t3.tar");
        let tar = ["-cf", &archive.to_string_lossy(), "-C", &files.to_string_lossy(), "t3-1.0"];
        crate::Runner::run(&Real, "tar", &tar).expect("packed");
        // The T3 recipe, in the home folder.
        let recipe = T3_RECIPE
            .replace("https://example.org/t3/t3-linux-x64.tar.gz", &format!("file://{}", archive.display()))
            .replace("/opt/t3", "~/opt/t3")
            .replace("/usr/local/bin", "~/bin");
        let mut recipe: Recipe = toml::from_str(&recipe).expect("parses");
        recipe.name = "t3".into();
        recipe.dir = files;
        let context = Context { runner: &Real, root: "/".into(), home: home.clone(), suite: "noble".into() };
        let software = crate::Software { recipes: vec![recipe], ..Default::default() };
        let round = || {
            let missing = crate::drift(&software, &context).missing;
            let report =
                crate::apply(&crate::Received::for_tests(), &Real, &crate::plan(&software, &missing, &context), true);
            (missing.len(), report.succeeded())
        };
        assert_eq!(round(), (1, true));
        assert_eq!(round(), (0, true));
        // The folder and the link are still there, the program and the
        // wrapper are not.
        std::fs::remove_file(home.join("opt/t3/t3")).expect("removed");
        std::fs::remove_file(home.join(".local/bin/t3-here")).expect("removed");
        assert_eq!(round(), (1, true));
        assert_eq!(round(), (0, true));
        assert!(home.join("opt/t3/t3").exists() && home.join(".local/bin/t3-here").exists());
    }

    /// Runs commands for real, with stand-ins for dpkg and apt from `bin`.
    struct Sandbox {
        root: PathBuf,
    }

    impl crate::Runner for Sandbox {
        fn run(&self, program: &str, args: &[&str]) -> Result<String, String> {
            let path = std::env::var("PATH").unwrap_or_default();
            let output = std::process::Command::new(program)
                .args(args)
                .env("PATH", format!("{}:{path}", self.root.join("bin").display()))
                .env("SANDBOX", &self.root)
                .output()
                .map_err(|error| error.to_string())?;
            if output.status.success() {
                Ok(String::from_utf8_lossy(&output.stdout).into_owned())
            } else {
                Err(format!("{program}: {}", String::from_utf8_lossy(&output.stderr)))
            }
        }
    }

    /// A folder with a deb recipe whose package has a program, `~/opt/app`, and
    /// three configuration files in `~/etc`: `app.conf`, `edited.conf` and
    /// `unwanted.conf`.
    /// Returns the software declaring it with this `check`.
    fn deb_sandbox(root: &std::path::Path, check: &str) -> crate::Software {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(root.join("bin")).expect("folder");
        for (name, script) in [
            ("dpkg-query", "#!/bin/sh\n[ -e \"$SANDBOX/registered\" ] && echo 'install ok installed'\n"),
            // As apt and dpkg do: a version it already has is not unpacked
            // again unless it is told to reinstall, a configuration file that
            // was deleted stays away without `confmiss`, which brings back all
            // of them, and an edited one stops an unattended run without
            // `confold`.
            (
                "apt-get",
                r#"#!/bin/sh
[ "$1" = install ] || exit 0
home=$SANDBOX/home
case " $* " in
  *" --reinstall "*) ;;
  *) [ -e "$SANDBOX/registered" ] && exit 0 ;;
esac
mkdir -p "$home/opt" "$home/etc" && touch "$home/opt/app"
for conf in app edited unwanted; do
  file=$home/etc/$conf.conf
  if [ ! -e "$SANDBOX/registered" ]; then echo packaged > "$file"
  elif [ ! -e "$file" ]; then
    case "$*" in *Dpkg::Options::=--force-confmiss*) echo packaged > "$file" ;; esac
  elif [ "$(cat "$file")" != packaged ]; then
    case "$*" in *Dpkg::Options::=--force-confold*) ;; *) exit 1 ;; esac
  fi
done
touch "$SANDBOX/registered"
"#,
            ),
            // The deb's files, at the paths they are installed at.
            (
                "dpkg-deb",
                r#"#!/bin/sh
[ "$1" = --fsys-tarfile ] && [ -e "$2" ] || exit 1
files=$SANDBOX/files$SANDBOX/home/etc
mkdir -p "$files"
for conf in app edited unwanted; do echo packaged > "$files/$conf.conf"; done
tar -cf - -C "$SANDBOX/files" .
"#,
            ),
        ] {
            let path = root.join("bin").join(name);
            std::fs::write(&path, script).expect("written");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("executable");
        }
        std::fs::write(root.join("app.deb"), "x").expect("written");
        std::fs::write(root.join("wrapper"), "x").expect("written");
        let mut recipe: Recipe = toml::from_str(
            &r#"check = CHECK
[[steps]]
deb = "file://ROOT/app.deb"
package = "app"
[[steps]]
copy = "wrapper"
into = "~/bin/wrapper"
"#
            .replace("CHECK", check)
            .replace("ROOT", &root.to_string_lossy()),
        )
        .expect("parses");
        recipe.name = "app".into();
        recipe.dir = root.to_path_buf();
        crate::Software { recipes: vec![recipe], ..Default::default() }
    }

    /// Applies what is missing: how many items were, and the report.
    fn sandbox_round(root: &std::path::Path, software: &crate::Software) -> (usize, crate::action::Report) {
        let runner = Sandbox { root: root.to_path_buf() };
        let context = Context { runner: &runner, root: "/".into(), home: root.join("home"), suite: "noble".into() };
        let missing = crate::drift(software, &context).missing;
        let report =
            crate::apply(&crate::Received::for_tests(), &runner, &crate::plan(software, &missing, &context), true);
        (missing.len(), report)
    }

    #[test]
    fn a_file_missing_from_a_deb_is_repaired_along_with_a_missing_copy() {
        let dir = tempfile::tempdir().expect("temp");
        let home = dir.path().join("home");
        let software = deb_sandbox(dir.path(), r#"["~/opt/app"]"#);
        let round = || {
            let (missing, report) = sandbox_round(dir.path(), &software);
            (missing, report.succeeded())
        };
        assert_eq!(round(), (1, true));
        assert_eq!(round(), (0, true));
        std::fs::remove_file(home.join("opt/app")).expect("removed");
        std::fs::remove_file(home.join("bin/wrapper")).expect("removed");
        assert_eq!(round(), (1, true));
        assert!(home.join("opt/app").exists() && home.join("bin/wrapper").exists());
        assert_eq!(round(), (0, true));
    }

    #[test]
    fn only_a_required_configuration_file_of_a_deb_comes_back() {
        let dir = tempfile::tempdir().expect("temp");
        let etc = dir.path().join("home/etc");
        let software = deb_sandbox(dir.path(), r#"["~/opt/app", "~/etc/app.conf"]"#);
        let round = || {
            let (missing, report) = sandbox_round(dir.path(), &software);
            (missing, report.succeeded())
        };
        assert_eq!(round(), (1, true));
        assert_eq!(round(), (0, true));
        std::fs::write(etc.join("edited.conf"), "mine").expect("written");
        std::fs::remove_file(etc.join("app.conf")).expect("removed");
        std::fs::remove_file(etc.join("unwanted.conf")).expect("removed");
        assert_eq!(round(), (1, true));
        assert_eq!(std::fs::read_to_string(etc.join("app.conf")).expect("restored"), "packaged\n");
        assert_eq!(std::fs::read_to_string(etc.join("edited.conf")).expect("kept"), "mine");
        assert!(!etc.join("unwanted.conf").exists());
        assert_eq!(round(), (0, true));
    }

    #[test]
    fn a_check_that_no_step_brings_back_is_a_failure() {
        let dir = tempfile::tempdir().expect("temp");
        let software = deb_sandbox(dir.path(), r#"["~/opt/app", "~/opt/gone"]"#);
        for _ in 0..2 {
            let (missing, report) = sandbox_round(dir.path(), &software);
            assert_eq!(missing, 1);
            assert_eq!(report.failed.len(), 1);
            assert_eq!(report.failed[0].0, Item::new(Kind::Recipe, "app"));
            assert!(report.failed[0].1.contains("opt/gone is still missing"), "{report:?}");
        }
    }

    #[test]
    fn run_steps_must_show_they_are_done() {
        let mut recipe: Recipe = toml::from_str("[[steps]]\nrun = [\"make\", \"install\"]").expect("parses");
        assert!(recipe.check_steps().expect_err("no creates").contains("make install"));
        let root = tempfile::tempdir().expect("temp");
        let runner = Captured::default();
        assert!(!recipe.installed(&context(&runner, root.path())));
        recipe.steps[0] = Step::Run { run: vec!["make".into()], creates: Some("/usr/local/bin/x".into()), root: false };
        assert!(recipe.check_steps().is_ok());
    }

    #[test]
    fn debs_are_done_when_dpkg_has_them() {
        let runner = Captured::default().with("dpkg-query -W -f=${Status} t3", "install ok installed");
        let root = tempfile::tempdir().expect("temp");
        let context = context(&runner, root.path());
        let step = Step::Deb { deb: "https://example.org/t3.deb".into(), package: "t3".into(), sha256: None };
        assert!(step.done(&context));
        let missing = Step::Deb { deb: "https://example.org/other.deb".into(), package: "other".into(), sha256: None };
        assert!(!missing.done(&context));
    }

    #[test]
    fn leftovers_are_reported_when_present() {
        let root = tempfile::tempdir().expect("temp");
        std::fs::create_dir_all(root.path().join("home/robin/.t3/caches")).expect("folder");
        let runner = Captured::default();
        assert_eq!(t3_recipe().leftovers(&context(&runner, root.path())), ["~/.t3/caches"]);
    }
}
