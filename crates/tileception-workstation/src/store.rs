//! The store: its layout, and what its `software/` folder declares: one file
//! per install method, custom recipes, and per host what that host ignores.
//!
//! ```text
//! home/                 config files (see `files`)
//! desktop/              dconf settings (see `desktop`)
//! age-recipient.txt     the public key files are encrypted to (see `secrets`)
//! software/
//!   apt.toml            packages, and third-party repositories
//!   snap.toml           snaps
//!   flatpak.toml        remotes and apps
//!   appimage.toml       AppImages: URL, checksum and where they go
//!   tools.toml          uv, cargo (binstall), npm, bun and go tools
//!   recipes/<name>.toml custom setups (see `recipe`)
//!   hosts/<host>.toml   [ignore] lists for one host
//! ```
//!
//! Every file is optional. A missing file declares nothing.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::Permissions;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::recipe::Recipe;
use crate::{Item, Kind};

/// `apt.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Apt {
    pub packages: Vec<String>,
    pub repositories: Vec<AptRepository>,
}

/// A third-party apt repository, written as a deb822 `.sources` file with
/// its own signing key.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AptRepository {
    /// The file name: `/etc/apt/sources.list.d/<name>.sources`, and the key
    /// in `/etc/apt/keyrings/<name>.asc`.
    pub name: String,
    pub url: String,
    /// The suite; the system's release (`noble`) when left out.
    pub suite: Option<String>,
    #[serde(default = "main_component")]
    pub components: Vec<String>,
    /// Where the signing key is downloaded from.
    pub key: String,
    #[serde(default)]
    pub architectures: Vec<String>,
}

fn main_component() -> Vec<String> {
    vec!["main".into()]
}

/// `snap.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Snap {
    pub packages: Vec<SnapEntry>,
}

/// A snap: its name, or a table with options.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum SnapEntry {
    Name(String),
    Full {
        name: String,
        #[serde(default)]
        classic: bool,
        channel: Option<String>,
    },
}

impl SnapEntry {
    pub fn name(&self) -> &str {
        match self {
            SnapEntry::Name(name) | SnapEntry::Full { name, .. } => name,
        }
    }
}

/// `flatpak.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Flatpak {
    /// Installs for the user (`--user`) instead of system-wide.
    pub user: bool,
    pub remotes: Vec<FlatpakRemote>,
    pub apps: Vec<FlatpakEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FlatpakRemote {
    pub name: String,
    /// A `.flatpakrepo` URL.
    pub url: String,
}

/// A Flatpak app: its ID, or a table naming the remote and the branch.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum FlatpakEntry {
    App(String),
    Full { app: String, remote: Option<String>, branch: Option<String> },
}

impl FlatpakEntry {
    pub fn app_id(&self) -> &str {
        match self {
            FlatpakEntry::App(app) | FlatpakEntry::Full { app, .. } => app,
        }
    }

    /// The remote it comes from: Flathub unless it says otherwise.
    pub fn remote(&self) -> &str {
        match self {
            FlatpakEntry::Full { remote: Some(remote), .. } => remote,
            _ => "flathub",
        }
    }

    /// The branch: `stable` on Flathub unless it says otherwise. `None`, any
    /// branch, for another remote, whose default is not known.
    pub fn branch(&self) -> Option<&str> {
        match self {
            FlatpakEntry::Full { branch: Some(branch), .. } => Some(branch),
            _ => (self.remote() == "flathub").then_some("stable"),
        }
    }
}

/// `appimage.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AppImages {
    pub apps: Vec<AppImage>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppImage {
    pub name: String,
    pub url: String,
    /// The download is refused unless it has this SHA-256.
    pub sha256: Option<String>,
    /// Where it goes; `~/Applications/<name>.AppImage` when left out.
    pub path: Option<String>,
}

impl AppImage {
    pub fn path(&self) -> String {
        self.path.clone().unwrap_or_else(|| format!("{APPIMAGE_DIR}/{}.AppImage", self.name))
    }
}

/// Where AppImages go unless they say otherwise, and where extra ones are
/// looked for.
pub const APPIMAGE_DIR: &str = "~/Applications";

