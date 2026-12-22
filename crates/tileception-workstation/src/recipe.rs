//! Custom recipes, for software that no single install method covers: a
//! deb, a copy in `/opt`, a command-line link and wrapper scripts, in that
//! order. `software/recipes/<name>.toml`:
//!
//! ```toml
//! description = "T3 Code"
//! # Installed when these exist. Without it, when every step is done.
//! check = ["/opt/t3/t3", "/usr/local/bin/t3"]
//! # Folders that hold the app's state: kept, and captured by the file layer.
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
    /// Any command. Done when `creates` exists; without it, it runs
    /// whenever the recipe is installed.
    Run {
        run: Vec<String>,
        creates: Option<String>,
        #[serde(default)]
        root: bool,
    },
}

/// Whether a path needs root to write: anywhere outside the home folder.
fn needs_root(context: &Context, path: &str) -> bool {
    !context.real(path).starts_with(&context.home)
}

impl Step {
    fn done(&self, context: &Context) -> bool {
        match self {
            Step::Deb { package, .. } => context
                .runner
                .run("dpkg-query", &["-W", "-f=${Status}", package])
                .is_ok_and(|status| status.contains("install ok installed")),
            Step::Archive { into, .. } | Step::Copy { into, .. } => context.exists(into),
            Step::Link { link, .. } => context.exists(link),
            Step::Run { creates, .. } => creates.as_deref().is_some_and(|path| context.exists(path)),
        }
    }

    fn commands(&self, recipe: &Recipe, context: &Context) -> Vec<Command> {
        let real = |path: &str| context.real(path).to_string_lossy().into_owned();
        let sha = |sha256: &Option<String>| sha256.clone().unwrap_or_default();
        match self {
            Step::Deb { deb, sha256, .. } => vec![Command::shell(
                concat!(
                    "set -e; file=$(mktemp --suffix=.deb); trap 'rm -f \"$file\"' EXIT; ",
                    "curl -fsSL -o \"$file\" \"$1\"; ",
                    "if [ -n \"$2\" ]; then echo \"$2  $file\" | sha256sum -c --quiet; fi; ",
                    "chmod 644 \"$file\"; apt-get install -y \"$file\""
                ),
                &[deb, &sha(sha256)],
                true,
            )],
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
                vec![Command {
                    root: needs_root(context, into),
                    ..Command::user("install", &["-D", "-m", mode, &from, &real(into)])
                }]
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
    /// Installed: every `check` path exists, or without `check`, every
    /// step that can tell is done.
    pub fn installed(&self, context: &Context) -> bool {
        if self.check.is_empty() {
            self.steps.iter().all(|step| matches!(step, Step::Run { creates: None, .. }) || step.done(context))
        } else {
            self.check.iter().all(|path| context.exists(path))
        }
    }

    /// The steps that are not done yet, as one action. Commands without
    /// `creates` always run with it.
    pub fn plan(&self, context: &Context) -> Action {
        let commands =
            self.steps.iter().filter(|step| !step.done(context)).flat_map(|step| step.commands(self, context));
        Action { item: Item::new(Kind::Recipe, &self.name), commands: commands.collect() }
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
        assert_eq!(lines[3], "install -D -m 0755 /store/software/recipes/t3/t3-here /home/robin/.local/bin/t3-here");
    }

    #[test]
    fn done_steps_are_skipped_and_check_decides() {
        let root = tempfile::tempdir().expect("temp");
        std::fs::create_dir_all(root.path().join("opt/t3")).expect("folder");
        std::fs::write(root.path().join("opt/t3/t3"), "").expect("file");
        let runner = Captured::default();
        let context = context(&runner, root.path());
        let recipe = t3_recipe();
        // `check` names the link too, which is missing.
        assert!(!recipe.installed(&context));
        let plan = recipe.plan(&context);
        assert!(plan.commands.iter().all(|command| command.program != "sh"), "{plan:?}");
        std::fs::create_dir_all(root.path().join("usr/local/bin")).expect("folder");
        std::os::unix::fs::symlink("/opt/t3/t3", root.path().join("usr/local/bin/t3")).expect("link");
        assert!(recipe.installed(&context));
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
