//! Drift: where the system differs from the store, and the two answers to
//! each difference. Adopt writes an extra item into the store, so every
//! machine gets it. Ignore writes it into this host's ignore list, so this
//! host neither installs it nor reports it again.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use toml_edit::{Array, DocumentMut, Item as TomlItem, Table, Value};

use crate::methods::method;
use crate::{Context, Item, Kind, Software, Store};

/// Differences between the store and the system.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Drift {
    /// Wanted by the store and not installed, in install order.
    pub missing: Vec<Item>,
    /// Installed and neither declared nor ignored: adopt or ignore.
    pub extra: Vec<Item>,
    /// Leftover folders of installed recipes that are still there.
    pub leftovers: Vec<(Item, String)>,
    /// Kinds whose installed items could not be listed, while the store
    /// wants some: all of them count as missing.
    pub errors: Vec<(Kind, String)>,
}

impl Drift {
    /// Nothing to install, adopt, ignore or clean up.
    pub fn is_empty(&self) -> bool {
        self.missing.is_empty() && self.extra.is_empty() && self.leftovers.is_empty() && self.errors.is_empty()
    }
}

/// Compares what the store wants with what the system has.
pub fn drift(software: &Software, context: &Context) -> Drift {
    let wanted = software.wanted();
    let declared: BTreeSet<Item> = software.declared().into_iter().collect();
    let mut installed: BTreeMap<Kind, BTreeSet<String>> = BTreeMap::new();
    let mut result = Drift::default();
    for kind in Kind::ALL {
        let wants_some = wanted.iter().any(|item| item.kind == kind);
        let method = method(kind);
        if !wants_some && !method.reports_extra(kind) {
            continue;
        }
        match method.installed(kind, software, context) {
            Ok(names) => {
                if method.reports_extra(kind) {
                    result.extra.extend(
                        names
                            .iter()
                            .map(|name| Item::new(kind, name))
                            .filter(|item| !declared.contains(item) && !software.host.ignores(item)),
                    );
                }
                installed.insert(kind, names);
            }
            // A method that is not there has nothing installed, which only
            // matters when the store wants something from it.
            Err(error) if wants_some => result.errors.push((kind, error)),
            Err(_) => {}
        }
    }
    result.missing = wanted
        .into_iter()
        .filter(|item| !installed.get(&item.kind).is_some_and(|names| names.contains(&item.name)))
        .collect();
    for recipe in &software.recipes {
        let item = Item::new(Kind::Recipe, &recipe.name);
        if software.host.ignores(&item) || result.missing.contains(&item) {
            continue;
        }
        result.leftovers.extend(recipe.leftovers(context).into_iter().map(|dir| (item.clone(), dir)));
    }
    result
}

/// Adds an extra item to the store file of its kind, so that every machine
/// installs it. Items that need more than a name (an AppImage's URL, a
/// repository's key, a recipe's steps) are described in the store by hand.
pub fn adopt(store: &Store, item: &Item) -> Result<(), String> {
    let key = match item.kind {
        Kind::Apt | Kind::Snap => "packages",
        Kind::Flatpak => "apps",
        Kind::UvTool | Kind::Cargo | Kind::Npm | Kind::Bun => item.kind.ident(),
        Kind::GoTool => {
            return Err(format!(
                "{item}: go installs by module path; add it to `go` in {} by hand",
                store.file_for(item.kind).display()
            ));
        }
        Kind::AptRepository | Kind::FlatpakRemote | Kind::AppImage | Kind::Recipe => {
            return Err(format!(
                "{item}: needs more than a name; describe it in {} by hand",
                store.file_for(item.kind).display()
            ));
        }
    };
    append(&store.file_for(item.kind), None, key, &item.name)
}

/// Adds an item to `host`'s ignore list: this host neither installs it nor
/// reports it.
pub fn ignore(store: &Store, host: &str, item: &Item) -> Result<(), String> {
    append(&store.host_file(host), Some("ignore"), item.kind.ident(), &item.name)
}

