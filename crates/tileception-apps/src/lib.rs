//! Application discovery and search without a desktop-session dependency.

mod autostart;
mod defaults;
mod desktop;
mod icons;

pub use autostart::{AutostartEntry, autostart_entries, scan_autostart};
pub use defaults::{Associations, set_default};
pub use desktop::{interpreted_program, launched_program};
pub use icons::IconLookup;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

#[derive(Clone, Debug)]
pub struct App {
    pub desktop_id: String,
    pub name: String,
    pub generic_name: Option<String>,
    pub comment: Option<String>,
    pub keywords: Vec<String>,
    pub icon: Option<String>,
    /// A shell-quoted command with desktop field codes removed.
    pub exec: String,
    /// The same command as separate, unquoted arguments.
    pub args: Vec<String>,
    /// Where in `args` extra arguments go (see [`command_line_with`]).
    pub extra_args_at: usize,
    pub terminal: bool,
    pub categories: Vec<String>,
    pub wm_class: Option<String>,
    pub hidden: bool,
    /// Extra entry points from `[Desktop Action ...]` groups, in `Actions=` order.
    pub actions: Vec<AppAction>,
    /// For a terminal emulator, the options it declares for being started.
    pub terminal_args: TerminalArgs,
    /// The `MimeType=` types it opens.
    pub mime_types: Vec<String>,
    /// The desktop file it was read from.
    pub source: PathBuf,
}

impl App {
    /// The program the entry runs: its Exec line's first word, or, when that
    /// is `env`, a shell or an interpreter starting it (`sh -c 'VAR=1 steam'`,
    /// `python3 /opt/app.py`), the program or script behind it.
    pub fn program(&self) -> Option<String> {
        desktop::launched_program(&self.args)
    }

    /// Whether the entry is known to run another script than `script`: both
    /// give full paths, which lead to different files. Of an entry for an
    /// ordinary program or a shell script this cannot be said, since that may
    /// start `script` itself.
    fn runs_other_script(&self, script: &Path) -> bool {
        desktop::launched_script(&self.args).is_some_and(|runs| are_different_files(Path::new(&runs), script))
    }
}

/// A terminal emulator's options from the proposed freedesktop Default
/// Terminal Execution Specification (`X-TerminalArg*` keys), when its entry
/// declares them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TerminalArgs {
    /// `X-TerminalArgExec`: what goes before a command to run, such as
    /// `-e` or `--`.
    pub exec: Option<String>,
    /// `X-TerminalArgDir`: the option for the starting folder, such as
    /// `--working-directory=` (the folder follows directly after `=`).
    pub dir: Option<String>,
}

impl TerminalArgs {
    /// The arguments that start a terminal in `directory`: the folder right
    /// after an option ending in `=`, else as the next argument (an option
    /// of several words, such as `start --cwd`, is split).
    pub fn dir_args(&self, directory: &str) -> Option<Vec<String>> {
        let option = self.dir.as_deref()?;
        Some(if option.ends_with('=') {
            vec![format!("{option}{directory}")]
        } else {
            option.split_whitespace().map(str::to_owned).chain([directory.to_owned()]).collect()
        })
    }
}

/// One desktop action, such as Firefox's "New Private Window".
#[derive(Clone, Debug)]
pub struct AppAction {
    pub action_id: String,
    pub name: String,
    pub icon: Option<String>,
    /// Shell-quoted like [`App::exec`].
    pub exec: String,
}

/// Whether two full paths lead to different files, symlinks followed. A path
/// that is not full does not say which file it is.
fn are_different_files(one: &Path, other: &Path) -> bool {
    let resolve = |path: &Path| fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    one.is_absolute() && other.is_absolute() && one != other && resolve(one) != resolve(other)
}

#[derive(Clone, Debug)]
pub struct Usage {
    pub count: u32,
    pub last_used: SystemTime,
}

struct Searchable {
    name: String,
    secondary: Vec<String>,
    /// Action names, in the order of `App::actions`.
    actions: Vec<String>,
}

pub struct AppIndex {
    apps: BTreeMap<String, App>,
    normalized: HashMap<String, Searchable>,
    dirs: Vec<PathBuf>,
    desktop: String,
    locale: String,
    path: Vec<PathBuf>,
    snapshot: BTreeMap<PathBuf, (Option<SystemTime>, u64)>,
}