/// `tools.toml`: tools from language package managers.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Tools {
    /// `uv tool install`.
    #[serde(rename = "uv")]
    pub uv_tools: Vec<String>,
    /// `cargo binstall`.
    pub cargo: Vec<String>,
    /// `npm install -g`.
    pub npm: Vec<String>,
    /// `bun add -g`.
    pub bun: Vec<String>,
    /// `go install`, by module path: `golang.org/x/tools/gopls@latest`.
    #[serde(rename = "go")]
    pub go_tools: Vec<String>,
}

/// `hosts/<host>.toml`: what one host leaves out.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Host {
    /// Per kind (`apt`, `flatpak`…), names this host neither installs nor
    /// reports as extra.
    pub ignore: BTreeMap<String, Vec<String>>,
}

impl Host {
    pub fn ignores(&self, item: &Item) -> bool {
        self.ignore.get(item.kind.ident()).is_some_and(|names| names.iter().any(|name| name == &item.name))
    }
}

/// Everything the store declares for one host.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Software {
    pub apt: Apt,
    pub snap: Snap,
    pub flatpak: Flatpak,
    pub appimage: AppImages,
    pub tools: Tools,
    pub recipes: Vec<Recipe>,
    pub host: Host,
}

impl Software {
    /// Every item declared, in install order, before the host's ignore
    /// list is applied.
    pub fn declared(&self) -> Vec<Item> {
        fn names(kind: Kind, names: Vec<&str>) -> impl Iterator<Item = Item> + '_ {
            names.into_iter().map(move |name| Item::new(kind, name))
        }
        let remotes = self.flatpak_remotes();
        let tools = &self.tools;
        names(Kind::AptRepository, self.apt.repositories.iter().map(|repository| repository.name.as_str()).collect())
            .chain(names(Kind::Apt, self.apt.packages.iter().map(String::as_str).collect()))
            .chain(names(Kind::Snap, self.snap.packages.iter().map(SnapEntry::name).collect()))
            .chain(names(Kind::FlatpakRemote, remotes.iter().map(|remote| remote.name.as_str()).collect()))
            .chain(names(Kind::Flatpak, self.flatpak.apps.iter().map(FlatpakEntry::app_id).collect()))
            .chain(names(Kind::AppImage, self.appimage.apps.iter().map(|app| app.name.as_str()).collect()))
            .chain(names(Kind::UvTool, tools.uv_tools.iter().map(String::as_str).collect()))
            .chain(names(Kind::Cargo, tools.cargo.iter().map(String::as_str).collect()))
            .chain(names(Kind::Npm, tools.npm.iter().map(String::as_str).collect()))
            .chain(names(Kind::Bun, tools.bun.iter().map(String::as_str).collect()))
            .chain(names(
                Kind::GoTool,
                tools.go_tools.iter().map(|module| crate::methods::tools::go_binary(module)).collect(),
            ))
            .chain(names(Kind::Recipe, self.recipes.iter().map(|recipe| recipe.name.as_str()).collect()))
            .collect()
    }

    /// The declared items this host wants: everything but what it ignores.
    pub fn wanted(&self) -> Vec<Item> {
        self.declared().into_iter().filter(|item| !self.host.ignores(item)).collect()
    }

    /// The Flatpak remotes: those declared, plus Flathub when an app
    /// needs it and it is not declared.
    pub fn flatpak_remotes(&self) -> Vec<FlatpakRemote> {
        let mut remotes = self.flatpak.remotes.clone();
        let needs_flathub = self.flatpak.apps.iter().any(|app| app.remote() == "flathub");
        if needs_flathub && !remotes.iter().any(|remote| remote.name == "flathub") {
            remotes.push(FlatpakRemote { name: "flathub".into(), url: FLATHUB.into() });
        }
        remotes
    }
}

pub const FLATHUB: &str = "https://dl.flathub.org/repo/flathub.flatpakrepo";

/// A store on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Store {
    pub root: PathBuf,
}

impl Store {
    pub fn open(root: impl Into<PathBuf>) -> Store {
        Store { root: root.into() }
    }

    pub fn software_dir(&self) -> PathBuf {
        self.root.join("software")
    }

    /// Config files, in the file layer's own format.
    pub fn home_dir(&self) -> PathBuf {
        self.root.join("home")
    }

    /// `dconf.toml`, which lists the settings to sync, and one file with the
    /// values of each.
    pub fn desktop_dir(&self) -> PathBuf {
        self.root.join("desktop")
    }

    /// The public key that encrypted files are encrypted to. The private key
    /// is never in the store.
    pub fn recipient_file(&self) -> PathBuf {
        self.root.join("age-recipient.txt")
    }

