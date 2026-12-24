//! Workstation sync: the software, config files and desktop settings a
//! workstation should have, declared in a self-hosted store, compared with
//! what the machine has, and applied.
//!
//! The store is a folder, synced by any tool or cloned from a self-hosted
//! git remote. Its `software/` folder holds one file per install method
//! ([`store`]), custom recipes for setups that span several methods
//! ([`recipe`]) and, per host, what that host ignores. [`drift`] compares
//! the store with the system and offers adopt or ignore for each
//! difference; [`plan`] turns what is missing into commands, and [`apply()`]
//! does both and runs them.
//!
//! Config files go through a [`FileLayer`] ([`files`]), with encrypted ones
//! unlocked by [`secrets`], and dconf settings through [`desktop`]. Both
//! compare three versions, so what changed on this machine is reported and
//! never overwritten ([`sync`]). [`transport`] brings the store up to date
//! first and refuses it while it holds sync conflict copies: everything that
//! applies the store asks for the [`Received`] that [`receive`] returns.
//!
//! Programs are run through a [`Runner`] and files are looked up below a
//! root folder ([`Context`]), so everything here is tested on captured
//! output.

pub mod action;
pub mod desktop;
pub mod drift;
pub mod files;
pub mod machine;
pub mod methods;
pub mod recipe;
pub mod secrets;
pub mod store;
pub mod sync;
pub mod transport;

use std::collections::BTreeSet;
use std::fmt;
use std::path::{Path, PathBuf};

pub use action::{Action, Command, Report, apply};
pub use desktop::Desktop;
pub use drift::{Drift, adopt, drift, ignore};
pub use files::FileLayer;
pub use machine::Machine;
pub use methods::plan;
pub use secrets::{AgeKey, Secrets};
pub use store::{Software, Store};
pub use tileception_updates::{Runner, System};
pub use transport::{Folder, Git, Received, Transport, receive, send};

/// The kind of thing the store declares, which also says how it is
/// installed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    Apt,
    AptRepository,
    Snap,
    Flatpak,
    FlatpakRemote,
    AppImage,
    UvTool,
    Cargo,
    Npm,
    Bun,
    GoTool,
    Recipe,
}

impl Kind {
    pub const ALL: [Kind; 12] = [
        Kind::AptRepository,
        Kind::Apt,
        Kind::Snap,
        Kind::FlatpakRemote,
        Kind::Flatpak,
        Kind::AppImage,
        Kind::UvTool,
        Kind::Cargo,
        Kind::Npm,
        Kind::Bun,
        Kind::GoTool,
        Kind::Recipe,
    ];

    /// The name used in item names (`apt:git`) and in a host's ignore lists.
    pub fn ident(self) -> &'static str {
        match self {
            Kind::Apt => "apt",
            Kind::AptRepository => "apt-repository",
            Kind::Snap => "snap",
            Kind::Flatpak => "flatpak",
            Kind::FlatpakRemote => "flatpak-remote",
            Kind::AppImage => "appimage",
            Kind::UvTool => "uv",
            Kind::Cargo => "cargo",
            Kind::Npm => "npm",
            Kind::Bun => "bun",
            Kind::GoTool => "go",
            Kind::Recipe => "recipe",
        }
    }

    pub fn from_ident(ident: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|kind| kind.ident() == ident)
    }
}

/// One thing the store declares or the system has: `apt:git`,
/// `flatpak:org.gimp.GIMP`, `recipe:t3`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Item {
    pub kind: Kind,
    pub name: String,
}

impl Item {
    pub fn new(kind: Kind, name: impl Into<String>) -> Item {
        Item { kind, name: name.into() }
    }

    /// `apt:git` as an item.
    pub fn parse(text: &str) -> Result<Item, String> {
        let (kind, name) =
            text.split_once(':').ok_or_else(|| format!("{text}: expected <kind>:<name>, such as apt:git"))?;
        let kind = Kind::from_ident(kind).ok_or_else(|| {
            let kinds: Vec<_> = Kind::ALL.iter().map(|kind| kind.ident()).collect();
            format!("{text}: unknown kind {kind}; one of {}", kinds.join(", "))
        })?;
        if name.trim().is_empty() {
            return Err(format!("{text}: no name"));
        }
        Ok(Item::new(kind, name.trim()))
    }
}

impl fmt::Display for Item {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}:{}", self.kind.ident(), self.name)
    }
}

/// The system being compared with the store: how programs run, where its
/// files are, whose home folder `~` is and which release it runs.
pub struct Context<'a> {
    pub runner: &'a dyn Runner,
    /// System files are read below this folder: `/`, or one standing in for
    /// it in tests. Commands always use the real paths.
    pub root: PathBuf,
    /// The user's home folder, as commands see it.
    pub home: PathBuf,
    /// The Ubuntu release the package archive is for, such as `noble`: the
    /// suite of a third-party apt repository that names none.
    pub suite: String,
}