impl AppIndex {
    pub fn scan(dirs: &[PathBuf], desktop: &str) -> Self {
        let locale = ["LC_ALL", "LC_MESSAGES", "LANG"]
            .iter()
            .find_map(|key| env::var(key).ok().filter(|value| !value.is_empty()))
            .unwrap_or_default();
        let path = env::var_os("PATH").map(|value| env::split_paths(&value).collect::<Vec<_>>()).unwrap_or_default();
        Self::scan_with_options(dirs, desktop, &locale, &path)
    }

    /// Explicit locale and executable search paths make scans deterministic.
    pub fn scan_with_options(dirs: &[PathBuf], desktop: &str, locale: &str, path: &[PathBuf]) -> Self {
        let mut index = Self {
            apps: BTreeMap::new(),
            normalized: HashMap::new(),
            dirs: dirs.to_vec(),
            desktop: desktop.to_owned(),
            locale: locale.to_owned(),
            path: path.to_vec(),
            snapshot: BTreeMap::new(),
        };
        index.refresh();
        index
    }

    pub fn scan_default() -> Self {
        let dirs = data_dirs().into_iter().map(|dir| dir.join("applications")).collect::<Vec<_>>();
        let desktop = env::var("XDG_CURRENT_DESKTOP")
            .ok()
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "Tileception".to_owned());
        Self::scan(&dirs, &desktop)
    }

    pub fn get(&self, desktop_id: &str) -> Option<&App> {
        self.apps.get(desktop_id)
    }

    /// The application whose entry runs `program`, compared by file name so
    /// `/usr/bin/keepassxc` finds `Exec=keepassxc`, and looking through a
    /// wrapper (see [`App::program`]) so a shell is never mistaken for the
    /// entry that uses it. An entry giving the full path of another file comes
    /// last: `/opt/a/main.py` is not `/opt/b/main.py` when both have an entry.
    /// Of the others, shown entries come first, then the one named after the
    /// program, then the one with the fewest arguments: `foot` is
    /// `foot.desktop`, not `foot-server.desktop` with its `foot --server`.
    pub fn by_program(&self, program: &Path) -> Option<&App> {
        self.best_by_program(program, |_| true)
    }

    /// As [`AppIndex::by_program`], for the script an interpreter runs. An
    /// entry for another script of that name does not count.
    pub fn by_script(&self, script: &Path) -> Option<&App> {
        self.best_by_program(script, |app| !app.runs_other_script(script))
    }

    fn best_by_program(&self, program: &Path, accepts: impl Fn(&App) -> bool) -> Option<&App> {
        let name = program.file_name()?;
        let runs = |app: &&App| app.program().is_some_and(|runs| Path::new(&runs).file_name() == Some(name));
        self.apps.values().filter(runs).filter(|app| accepts(app)).min_by_key(|app| {
            let named = Path::new(&app.desktop_id).file_stem() == Some(name);
            let elsewhere = app.program().is_some_and(|runs| are_different_files(Path::new(&runs), program));
            (elsewhere, app.hidden, !named, app.args.iter().filter(|arg| !arg.starts_with('%')).count())
        })
    }

    /// The application a window belongs to, by its Wayland app ID or X11
    /// class: the entry of that name, else one that declares it
    /// (`StartupWMClass`), else one that runs a program of that name. Case
    /// does not matter, since X11 classes are often capitalised. `script` is
    /// the script the window's process runs, if any: toolkits use its file
    /// name as the ID, which another script's entry can share.
    pub fn by_window(&self, app_id: &str, script: Option<&Path>) -> Option<&App> {
        if app_id.is_empty() {
            return None;
        }
        let desktop_id = format!("{app_id}.desktop");
        let declares = |app: &&App| app.wm_class.as_ref().is_some_and(|class| class.eq_ignore_ascii_case(app_id));
        let by_name = |name: &str| {
            self.best_by_program(Path::new(name), |app| !script.is_some_and(|script| app.runs_other_script(script)))
        };
        self.get(&desktop_id)
            .or_else(|| self.apps.values().find(|app| !app.hidden && declares(app)))
            .or_else(|| self.apps.values().find(declares))
            .or_else(|| self.apps.values().find(|app| app.desktop_id.eq_ignore_ascii_case(&desktop_id)))
            .or_else(|| by_name(app_id))
            .or_else(|| by_name(&app_id.to_lowercase()))
    }

    pub fn refresh(&mut self) {
        self.apps.clear();
        self.normalized.clear();
        // Taken before the files are read, so a change made meanwhile is seen
        // by `changed_since_scan`.
        let mut snapshot = BTreeMap::new();
        let mut seen = HashSet::new();
        for dir in &self.dirs {
            let mut files = Vec::new();
            walk(dir, &mut files, &mut snapshot);
            files.sort();
            for file in files {
                let Some(relative) = file.strip_prefix(dir).ok() else {
                    continue;
                };
                let desktop_id = relative.to_string_lossy().replace(std::path::MAIN_SEPARATOR, "-");
                if !seen.insert(desktop_id.clone()) {
                    continue;
                }
                let Some(mut app) = fs::read_to_string(&file)
                    .ok()
                    .and_then(|text| desktop::parse(&text, &desktop_id, &self.desktop, &self.locale, &self.path))
                else {
                    continue;
                };
                app.source = file.clone();
                self.normalized.insert(
                    desktop_id.clone(),
                    Searchable {
                        name: normalize(&app.name),
                        secondary: app
                            .generic_name
                            .iter()
                            .chain(app.keywords.iter())
                            .map(|value| normalize(value))
                            .chain(std::iter::once(normalize(&desktop::program(&app.exec))))
                            .collect(),
                        actions: app.actions.iter().map(|action| normalize(&action.name)).collect(),
                    },
                );
                self.apps.insert(desktop_id, app);
            }
        }
        self.snapshot = snapshot;
    }

    pub fn changed_since_scan(&self) -> bool {
        self.snapshot != snapshot(&self.dirs)
    }

    pub fn search(&self, query: &str, usage: &HashMap<String, Usage>, limit: usize) -> Vec<&App> {
        let query = normalize(query.trim());
        let mut matches = self
            .apps
            .values()
            .filter(|app| !app.hidden)
            .filter_map(|app| {
                let normalized = &self.normalized[&app.desktop_id];
                let rank = if query.is_empty() || normalized.name == query {
                    0
                } else if normalized.name.starts_with(&query) {
                    1
                } else if normalized
                    .name
                    .split(|character: char| !character.is_alphanumeric())
                    .any(|word| word.starts_with(&query))
                {
                    2
                } else if normalized.name.contains(&query) {
                    3
                } else if subsequence(&query, &normalized.name) {
                    4
                } else if normalized.secondary.iter().any(|value| value.contains(&query)) {
                    5
                } else {
                    return None;
                };
                Some((rank, app))
            })
            .collect::<Vec<_>>();
        matches.sort_by(|(left_rank, left), (right_rank, right)| {
            let left_usage = usage.get(&left.desktop_id);
            let right_usage = usage.get(&right.desktop_id);
            left_rank
                .cmp(right_rank)
                .then_with(|| {
                    right_usage.map_or(0, |entry| entry.count).cmp(&left_usage.map_or(0, |entry| entry.count))
                })
                .then_with(|| right_usage.map(|entry| entry.last_used).cmp(&left_usage.map(|entry| entry.last_used)))
                .then_with(|| self.normalized[&left.desktop_id].name.cmp(&self.normalized[&right.desktop_id].name))
                .then_with(|| left.desktop_id.cmp(&right.desktop_id))
        });
        matches.into_iter().take(limit).map(|(_, app)| app).collect()
    }
}