    /// The file that declares items of this kind.
    pub fn file_for(&self, kind: Kind) -> PathBuf {
        let name = match kind {
            Kind::Apt | Kind::AptRepository => "apt.toml",
            Kind::Snap => "snap.toml",
            Kind::Flatpak | Kind::FlatpakRemote => "flatpak.toml",
            Kind::AppImage => "appimage.toml",
            Kind::UvTool | Kind::Cargo | Kind::Npm | Kind::Bun | Kind::GoTool => "tools.toml",
            Kind::Recipe => "recipes",
        };
        self.software_dir().join(name)
    }

    pub fn host_file(&self, host: &str) -> PathBuf {
        self.software_dir().join("hosts").join(format!("{}.toml", host_stem(host)))
    }

    /// Reads everything the store declares, with `host`'s ignore lists.
    /// Every problem is reported with its file.
    pub fn load(&self, host: &str) -> Result<Software, String> {
        let recipes_dir = self.file_for(Kind::Recipe);
        let mut recipes = Vec::new();
        for path in toml_files(&recipes_dir)? {
            let mut recipe: Recipe = read(&path)?.unwrap_or_default();
            recipe.check_steps().map_err(|error| format!("{}: {error}", path.display()))?;
            let stem = path.file_stem().map(|stem| stem.to_string_lossy().into_owned()).unwrap_or_default();
            if recipe.name.is_empty() {
                recipe.name = stem;
            }
            recipe.dir = recipes_dir.join(&recipe.name);
            recipes.push(recipe);
        }
        let software = Software {
            apt: read(&self.file_for(Kind::Apt))?.unwrap_or_default(),
            snap: read(&self.file_for(Kind::Snap))?.unwrap_or_default(),
            flatpak: read(&self.file_for(Kind::Flatpak))?.unwrap_or_default(),
            appimage: read(&self.file_for(Kind::AppImage))?.unwrap_or_default(),
            tools: read(&self.file_for(Kind::UvTool))?.unwrap_or_default(),
            recipes,
            host: read(&self.host_file(host))?.unwrap_or_default(),
        };
        check_unique(&software)?;
        Ok(software)
    }
}

/// A host name as a file name, as Tileception's own host files are named.
pub fn host_stem(host: &str) -> String {
    let stem: String = host
        .trim()
        .chars()
        .map(|character| match character {
            'A'..='Z' => character.to_ascii_lowercase(),
            'a'..='z' | '0'..='9' | '.' | '-' | '_' => character,
            _ => '-',
        })
        .collect();
    let stem = stem.trim_start_matches('.');
    if stem.is_empty() { "localhost".into() } else { stem.to_string() }
}

pub(crate) fn read<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => toml::from_str(&text).map(Some).map_err(|error| format!("{}: {error}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("{}: {error}", path.display())),
    }
}

/// Replaces a file at once, so that a sync tool or another program never sees
/// half of it. An existing file keeps its permissions; a new one gets `mode`,
/// less the umask.
pub(crate) fn replace(path: &Path, bytes: &[u8], mode: u32) -> Result<(), String> {
    let failed = |error: std::io::Error| format!("{}: {error}", path.display());
    let dir = path.parent().ok_or_else(|| format!("{}: not a file", path.display()))?;
    let mut new = tempfile::Builder::new()
        .prefix(".tileception-")
        .suffix(".new")
        .permissions(Permissions::from_mode(mode))
        .tempfile_in(dir)
        .map_err(failed)?;
    if let Ok(old) = std::fs::metadata(path) {
        new.as_file().set_permissions(old.permissions()).map_err(failed)?;
    }
    new.write_all(bytes).map_err(failed)?;
    new.persist(path).map_err(|error| failed(error.error))?;
    Ok(())
}

/// Whether a name from the store can be a file name.
pub(crate) fn plain_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with(['.', '-'])
        && name.chars().all(|character| character.is_ascii_alphanumeric() || "._-".contains(character))
}

fn toml_files(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("{}: {error}", dir.display())),
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "toml") && path.is_file())
        .collect();
    files.sort();
    Ok(files)
}

