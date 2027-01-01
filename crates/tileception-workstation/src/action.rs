//! What installing one missing item takes, and running it.

use crate::{Context, Item, Received, Runner, Store, drift, plan};

/// One program to run, as the user or as root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Command {
    pub program: String,
    pub args: Vec<String>,
    /// Needs root: run through `sudo -n` unless already root.
    pub root: bool,
}

impl Command {
    pub fn user(program: &str, args: &[&str]) -> Command {
        Command { program: program.into(), args: args.iter().map(|arg| arg.to_string()).collect(), root: false }
    }

    pub fn root(program: &str, args: &[&str]) -> Command {
        Command { root: true, ..Command::user(program, args) }
    }

    /// A shell script with its arguments as `$1`, `$2`…, never spliced into
    /// the script.
    pub fn shell(script: &str, args: &[&str], root: bool) -> Command {
        let mut all = vec!["-c", script, "sh"];
        all.extend_from_slice(args);
        Command { root, ..Command::user("sh", &all) }
    }

    /// The command line for people.
    pub fn line(&self) -> String {
        let words = std::iter::once(self.program.as_str()).chain(self.args.iter().map(String::as_str));
        let line = words.map(quote).collect::<Vec<_>>().join(" ");
        if self.root { format!("sudo {line}") } else { line }
    }
}

fn quote(word: &str) -> String {
    let plain = !word.is_empty()
        && word.chars().all(|character| character.is_ascii_alphanumeric() || "-_./:=@+,%~".contains(character));
    if plain { word.to_string() } else { format!("'{}'", word.replace('\'', r"'\''")) }
}

/// Installing one item: its commands, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Action {
    pub item: Item,
    pub commands: Vec<Command>,
}

/// Result of [`apply()`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    pub done: Vec<Item>,
    /// Items that could not be installed, with the reason. Later items were
    /// still tried.
    pub failed: Vec<(Item, String)>,
}

impl Report {
    pub fn succeeded(&self) -> bool {
        self.failed.is_empty()
    }
}

/// Installs missing software declared for `host`. Loads `store`, verifies it against the received
/// store and checks for conflict copies before planning any installs. Runs root commands through
/// `sudo -n` unless `as_root` is true.
pub fn apply(
    received: &Received,
    store: &Store,
    host: &str,
    context: &Context,
    as_root: bool,
) -> Result<Report, String> {
    let software = store.load(host);
    // Check for conflict copies after loading to catch copies that arrived during the read. Report
    // them before any load error because a recipe copy can cause that error.
    received.check(store)?;
    let software = software?;
    let missing = drift(&software, context).missing;
    Ok(run(context.runner, &plan(&software, &missing, context), as_root))
}

/// Runs the actions in order. A failing command stops its own action only:
/// the report lists failures and the remaining actions still run.
pub(crate) fn run(runner: &dyn Runner, actions: &[Action], as_root: bool) -> Report {
    let mut report = Report::default();
    'actions: for action in actions {
        for command in &action.commands {
            let mut args: Vec<&str> = command.args.iter().map(String::as_str).collect();
            let program = if command.root && !as_root {
                args.splice(0..0, ["-n", command.program.as_str()]);
                "sudo"
            } else {
                command.program.as_str()
            };
            if let Err(error) = runner.run(program, &args) {
                report.failed.push((action.item.clone(), error));
                continue 'actions;
            }
        }
        report.done.push(action.item.clone());
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Kind;
    use crate::testing::{Captured, Sandbox};

    #[test]
    fn only_software_of_the_received_store_is_installed() {
        let (clean, other) = (Sandbox::new(), Sandbox::new());
        other.write("Sync/store/software/tools.toml", "uv = [\"ruff\", \"black\"]");
        let runner = Captured::default().with("uv tool list", "black v1\n- black\n").with("uv tool install ruff", "");
        let context = other.context(&runner);
        let received = Received::for_store(&clean.store);
        assert!(
            apply(&received, &other.store, "vm", &context, false)
                .expect_err("refused")
                .contains("the received store is")
        );
        assert!(runner.ran.borrow().is_empty());
        let received = Received::for_store(&other.store);
        let report = apply(&received, &other.store, "vm", &context, false).expect("applied");
        assert_eq!((report.done, report.failed), (vec![Item::new(Kind::UvTool, "ruff")], Vec::new()));
        // Refuse a conflict copy that arrived after receiving the store.
        runner.ran.borrow_mut().clear();
        other.write("Sync/store/software/tools.sync-conflict-20261201-101010-ABCDEFG.toml", "uv = []");
        assert!(
            apply(&received, &other.store, "vm", &context, false).expect_err("refused").contains("conflict copies")
        );
        assert!(runner.ran.borrow().is_empty());
        // Report the conflict copy even when it prevents the store from loading.
        let recipe = "name = \"t3\"\ncheck = [\"/opt/t3\"]\n[[steps]]\nlink = \"/opt/t3\"\ntarget = \"/x\"\n";
        clean.write("Sync/store/software/recipes/t3.toml", recipe);
        let received = Received::for_store(&clean.store);
        let copy = clean.write("Sync/store/software/recipes/t3.sync-conflict-20261201-101010-ABCDEFG.toml", recipe);
        assert!(clean.store.load("vm").expect_err("twice").contains("declared twice"));
        let error = apply(&received, &clean.store, "vm", &context, false).expect_err("refused");
        assert!(error.contains(&copy.display().to_string()), "{error}");
        assert!(runner.ran.borrow().is_empty());
    }

    #[test]
    fn a_failing_action_does_not_stop_the_others() {
        let runner = Captured::default()
            .with("sudo -n apt-get install -y git", "")
            .failing("flatpak install -y org.gimp.GIMP", "flatpak: no remote")
            .with("uv tool install ruff", "");
        let actions = [
            Action {
                item: Item::new(Kind::Apt, "git"),
                commands: vec![Command::root("apt-get", &["install", "-y", "git"])],
            },
            Action {
                item: Item::new(Kind::Flatpak, "org.gimp.GIMP"),
                commands: vec![
                    Command::user("flatpak", &["install", "-y", "org.gimp.GIMP"]),
                    Command::user("never", &["run"]),
                ],
            },
            Action {
                item: Item::new(Kind::UvTool, "ruff"),
                commands: vec![Command::user("uv", &["tool", "install", "ruff"])],
            },
        ];
        let report = run(&runner, &actions, false);
        assert_eq!(report.done, [Item::new(Kind::Apt, "git"), Item::new(Kind::UvTool, "ruff")]);
        assert_eq!(report.failed, [(Item::new(Kind::Flatpak, "org.gimp.GIMP"), "flatpak: no remote".to_string())]);
        assert!(!runner.ran.borrow().iter().any(|line| line.starts_with("never")));
        assert!(!report.succeeded());
    }

    #[test]
    fn root_runs_root_commands_directly() {
        let runner = Captured::default().with("apt-get install -y git", "");
        let actions = [Action {
            item: Item::new(Kind::Apt, "git"),
            commands: vec![Command::root("apt-get", &["install", "-y", "git"])],
        }];
        assert!(run(&runner, &actions, true).succeeded());
    }

    #[test]
    fn command_lines_quote_what_needs_it() {
        let command = Command::shell("echo \"$1\" > it's", &["a b"], true);
        assert_eq!(command.line(), r#"sudo sh -c 'echo "$1" > it'\''s' sh 'a b'"#);
        assert_eq!(Command::user("uv", &["tool", "install", "ruff"]).line(), "uv tool install ruff");
    }
}