impl AppIndex {
    /// Desktop actions of visible apps whose name matches every word of the
    /// query, alone or together with the app's name ("private window",
    /// "firefox private"). Actions named from the start come first.
    pub fn search_actions(&self, query: &str, limit: usize) -> Vec<(&App, &AppAction)> {
        let query = normalize(query.trim());
        let words = query.split_whitespace().collect::<Vec<_>>();
        if words.is_empty() {
            return Vec::new();
        }
        let starts_word = |text: &str, word: &str| {
            text.split(|character: char| !character.is_alphanumeric()).any(|part| part.starts_with(word))
        };
        let mut matches = self
            .apps
            .values()
            .filter(|app| !app.hidden)
            .flat_map(|app| {
                let normalized = &self.normalized[&app.desktop_id];
                let words = &words;
                let query = &query;
                app.actions.iter().zip(&normalized.actions).filter_map(move |(action, name)| {
                    let rank = if name.starts_with(query.as_str()) {
                        0
                    } else if words.iter().all(|word| starts_word(name, word)) {
                        1
                    } else if words.iter().all(|word| starts_word(name, word) || starts_word(&normalized.name, word))
                        && words.iter().any(|word| starts_word(name, word))
                    {
                        2
                    } else {
                        return None;
                    };
                    Some((rank, app, action))
                })
            })
            .collect::<Vec<_>>();
        matches.sort_by(|(left_rank, left, _), (right_rank, right, _)| {
            left_rank
                .cmp(right_rank)
                .then_with(|| self.normalized[&left.desktop_id].name.cmp(&self.normalized[&right.desktop_id].name))
        });
        matches.into_iter().take(limit).map(|(_, app, action)| (app, action)).collect()
    }
}