/// Adds `value` to the list `key` (in `table`), keeping the file's comments
/// and layout. Nothing changes when it is there already.
fn append(path: &Path, table: Option<&str>, key: &str, value: &str) -> Result<(), String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(format!("{}: {error}", path.display())),
    };
    let mut doc: DocumentMut = text.parse().map_err(|error| format!("{}: {error}", path.display()))?;
    let mut parent: &mut Table = doc.as_table_mut();
    if let Some(name) = table {
        parent = parent
            .entry(name)
            .or_insert_with(|| TomlItem::Table(Table::new()))
            .as_table_mut()
            .ok_or_else(|| format!("{}: {name} is not a table", path.display()))?;
    }
    let list = parent
        .entry(key)
        .or_insert_with(|| TomlItem::Value(Value::Array(Array::new())))
        .as_array_mut()
        .ok_or_else(|| format!("{}: {key} is not a list", path.display()))?;
    let present = list.iter().any(|entry| {
        entry.as_str() == Some(value)
            || entry.as_inline_table().is_some_and(|table| {
                ["name", "id"].iter().any(|field| table.get(field).and_then(Value::as_str) == Some(value))
            })
    });
    if present {
        return Ok(());
    }
    list.push(value);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|error| format!("{}: {error}", dir.display()))?;
    }
    let tmp = path.with_extension("toml.new");
    std::fs::write(&tmp, doc.to_string()).map_err(|error| format!("{}: {error}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|error| format!("{}: {error}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{Captured, context};

    fn fixture() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().expect("temp");
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/store");
        copy_dir(&source, dir.path());
        let store = Store::open(dir.path());
        (dir, store)
    }

    fn copy_dir(from: &Path, into: &Path) {
        std::fs::create_dir_all(into).expect("folder");
        for entry in std::fs::read_dir(from).expect("listed").flatten() {
            let target = into.join(entry.file_name());
            if entry.path().is_dir() {
                copy_dir(&entry.path(), &target);
            } else {
                std::fs::copy(entry.path(), target).expect("copied");
            }
        }
    }

    /// A machine that has part of the fixture store, and some things of its
    /// own.
    fn machine() -> Captured {
        Captured::default()
            .with("apt-mark showmanual", "git\nripgrep\nhtop\n")
            .with("snap list", "Name Version Rev Tracking Publisher Notes\nfirefox 1 1 latest/stable mozilla -\nspotify 1 1 latest/stable spotify -\n")
            .with("flatpak list --app --columns=application", "org.gimp.GIMP\n")
            .with("flatpak remotes --columns=name", "flathub\n")
            .with("uv tool list", "ruff v0.4.1\n- ruff\n")
            .failing("cargo install --list", "cargo: not found")
            .with("npm ls -g --depth=0 --json", r#"{"dependencies":{"prettier":{},"typescript":{}}}"#)
    }

    #[test]
    fn missing_and_extra_items_are_reported_per_kind() {
        let (_dir, store) = fixture();
        let software = store.load("vm").expect("loads");
        let root = tempfile::tempdir().expect("temp");
        let runner = machine();
        let drift = drift(&software, &context(&runner, root.path()));
        let names = |items: &[Item]| items.iter().map(Item::to_string).collect::<Vec<_>>();
        assert_eq!(
            names(&drift.missing),
            [
                "apt-repository:docker",
                "apt:docker-ce",
                "flatpak:org.keepassxc.KeePassXC",
                "appimage:Obsidian",
                "cargo:cargo-plane",
                "go:gopls",
                "recipe:t3",
            ]
        );
        // `code` is ignored on this host, and bun is not there and not wanted.
        assert_eq!(names(&drift.extra), ["apt:htop", "snap:spotify", "npm:typescript"]);
        assert_eq!(drift.errors.iter().map(|(kind, _)| *kind).collect::<Vec<_>>(), [Kind::Cargo, Kind::GoTool]);
        assert!(!drift.is_empty());
    }

    #[test]
    fn a_machine_that_matches_has_no_drift() {
        let dir = tempfile::tempdir().expect("temp");
        let store = Store::open(dir.path());
        std::fs::create_dir_all(store.software_dir()).expect("folder");
        std::fs::write(store.file_for(Kind::Apt), "packages = [\"git\"]").expect("written");
        let software = store.load("vm").expect("loads");
        let runner = Captured::default().with("apt-mark showmanual", "git\n");
        let drift = drift(&software, &context(&runner, dir.path()));
        assert!(drift.is_empty(), "{drift:?}");
    }

    #[test]
    fn adopting_and_ignoring_clear_the_extras() {
        let (_dir, store) = fixture();
        std::fs::write(
            store.file_for(Kind::Apt),
            "# Packages.\npackages = [\"git\", \"ripgrep\", \"docker-ce\"] # mine\n",
        )
        .expect("written");
        adopt(&store, &Item::new(Kind::Apt, "htop")).expect("adopted");
        adopt(&store, &Item::new(Kind::Apt, "htop")).expect("adopted twice");
        adopt(&store, &Item::new(Kind::Npm, "typescript")).expect("adopted");
        ignore(&store, "vm", &Item::new(Kind::Snap, "spotify")).expect("ignored");
        assert!(adopt(&store, &Item::new(Kind::AppImage, "Krita")).expect_err("needs a URL").contains("appimage.toml"));
        let apt = std::fs::read_to_string(store.file_for(Kind::Apt)).expect("read");
        assert!(apt.starts_with("# Packages.\n"), "{apt}");
        assert!(apt.contains("\"docker-ce\", \"htop\"]"), "{apt}");
        assert_eq!(apt.matches("htop").count(), 1);
        let host = std::fs::read_to_string(store.host_file("vm")).expect("read");
        assert!(host.contains("snap = [\"code\", \"spotify\"]"), "{host}");

        let software = store.load("vm").expect("loads");
        let root = tempfile::tempdir().expect("temp");
        let runner = machine();
        assert!(drift(&software, &context(&runner, root.path())).extra.is_empty());
    }

    #[test]
    fn ignoring_on_a_new_host_writes_its_file() {
        let (_dir, store) = fixture();
        ignore(&store, "Laptop", &Item::new(Kind::Recipe, "t3")).expect("ignored");
        let host = std::fs::read_to_string(store.host_file("laptop")).expect("read");
        assert_eq!(host, "[ignore]\nrecipe = [\"t3\"]\n");
        let software = store.load("laptop").expect("loads");
        assert!(!software.wanted().contains(&Item::new(Kind::Recipe, "t3")));
    }

    #[test]
    fn leftovers_of_installed_recipes_are_reported() {
        let (_dir, store) = fixture();
        let software = store.load("vm").expect("loads");
        let root = tempfile::tempdir().expect("temp");
        for dir in ["opt/t3", "home/robin/.t3/caches", "usr/local/bin"] {
            std::fs::create_dir_all(root.path().join(dir)).expect("folder");
        }
        std::fs::write(root.path().join("opt/t3/t3"), "").expect("file");
        std::fs::write(root.path().join("usr/local/bin/t3"), "").expect("file");
        let runner = machine();
        let drift = drift(&software, &context(&runner, root.path()));
        assert!(!drift.missing.contains(&Item::new(Kind::Recipe, "t3")));
        assert_eq!(drift.leftovers, [(Item::new(Kind::Recipe, "t3"), "~/.t3/caches".to_string())]);
    }

    #[test]
    fn the_plan_installs_sources_before_what_comes_from_them() {
        let (_dir, store) = fixture();
        let software = store.load("vm").expect("loads");
        let root = tempfile::tempdir().expect("temp");
        let runner = machine();
        let context = context(&runner, root.path());
        let drift = drift(&software, &context);
        let plan = crate::plan(&software, &drift.missing, &context);
        let lines: Vec<String> =
            plan.iter().flat_map(|action| action.commands.iter().map(|command| command.line())).collect();
        let update = lines.iter().position(|line| line == "sudo apt-get update").expect("an update");
        let docker = lines.iter().position(|line| line == "sudo apt-get install -y docker-ce").expect("docker");
        assert!(update < docker, "{lines:#?}");
        assert!(lines.contains(
            &"sudo flatpak install -y --noninteractive --system flathub org.keepassxc.KeePassXC".to_string()
        ));
        assert!(lines.contains(&"cargo binstall --no-confirm cargo-plane".to_string()));
        assert!(lines.contains(&"go install golang.org/x/tools/gopls@latest".to_string()));
    }
}