/// The same item twice would be installed twice and adopted ambiguously.
/// Names of repositories, remotes, AppImages and recipes become file names.
fn check_unique(software: &Software) -> Result<(), String> {
    let mut seen = BTreeSet::new();
    for item in software.declared() {
        let file_name = matches!(item.kind, Kind::AptRepository | Kind::FlatpakRemote | Kind::AppImage | Kind::Recipe);
        if item.name.trim().is_empty() || (file_name && !plain_name(&item.name)) {
            return Err(format!("{item}: use only letters, digits, '.', '_' and '-' in this name"));
        }
        if !seen.insert(item.clone()) {
            return Err(format!("{item} is declared twice"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn write(root: &Path, file: &str, text: &str) {
        let path = root.join(file);
        std::fs::create_dir_all(path.parent().expect("a folder")).expect("folder");
        std::fs::write(path, text).expect("written");
    }

    #[test]
    fn an_empty_store_declares_nothing() {
        let dir = tempfile::tempdir().expect("temp");
        let software = Store::open(dir.path()).load("laptop").expect("loads");
        assert_eq!(software, Software::default());
        assert!(software.declared().is_empty());
    }

    #[test]
    fn every_file_is_read_with_the_hosts_ignore_list() {
        let dir = tempfile::tempdir().expect("temp");
        write(
            dir.path(),
            "software/apt.toml",
            r#"
packages = ["git", "ripgrep"]
[[repositories]]
name = "docker"
url = "https://download.docker.com/linux/ubuntu"
components = ["stable"]
key = "https://download.docker.com/linux/ubuntu/gpg"
"#,
        );
        write(dir.path(), "software/snap.toml", r#"packages = ["firefox", { name = "code", classic = true }]"#);
        write(
            dir.path(),
            "software/flatpak.toml",
            r#"apps = ["org.gimp.GIMP", { app = "org.x.Y", remote = "other" }]
remotes = [{ name = "other", url = "https://example.org/other.flatpakrepo" }]"#,
        );
        write(dir.path(), "software/tools.toml", "uv = [\"ruff\"]\ngo = [\"golang.org/x/tools/gopls@latest\"]");
        write(dir.path(), "software/recipes/t3.toml", "check = [\"/opt/t3/t3\"]");
        write(dir.path(), "software/hosts/laptop.toml", "[ignore]\napt = [\"ripgrep\"]");
        let software = Store::open(dir.path()).load("Laptop").expect("loads");
        let wanted: Vec<String> = software.wanted().iter().map(Item::to_string).collect();
        assert_eq!(
            wanted,
            [
                "apt-repository:docker",
                "apt:git",
                "snap:firefox",
                "snap:code",
                "flatpak-remote:other",
                "flatpak-remote:flathub",
                "flatpak:org.gimp.GIMP",
                "flatpak:org.x.Y",
                "uv:ruff",
                "go:gopls",
                "recipe:t3",
            ]
        );
        assert_eq!(software.apt.repositories[0].suite, None);
        assert_eq!(software.recipes[0].dir, dir.path().join("software/recipes/t3"));
        // Another host installs everything.
        let other = Store::open(dir.path()).load("desktop").expect("loads");
        assert!(other.wanted().contains(&Item::new(Kind::Apt, "ripgrep")));
    }

    #[test]
    fn mistakes_name_their_file() {
        let dir = tempfile::tempdir().expect("temp");
        write(dir.path(), "software/apt.toml", "pakages = [\"git\"]");
        let error = Store::open(dir.path()).load("laptop").expect_err("a typo");
        assert!(error.contains("apt.toml"), "{error}");
        write(dir.path(), "software/apt.toml", "packages = [\"git\", \"git\"]");
        let error = Store::open(dir.path()).load("laptop").expect_err("twice");
        assert_eq!(error, "apt:git is declared twice");
        write(dir.path(), "software/apt.toml", "");
        write(dir.path(), "software/appimage.toml", "[[apps]]\nname = \"../x\"\nurl = \"https://x\"");
        let error = Store::open(dir.path()).load("laptop").expect_err("a path");
        assert!(error.starts_with("appimage:../x:"), "{error}");
        write(dir.path(), "software/appimage.toml", "");
        write(dir.path(), "software/recipes/x.toml", "[[steps]]\nrun = [\"true\"]");
        let error = Store::open(dir.path()).load("laptop").expect_err("no creates");
        assert!(error.contains("recipes/x.toml") && error.contains("creates"), "{error}");
    }

    #[test]
    fn host_names_become_file_names() {
        assert_eq!(host_stem("Robin's Laptop"), "robin-s-laptop");
        assert_eq!(host_stem(" "), "localhost");
    }
}