/// The command line for a desktop action, with the app's terminal setting.
pub fn action_command_line(app: &App, action: &AppAction, terminal: &str) -> String {
    if app.terminal && !terminal.trim().is_empty() {
        format!("{} {}", terminal.trim(), action.exec)
    } else {
        action.exec.clone()
    }
}

/// The terminal prefix is trusted caller configuration, interpreted by the shell.
pub fn command_line(app: &App, terminal: &str) -> String {
    command_line_with(app, terminal, &[])
}

/// Like [`command_line`], with `extra` added as literal arguments where the
/// entry would take files or URLs (ahead of a Flatpak forwarding marker), or
/// at the end. An option the entry already sets wins: `--opt=value` or `--opt`
/// is skipped when the entry has `--opt` or `--opt=...` itself. For a bare
/// `--opt`, the following argument is treated as its value unless it starts
/// with `-`, and is skipped too.
pub fn command_line_with(app: &App, terminal: &str, extra: &[String]) -> String {
    let given = |arg: &str| {
        let Some(option) = arg.split('=').next().filter(|name| name.starts_with("--") && name.len() > 2) else {
            return false;
        };
        app.args.iter().any(|own| own == option || own.strip_prefix(option).is_some_and(|rest| rest.starts_with('=')))
    };
    let mut args = extra.iter().peekable();
    let mut extra = Vec::new();
    while let Some(arg) = args.next() {
        if given(arg) {
            if !arg.contains('=') && args.peek().is_some_and(|value| !value.starts_with('-')) {
                args.next();
            }
        } else {
            extra.push(desktop::shell_quote(arg));
        }
    }
    let exec = if extra.is_empty() {
        app.exec.clone()
    } else {
        let position = app.extra_args_at.min(app.args.len());
        let quoted = app.args.iter().map(|arg| desktop::shell_quote(arg)).collect::<Vec<_>>();
        quoted[..position].iter().chain(&extra).chain(&quoted[position..]).cloned().collect::<Vec<_>>().join(" ")
    };
    if app.terminal && !terminal.trim().is_empty() { format!("{} {}", terminal.trim(), exec) } else { exec }
}

fn normalize(text: &str) -> String {
    text.nfkd().filter(|character| !is_combining_mark(*character)).flat_map(char::to_lowercase).collect()
}

fn subsequence(query: &str, text: &str) -> bool {
    let mut chars = text.chars();
    query.chars().all(|needle| chars.by_ref().any(|character| character == needle))
}

/// Where the user's own desktop entries go (`~/.local/share/applications`);
/// one there takes precedence over a system entry with the same id.
pub fn user_applications_dir() -> Option<PathBuf> {
    env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")))
        .map(|data| data.join("applications"))
}

fn data_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(home) = env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")))
    {
        dirs.push(home);
    }
    let system = env::var_os("XDG_DATA_DIRS")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    dirs.extend(env::split_paths(&system).filter(|path| path.is_absolute()));
    dirs
}

fn snapshot(dirs: &[PathBuf]) -> BTreeMap<PathBuf, (Option<SystemTime>, u64)> {
    let mut result = BTreeMap::new();
    for dir in dirs {
        walk(dir, &mut Vec::new(), &mut result);
    }
    result
}

fn walk(dir: &Path, files: &mut Vec<PathBuf>, state: &mut BTreeMap<PathBuf, (Option<SystemTime>, u64)>) {
    if let Ok(metadata) = fs::metadata(dir) {
        state.insert(dir.to_owned(), (metadata.modified().ok(), metadata.len()));
    }
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else { continue };
        if kind.is_dir() {
            walk(&path, files, state);
        } else if path.extension().is_some_and(|ext| ext == "desktop") {
            if let Ok(metadata) = fs::metadata(&path) {
                state.insert(path.clone(), (metadata.modified().ok(), metadata.len()));
            }
            files.push(path);
        }
    }
}