impl<'a> Context<'a> {
    /// The running system, for the user whose home is `$HOME`.
    pub fn system(runner: &'a dyn Runner) -> Context<'a> {
        let files = tileception_updates::Files::default();
        Context {
            runner,
            root: PathBuf::from("/"),
            home: std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/root")),
            suite: tileception_updates::release::system(&files).archive,
        }
    }

    /// A path from the store as commands see it: `~/x` in the home folder.
    pub fn real(&self, path: &str) -> PathBuf {
        match path.strip_prefix("~/") {
            Some(rest) => self.home.join(rest),
            None if path == "~" => self.home.clone(),
            None => PathBuf::from(path),
        }
    }

    /// Where to look for a path from the store: below the root.
    pub fn local(&self, path: &str) -> PathBuf {
        self.below_root(&self.real(path))
    }

    pub fn below_root(&self, real: &Path) -> PathBuf {
        self.root.join(real.strip_prefix("/").unwrap_or(real))
    }

    pub fn exists(&self, path: &str) -> bool {
        self.local(path).symlink_metadata().is_ok()
    }

    /// The names of the entries in a folder, empty when it is missing.
    pub fn list_dir(&self, path: &str) -> BTreeSet<String> {
        std::fs::read_dir(self.local(path))
            .map(|entries| entries.flatten().map(|entry| entry.file_name().to_string_lossy().into_owned()).collect())
            .unwrap_or_default()
    }
}

#[cfg(test)]
pub(crate) mod testing {
    use std::cell::RefCell;
    use std::collections::HashMap;

    use super::*;

    /// Answers programs with captured output, keyed by the command line,
    /// and notes what was run. A command it has no answer for fails as a
    /// missing program does.
    #[derive(Default)]
    pub struct Captured {
        pub answers: HashMap<String, Result<String, String>>,
        pub ran: RefCell<Vec<String>>,
    }

    impl Captured {
        pub fn with(mut self, command: &str, output: &str) -> Captured {
            self.answers.insert(command.to_string(), Ok(output.to_string()));
            self
        }

        pub fn failing(mut self, command: &str, error: &str) -> Captured {
            self.answers.insert(command.to_string(), Err(error.to_string()));
            self
        }
    }

    impl Runner for Captured {
        fn run(&self, program: &str, args: &[&str]) -> Result<String, String> {
            let line = std::iter::once(program).chain(args.iter().copied()).collect::<Vec<_>>().join(" ");
            self.ran.borrow_mut().push(line.clone());
            self.answers.get(&line).cloned().unwrap_or_else(|| Err(format!("{program}: not found")))
        }
    }

    /// A folder standing in for a home folder, with a store and Tileception's
    /// own folders in it, for tests that run real programs.
    pub struct Sandbox {
        pub dir: tempfile::TempDir,
        pub store: Store,
        pub machine: Machine,
    }

    impl Sandbox {
        pub fn new() -> Sandbox {
            let dir = tempfile::tempdir().expect("temp");
            let home = dir.path().join("home");
            let store = Store::open(home.join("Sync/store"));
            std::fs::create_dir_all(&store.root).expect("store");
            let machine =
                Machine { data: home.join(".local/share/tileception"), state: home.join(".local/state/tileception") };
            Sandbox { dir, store, machine }
        }

        pub fn home(&self) -> PathBuf {
            self.dir.path().join("home")
        }

        pub fn context<'a>(&self, runner: &'a dyn Runner) -> Context<'a> {
            Context { runner, root: PathBuf::from("/"), home: self.home(), suite: "noble".into() }
        }

        /// Writes a file in the home folder.
        pub fn write(&self, file: &str, bytes: impl AsRef<[u8]>) -> PathBuf {
            let path = self.home().join(file);
            std::fs::create_dir_all(path.parent().expect("a folder")).expect("folder");
            std::fs::write(&path, bytes).expect("written");
            path
        }

        pub fn read(&self, file: &str) -> String {
            std::fs::read_to_string(self.home().join(file)).expect("read")
        }
    }

    /// Whether a program the test needs is there; says so when it is not.
    pub fn have(program: &str) -> bool {
        let found = std::process::Command::new(program).arg("--version").output().is_ok()
            || std::process::Command::new(program).arg("help").output().is_ok();
        if !found {
            eprintln!("skipped: {program} is not installed");
        }
        found
    }

    pub fn context<'a>(runner: &'a dyn Runner, root: &Path) -> Context<'a> {
        Context { runner, root: root.to_path_buf(), home: PathBuf::from("/home/robin"), suite: "noble".into() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn items_read_and_print_as_kind_and_name() {
        let item = Item::parse("flatpak:org.gimp.GIMP").expect("an item");
        assert_eq!(item, Item::new(Kind::Flatpak, "org.gimp.GIMP"));
        assert_eq!(item.to_string(), "flatpak:org.gimp.GIMP");
        assert!(Item::parse("git").is_err());
        assert!(Item::parse("brew:git").expect_err("unknown").contains("apt-repository"));
        assert!(Item::parse("apt: ").is_err());
        for kind in Kind::ALL {
            assert_eq!(Kind::from_ident(kind.ident()), Some(kind));
        }
    }

    #[test]
    fn store_paths_resolve_in_the_home_folder_and_below_the_root() {
        let runner = testing::Captured::default();
        let context = testing::context(&runner, Path::new("/tmp/root"));
        assert_eq!(context.real("~/Applications/x"), PathBuf::from("/home/robin/Applications/x"));
        assert_eq!(context.real("/opt/t3"), PathBuf::from("/opt/t3"));
        assert_eq!(context.local("~/.t3"), PathBuf::from("/tmp/root/home/robin/.t3"));
        assert_eq!(context.local("/opt/t3"), PathBuf::from("/tmp/root/opt/t3"));
    }
}
