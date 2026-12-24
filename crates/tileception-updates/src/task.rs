//! The changes the update manager makes to the system, each a fixed set of
//! programs with checked arguments. A task is run as root: in the helper
//! that polkit starts, or in Tileception itself when that runs as root.

use std::io::{BufRead, BufReader, Read};
use std::process::{Command, Stdio};

use crate::{Files, apps, apt, automatic, firmware, mint, mirrors, release, switched_off};

/// Where the helper is installed. The polkit policy names this path.
pub const HELPER: &str = "/usr/libexec/tileception-updates-helper";

/// The polkit policy that lets the helper run.
pub const POLICY: &str = "/usr/share/polkit-1/actions/org.tileception.updates.policy";

/// What the helper writes before the reason a task failed.
pub const FAILED: &str = "tileception-updates-helper: ";

/// A change to the system, run as root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Task {
    /// Refresh the package lists.
    Refresh,
    /// Install these updates, or every one for none.
    Install(Vec<String>),
    /// Install named updates while keeping skipped packages at exact versions.
    InstallKeeping { names: Vec<String>, keep: Vec<String> },
    /// Refresh the package lists, then install these packages, which are not
    /// installed yet.
    Add(Vec<String>),
    /// The kernel queue: packages to install and to remove in one
    /// transaction, purging the configuration of what goes or keeping it.
    Kernels { install: Vec<String>, remove: Vec<String>, purge: bool },
    /// Remove exactly these packages.
    Remove(Vec<String>),
    /// Remove the dependencies nothing needs any more.
    Autoremove,
    /// Finish what `dpkg` left half done, then settle broken dependencies.
    Repair,
    /// Update these Flatpaks, of the user's installation or the system's.
    Flatpak { refs: Vec<String>, user: bool },
    /// Refresh these snaps.
    Snap(Vec<String>),
    /// Flash the newest firmware for these devices.
    Firmware(Vec<String>),
    /// Upgrade these uvenv tools, and uvenv itself when it is named.
    Uvenv(Vec<String>),
    /// Hold these packages at their version, or let them update again.
    Hold { names: Vec<String>, hold: bool },
    /// Turn automatic updates on or off, retiring unattended-upgrades on Mint.
    Automatic(bool),
    /// Use this mirror for the release and its updates, then refresh.
    Mirror(String),
    /// Switch these sources on again for the installed release, then
    /// refresh: `<file>#<index>`, as `switched_off` lists them.
    Sources(Vec<String>),
    /// Offer every release or only LTS releases. Turning offers off is left
    /// to the file itself.
    Track(release::Track),
}

impl Task {
    pub fn title(&self) -> &'static str {
        match self {
            Task::Refresh => "Checking for updates",
            Task::Install(_) | Task::InstallKeeping { .. } => "Installing updates",
            Task::Add(_) => "Installing packages",
            Task::Kernels { .. } => "Changing kernels",
            Task::Remove(_) => "Removing packages",
            Task::Autoremove => "Removing unneeded packages",
            Task::Repair => "Repairing packages",
            Task::Flatpak { .. } => "Updating Flatpaks",
            Task::Snap(_) => "Refreshing snaps",
            Task::Firmware(_) => "Updating firmware",
            Task::Uvenv(_) => "Updating uvenv tools",
            Task::Hold { hold: true, .. } => "Holding packages",
            Task::Hold { hold: false, .. } => "Releasing held packages",
            Task::Automatic(true) => "Turning on automatic updates",
            Task::Automatic(false) => "Turning off automatic updates",
            Task::Mirror(_) => "Changing the mirror",
            Task::Sources(_) => "Switching sources on",
            Task::Track(_) => "Changing release upgrade track",
        }
    }

    /// Every title a task can have, to read a kept log back.
    pub const TITLES: [&'static str; 18] = [
        "Checking for updates",
        "Installing updates",
        "Installing packages",
        "Changing kernels",
        "Removing packages",
        "Removing unneeded packages",
        "Repairing packages",
        "Updating Flatpaks",
        "Refreshing snaps",
        "Updating firmware",
        "Updating uvenv tools",
        "Holding packages",
        "Releasing held packages",
        "Turning on automatic updates",
        "Turning off automatic updates",
        "Changing the mirror",
        "Switching sources on",
        "Changing release upgrade track",
    ];

    /// Whether the task needs root. A user's own Flatpaks and uvenv tools
    /// are theirs to update.
    pub fn needs_root(&self) -> bool {
        !matches!(self, Task::Flatpak { user: true, .. } | Task::Uvenv(_))
    }

    /// How many things it changes, for a progress count; 0 when unknown.
    pub fn count(&self) -> usize {
        match self {
            Task::Install(names)
            | Task::Add(names)
            | Task::Remove(names)
            | Task::Snap(names)
            | Task::Firmware(names)
            | Task::Uvenv(names)
            | Task::Sources(names) => names.len(),
            Task::InstallKeeping { names, .. } => names.len(),
            Task::Hold { names, .. } => names.len(),
            Task::Flatpak { refs, .. } => refs.len(),
            Task::Kernels { install, remove, .. } => install.len() + remove.len(),
            _ => 0,
        }
    }

    /// The programs to run as root, in order, each with its arguments. The
    /// last one decides whether the task succeeded.
    pub fn commands(&self) -> Result<Vec<Vec<String>>, String> {
        let apt = |args: Vec<String>| {
            let mut command = vec!["apt-get".to_string(), "-o".into(), "DPkg::Lock::Timeout=60".into()];
            command.extend(args);
            command
        };
        Ok(match self {
            Task::Refresh => vec![apt(vec!["update".into()])],
            Task::Install(names) => vec![apt(apt::upgrade_args(names, false)?)],
            Task::InstallKeeping { names, keep } => {
                checked(names, apt::valid_name, "a package")?;
                checked(
                    keep,
                    |pin| {
                        pin.split_once('=')
                            .is_some_and(|(name, version)| apt::valid_name(name) && apt::valid_name(version))
                    },
                    "a package pinned to a version",
                )?;
                let mut args = apt::upgrade_args(names, false)?;
                args.extend(keep.iter().cloned());
                vec![apt(args)]
            }
            Task::Add(names) => vec![apt(vec!["update".into()]), apt(apt::install_args(names)?)],
            Task::Kernels { install, remove, purge } => {
                vec![apt(apt::transaction_args(install, remove, *purge, false)?)]
            }
            Task::Remove(names) => vec![apt(apt::purge_args(names, false)?)],
            Task::Autoremove => vec![apt(apt::autoremove_args(false))],
            Task::Repair => vec![
                ["dpkg", "--force-confdef", "--force-confold", "--configure", "-a"].map(String::from).to_vec(),
                apt(apt::repair_args(false)),
            ],
            Task::Flatpak { refs, user } => {
                checked(refs, apps::valid_flatpak, "a Flatpak")?;
                let mut command: Vec<String> = ["flatpak", "update", "-y", "--noninteractive"].map(String::from).into();
                command.push(if *user { "--user" } else { "--system" }.into());
                command.extend(refs.iter().cloned());
                vec![command]
            }
            Task::Snap(names) => {
                checked(names, apps::valid_snap, "a snap")?;
                let mut command: Vec<String> = ["snap", "refresh"].map(String::from).into();
                command.extend(names.iter().cloned());
                vec![command]
            }
            Task::Firmware(ids) => {
                checked(ids, firmware::valid_device, "a device")?;
                // One device at a time: fwupdmgr takes one.
                ids.iter()
                    .map(|device| {
                        ["fwupdmgr", "update", "--assume-yes", "--no-reboot-check", device.as_str()]
                            .map(String::from)
                            .to_vec()
                    })
                    .collect()
            }
            Task::Uvenv(names) => {
                checked(names, apps::valid_python_package, "a Python package")?;
                let program = apps::uvenv_program().unwrap_or_else(|| "uvenv".into());
                let tools: Vec<String> = names.iter().filter(|name| *name != "uvenv").cloned().collect();
                let mut commands = Vec::new();
                if !tools.is_empty() {
                    let mut command = vec![program.clone(), "upgrade".into()];
                    command.extend(tools);
                    commands.push(command);
                }
                // Last: it replaces the program that ran the others.
                if names.iter().any(|name| name == "uvenv") {
                    commands.push(vec![program, "self".into(), "update".into()]);
                }
                commands
            }
            Task::Hold { names, hold } => {
                checked(names, apt::valid_name, "a package")?;
                let mut command = vec!["apt-mark".to_string(), if *hold { "hold" } else { "unhold" }.to_string()];
                command.extend(names.iter().cloned());
                vec![command]
            }
            // Backend-specific changes are handled by `run`.
            Task::Automatic(_) => Vec::new(),
            Task::Track(release::Track::Never) => return Err("release upgrades are disabled in the config file".into()),
            Task::Track(_) => Vec::new(),
            Task::Mirror(url) => {
                if !mirrors::valid(url) {
                    return Err(format!("{url:?} is not a mirror address"));
                }
                // A mirror that cannot be reached is only a warning to
                // `apt-get update`: `run` looks for it, so that the sources
                // are put back. Other sources that fail are left alone.
                vec![apt(vec!["update".into()])]
            }
            Task::Sources(ids) => {
                checked(ids, |reference| switched_off::parse_reference(reference).is_some(), "a switched-off source")?;
                vec![apt(vec!["update".into()])]
            }
        })
    }

    /// Whether the task changes packages, so that the computer must stay on
    /// until it ends. Refreshing the lists can be cut short.
    pub fn changes_packages(&self) -> bool {
        !matches!(
            self,
            Task::Refresh
                | Task::Hold { .. }
                | Task::Automatic(_)
                | Task::Mirror(_)
                | Task::Sources(_)
                | Task::Track(_)
        )
    }

    /// The helper's arguments for this task. The first one is what the
    /// polkit policy tells apart: `refresh` needs no password, `change` does.
    pub fn to_args(&self) -> Vec<String> {
        let change = |kind: &str, rest: Vec<String>| {
            let mut args = vec!["change".to_string(), kind.to_string()];
            args.extend(rest);
            args
        };
        match self {
            Task::Refresh => vec!["refresh".into()],
            Task::Install(names) => change("install", names.clone()),
            Task::InstallKeeping { names, keep } => {
                let mut rest = names.clone();
                rest.push("--keep".into());
                rest.extend(keep.iter().cloned());
                change("install-keeping", rest)
            }
            Task::Add(names) => change("add", names.clone()),
            Task::Kernels { install, remove, purge } => {
                let mut rest = vec![if *purge { "purge" } else { "keep" }.to_string()];
                rest.extend(install.iter().map(|name| format!("+{name}")));
                rest.extend(remove.iter().map(|name| format!("-{name}")));
                change("kernels", rest)
            }
            Task::Remove(names) => change("remove", names.clone()),
            Task::Autoremove => change("autoremove", Vec::new()),
            Task::Repair => change("repair", Vec::new()),
            Task::Flatpak { refs, user } => {
                let mut rest = vec![if *user { "user" } else { "system" }.to_string()];
                rest.extend(refs.iter().cloned());
                change("flatpak", rest)
            }
            Task::Snap(names) => change("snap", names.clone()),
            Task::Firmware(ids) => change("firmware", ids.clone()),
            Task::Uvenv(names) => change("uvenv", names.clone()),
            Task::Hold { names, hold } => change(if *hold { "hold" } else { "unhold" }, names.clone()),
            Task::Automatic(enable) => change("automatic", vec![if *enable { "on" } else { "off" }.to_string()]),
            Task::Mirror(url) => change("mirror", vec![url.clone()]),
            Task::Sources(ids) => change("sources", ids.clone()),
            Task::Track(track) => change("track", vec![track.word().to_string()]),
        }
    }

    /// The task the helper was asked for. Nothing but these forms is taken,
    /// and every package name is checked before anything runs.
    pub fn from_args(args: &[String]) -> Result<Task, String> {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let owned = |names: &[&str]| names.iter().map(|name| (*name).to_string()).collect::<Vec<_>>();
        let task = match args.as_slice() {
            ["refresh"] => Task::Refresh,
            ["change", "install", names @ ..] => Task::Install(owned(names)),
            ["change", "install-keeping", rest @ ..] => {
                let split = rest.iter().position(|word| *word == "--keep").ok_or("missing kept packages")?;
                Task::InstallKeeping { names: owned(&rest[..split]), keep: owned(&rest[split + 1..]) }
            }
            ["change", "add", names @ ..] => Task::Add(owned(names)),
            ["change", "remove", names @ ..] => Task::Remove(owned(names)),
            ["change", "autoremove"] => Task::Autoremove,
            ["change", "repair"] => Task::Repair,
            ["change", "flatpak", which @ ("system" | "user"), refs @ ..] if !refs.is_empty() => {
                Task::Flatpak { refs: owned(refs), user: *which == "user" }
            }
            ["change", "snap", names @ ..] if !names.is_empty() => Task::Snap(owned(names)),
            ["change", "firmware", ids @ ..] if !ids.is_empty() => Task::Firmware(owned(ids)),
            ["change", "uvenv", names @ ..] if !names.is_empty() => Task::Uvenv(owned(names)),
            ["change", which @ ("hold" | "unhold"), names @ ..] if !names.is_empty() => {
                Task::Hold { names: owned(names), hold: *which == "hold" }
            }
            ["change", "automatic", which @ ("on" | "off")] => Task::Automatic(*which == "on"),
            ["change", "mirror", url] => Task::Mirror((*url).to_string()),
            ["change", "sources", ids @ ..] => Task::Sources(owned(ids)),
            ["change", "track", "lts"] => Task::Track(release::Track::Lts),
            ["change", "track", "normal"] => Task::Track(release::Track::Normal),
            ["change", "kernels", mode @ ("purge" | "keep"), names @ ..] => {
                let mut install = Vec::new();
                let mut remove = Vec::new();
                for name in names {
                    match (name.strip_prefix('+'), name.strip_prefix('-')) {
                        (Some(name), _) => install.push(name.to_string()),
                        (_, Some(name)) => remove.push(name.to_string()),
                        _ => return Err(format!("{name:?} must start with + (install) or - (remove)")),
                    }
                }
                Task::Kernels { install, remove, purge: *mode == "purge" }
            }
            _ => {
                return Err(
                    "usage: refresh | change install|add|remove|autoremove|repair|kernels|flatpak|snap|firmware|hold|unhold|automatic|mirror|sources|track ..."
                        .into(),
                );
            }
        };
        // Refuses what is not a package name, and an empty removal.
        task.commands()?;
        Ok(task)
    }
}

/// Refuses a list with a name its tool would not take as one.
fn checked(names: &[String], valid: fn(&str) -> bool, what: &str) -> Result<(), String> {
    match names.iter().find(|name| !valid(name)) {
        Some(name) => Err(format!("{name:?} is not {what}")),
        None if names.is_empty() => Err("nothing to change".into()),
        None => Ok(()),
    }
}

/// Whether this process runs as root.
pub fn is_root() -> bool {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata("/proc/self").is_ok_and(|meta| meta.uid() == 0)
}

/// A program as root runs it: without questions, in the C locale so its
/// output parses.
/// Text without terminal escape sequences (`ESC [ ... letter`), which
/// uvenv writes even when no terminal reads it.
fn plain(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut characters = text.chars();
    while let Some(character) = characters.next() {
        if character != '\u{1b}' {
            plain.push(character);
        } else if characters.next() == Some('[') {
            // Parameters and intermediates, up to the final byte.
            for character in characters.by_ref() {
                if ('@'..='~').contains(&character) {
                    break;
                }
            }
        }
    }
    plain
}

fn program(arguments: &[String]) -> Option<Command> {
    let (name, rest) = arguments.split_first()?;
    let mut command = Command::new(name);
    command.args(rest).env("DEBIAN_FRONTEND", "noninteractive").env("LC_ALL", "C").stdin(Stdio::null());
    Some(command)
}

/// What goes before a program so that logind refuses to shut down, restart
/// or sleep until it ends: nothing where logind takes no such lock, as in a
/// container.
fn inhibitor(title: &str) -> Vec<String> {
    let lock: Vec<String> =
        ["systemd-inhibit", "--what=shutdown:sleep", "--who=Tileception", &format!("--why={title}"), "--mode=block"]
            .iter()
            .map(|part| (*part).to_string())
            .collect();
    let mut probe = lock.clone();
    probe.push("true".into());
    let works = program(&probe).is_some_and(|mut command| {
        command.stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|status| status.success())
    });
    if works { lock } else { Vec::new() }
}

/// Why a program failed, from what it wrote to its standard error: apt's
/// first error, else the last line.
fn reason(errors: &str) -> String {
    let lines = || errors.lines().map(str::trim).filter(|line| !line.is_empty());
    lines()
        .filter_map(|line| line.strip_prefix("E: "))
        .next()
        .or_else(|| lines().next_back())
        .unwrap_or("the command failed")
        .to_string()
}

/// Replaces an existing source file only after its new contents are written.
fn replace_source(path: &std::path::Path, text: &str) -> Result<(), String> {
    use std::io::Write;

    let replace = || -> std::io::Result<()> {
        // Follow a sources symlink, keeping the link itself in place.
        let path = path.canonicalize()?;
        let permissions = std::fs::metadata(&path)?.permissions();
        let name = path.file_name().ok_or_else(|| std::io::Error::other("source has no filename"))?;
        let temporary = path.with_file_name(format!(".{}.tileception-{}", name.to_string_lossy(), std::process::id()));
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&temporary)?;
        let result = (|| {
            file.write_all(text.as_bytes())?;
            file.set_permissions(permissions)?;
            file.sync_all()?;
            std::fs::rename(&temporary, &path)
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&temporary);
        }
        result
    };
    replace().map_err(|error| format!("could not replace {}: {error}", path.display()))
}

/// Writes a new source file, never through a link that is already there.
fn create_source(path: &std::path::Path, text: &str) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .open(path)
        .and_then(|mut file| file.write_all(text.as_bytes()).and_then(|()| file.sync_all()))
        .map_err(|error| format!("could not write {}: {error}", path.display()))
}

/// Puts a source file back as it was: its text, or gone when it was new.
fn put_back(path: &std::path::Path, text: Option<&str>) -> Result<(), String> {
    match text {
        Some(text) if path.exists() => replace_source(path, text),
        Some(text) => create_source(path, text),
        None => match std::fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!("could not remove {}: {error}", path.display())),
        },
    }
}

/// Switches sources on, the last of a file first so that the others keep
/// their place in it. What each file was goes to `restore`.
fn switch_on(
    files: &Files,
    ids: &[String],
    restore: &mut Vec<(String, Option<String>)>,
    line: &mut dyn FnMut(&str),
) -> Result<(), String> {
    let release = release::system(files).archive;
    let codenames = switched_off::codenames(files);
    let mut chosen: Vec<(&str, usize, &str)> =
        ids.iter().filter_map(|reference| switched_off::parse_reference(reference)).collect();
    chosen.sort_by(|first, second| second.cmp(first));
    chosen.dedup();
    for (file, index, uri) in chosen {
        let text = files.read(file).ok_or_else(|| format!("could not read {file}"))?;
        let read = |path: &str| files.read(path);
        for edit in switched_off::switch_on(file, &text, index, uri, &release, &codenames, &read)? {
            let path = files.path(&edit.file);
            line(&format!("{} {}", if edit.text.is_some() { "Writing" } else { "Removing" }, edit.file));
            let before = files.read(&edit.file);
            match &edit.text {
                Some(text) if before.is_some() => replace_source(&path, text)?,
                Some(text) => create_source(&path, text)?,
                None => {
                    std::fs::remove_file(&path).map_err(|error| format!("could not remove {}: {error}", edit.file))?
                }
            }
            restore.push((edit.file, before));
        }
    }
    Ok(())
}

/// Runs a task's programs. This process must be root. Every line they print
/// goes to `line`, each command first as `$ command`; the error is why the
/// last program failed.
pub fn run(task: &Task, line: &mut dyn FnMut(&str)) -> Result<(), String> {
    let commands = task.commands()?;
    let files = Files::default();
    let write_automatic = |enable, line: &mut dyn FnMut(&str)| -> Result<(), String> {
        let existing = match std::fs::read_to_string(files.path(automatic::CONFIG)) {
            Ok(text) => Some(text),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(format!("could not read {}: {error}", automatic::CONFIG)),
        };
        let text = automatic::rewrite(existing.as_deref().unwrap_or_default(), enable);
        line(&format!("Writing {}", automatic::CONFIG));
        if existing.is_some() {
            replace_source(&files.path(automatic::CONFIG), &text)
        } else {
            std::fs::write(files.path(automatic::CONFIG), text)
                .map_err(|error| format!("could not write {}: {error}", automatic::CONFIG))
        }
    };
    if let Task::Track(track) = task {
        let path = files.path(release::TRACK_FILE);
        let text = std::fs::read_to_string(&path)
            .map_err(|error| format!("could not read {}: {error}", release::TRACK_FILE))?;
        line(&format!("{}: Prompt={}", release::TRACK_FILE, track.word()));
        return replace_source(&path, &release::set_track(&text, *track));
    }
    if let Task::Automatic(enable) = task {
        if automatic::Tool::here(&files) == automatic::Tool::Mint {
            let config = files.path(automatic::CONFIG);
            let previous = match std::fs::read_to_string(&config) {
                Ok(text) => Some(text),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => return Err(format!("could not read {}: {error}", automatic::CONFIG)),
            };
            let mut retirement_attempted = false;
            let result = mint::set(&crate::System, &files, *enable, line, |line| {
                retirement_attempted = true;
                write_automatic(false, line)?;
                let dump = crate::Runner::run(&crate::System, "apt-config", &["dump"])?;
                if automatic::parse(&dump, "", "").0 {
                    return Err("unattended-upgrades remains enabled by another APT configuration file".into());
                }
                Ok(())
            });
            if let Err(error) = &result
                && *enable
                && retirement_attempted
            {
                line(&format!("Restoring {}", automatic::CONFIG));
                let restored = match previous {
                    Some(text) if std::fs::read_to_string(&config).ok().as_ref() == Some(&text) => Ok(()),
                    Some(text) => replace_source(&config, &text),
                    None => match std::fs::remove_file(&config) {
                        Ok(()) => Ok(()),
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                        Err(error) => Err(format!("could not remove {}: {error}", automatic::CONFIG)),
                    },
                };
                if let Err(failure) = restored {
                    return Err(format!("{error}; restoring unattended-upgrades failed: {failure}"));
                }
            }
            return result;
        }
        return write_automatic(*enable, line);
    }
    // The sources as they were, to put back when the task fails: their
    // text, or none for a file the task made.
    let mut restore: Vec<(String, Option<String>)> = Vec::new();
    let result = (|| {
        if let Task::Sources(ids) = task {
            switch_on(&files, ids, &mut restore, line)?;
        }
        if let Task::Mirror(url) = task {
            let current = mirrors::current(&files).ok_or("no Ubuntu mirror was found in the package sources")?;
            for path in mirrors::FILES {
                let Some(text) = files.read(path) else { continue };
                let changed = mirrors::rewrite(&text, &current, url);
                if changed != text {
                    line(&format!("{path}: {current} \u{2192} {url}"));
                    replace_source(&files.path(path), &changed)?;
                    restore.push((path.to_string(), Some(text)));
                }
            }
        }
        // Read before the install, which marks what it names as installed by hand.
        let automatic = match task {
            Task::Install(names) | Task::InstallKeeping { names, .. } if !names.is_empty() => {
                let mut named = names.clone();
                if let Task::InstallKeeping { keep, .. } = task {
                    named.extend(keep.iter().filter_map(|pin| pin.split_once('=').map(|(name, _)| name.to_string())));
                }
                program(&["apt-mark".into(), "showmanual".into()])
                    .and_then(|mut command| command.output().ok())
                    .filter(|output| output.status.success())
                    .map(|output| apt::automatic(&named, &String::from_utf8_lossy(&output.stdout)))
                    .unwrap_or_default()
            }
            _ => Vec::new(),
        };
        let lock = if task.changes_packages() { inhibitor(task.title()) } else { Vec::new() };
        let mut result = Ok(());
        for arguments in &commands {
            line(&format!("$ {}", arguments.join(" ")));
            let locked: Vec<String> = lock.iter().chain(arguments).cloned().collect();
            let mut command = program(&locked).ok_or("nothing to run")?;
            let mut child = command
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|error| format!("could not start {}: {error}", arguments[0]))?;
            let errors = child.stderr.take().map(|mut stderr| {
                std::thread::spawn(move || {
                    let mut text = String::new();
                    let _ = stderr.read_to_string(&mut text);
                    text
                })
            });
            if let Some(stdout) = child.stdout.take() {
                // Read to the end whatever happens: closing the pipe would stop
                // apt halfway.
                for printed in BufReader::new(stdout).lines().map_while(Result::ok) {
                    line(&plain(&printed));
                }
            }
            let status = child.wait().map_err(|error| error.to_string())?;
            let errors = plain(&errors.and_then(|reader| reader.join().ok()).unwrap_or_default());
            for printed in errors.lines() {
                line(printed);
            }
            result = if status.success() { Ok(()) } else { Err(reason(&errors)) };
            match task {
                Task::Mirror(url) if result.is_ok() => {
                    if let Some(failed) = mirrors::fetch_failure(&errors, url) {
                        result = Err(failed);
                    }
                }
                // Another source that fails is not a reason to switch these
                // off again; one of these, or sources apt cannot read, is.
                Task::Sources(ids) if result.is_err() && !switched_off::failed(&errors, ids) => {
                    restore.clear();
                    line("W: the refresh failed for another reason; the sources stay switched on");
                }
                Task::InstallKeeping { keep, .. } if !keep.is_empty() => {
                    result = result.map_err(|error| {
                        format!(
                            "{error}. A skipped version may be needed by an update you chose: \
                             unskip it or untick that update."
                        )
                    });
                }
                _ => {}
            }
            // Continue a repair even if dpkg fails, as resolving dependencies may
            // fix it. For Add, packages may already be known when the lists cannot
            // be read; the final install step decides.
            if result.is_err() && !matches!(task, Task::Repair | Task::Add(_)) {
                break;
            }
        }
        if result.is_ok() && !automatic.is_empty() {
            let mut arguments = vec!["apt-mark".to_string(), "auto".to_string()];
            arguments.extend(automatic);
            let marked = program(&arguments).is_some_and(|mut command| {
                command.stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|status| status.success())
            });
            if !marked {
                line("W: could not mark the installed updates as automatic again");
            }
        }
        result
    })();
    if let Err(error) = &result {
        let mut failures = Vec::new();
        for (path, text) in restore.into_iter().rev() {
            line(&format!("Restoring {path}"));
            if let Err(error) = put_back(&files.path(&path), text.as_deref()) {
                line(&format!("W: could not restore {path}: {error}"));
                failures.push(error);
            }
        }
        if !failures.is_empty() {
            return Err(format!("{error}; rollback failed: {}", failures.join("; ")));
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| (*arg).to_string()).collect()
    }

    #[test]
    fn tasks_survive_the_trip_to_the_helper() {
        let tasks = [
            Task::Refresh,
            Task::Install(Vec::new()),
            Task::Install(strings(&["curl", "libssl3t64"])),
            Task::Add(strings(&["tileception-home"])),
            Task::Remove(strings(&["linux-image-6.8.0-85-generic"])),
            Task::Autoremove,
            Task::Repair,
            Task::Kernels {
                install: strings(&["linux-image-6.14.0-36-generic"]),
                remove: strings(&["linux-image-6.8.0-85-generic", "linux-headers-6.8.0-85"]),
                purge: true,
            },
            Task::Kernels { install: Vec::new(), remove: strings(&["linux-image-6.8.0-85-generic"]), purge: false },
            Task::Flatpak { refs: strings(&["org.mozilla.firefox//stable"]), user: true },
            Task::Flatpak { refs: strings(&["org.gnome.Platform//47"]), user: false },
            Task::Snap(strings(&["firefox", "core22"])),
            Task::Uvenv(strings(&["ruff", "uvenv"])),
            Task::Firmware(strings(&["362301da643102b9f38477387e2193e57abaa590"])),
            Task::Hold { names: strings(&["docker-ce"]), hold: true },
            Task::Hold { names: strings(&["docker-ce"]), hold: false },
            Task::Automatic(true),
            Task::Automatic(false),
            Task::Mirror("https://mirror.example.org/ubuntu".into()),
            Task::Sources(strings(&[
                "/etc/apt/sources.list.d/docker.sources#0#https://download.docker.com/linux/ubuntu",
                "/etc/apt/sources.list#1#https://example.org/apt",
            ])),
            Task::Track(release::Track::Lts),
            Task::Track(release::Track::Normal),
        ];
        for task in tasks {
            assert_eq!(Task::from_args(&task.to_args()), Ok(task));
        }
    }

    #[test]
    fn the_policy_tells_refreshing_from_changing() {
        assert_eq!(Task::Refresh.to_args(), ["refresh"]);
        for task in [Task::Install(Vec::new()), Task::Autoremove, Task::Repair, Task::Remove(strings(&["curl"]))] {
            assert_eq!(task.to_args()[0], "change");
        }
    }

    #[test]
    fn the_helper_takes_nothing_else() {
        for args in [
            &[][..],
            &["refresh", "now"],
            &["update"],
            &["change"],
            &["change", "install", "--allow-unauthenticated"],
            &["change", "install", "curl; reboot"],
            &["change", "add"],
            &["change", "add", "--allow-unauthenticated"],
            &["change", "add", "./evil.deb"],
            &["change", "remove"],
            &["change", "remove", "-o", "APT::Update::Pre-Invoke::=id"],
            &["change", "autoremove", "curl"],
            &["change", "kernels", "purge"],
            &["change", "kernels", "maybe", "+linux-image-6.14.0-36-generic"],
            &["change", "kernels", "keep", "linux-image-6.14.0-36-generic"],
            &["change", "kernels", "keep", "+-o"],
            &["apt-get", "install", "curl"],
            &["change", "flatpak", "system"],
            &["change", "flatpak", "both", "org.x"],
            &["change", "flatpak", "user", "--installation=x"],
            &["change", "snap"],
            &["change", "snap", "--classic"],
            &["change", "firmware", "--force"],
            &["change", "hold", "-o"],
            &["change", "automatic", "maybe"],
            &["change", "mirror", "file:///etc"],
            &["change", "mirror", "http://a", "http://b"],
            &["change", "sources"],
            &["change", "track", "never"],
            &["change", "track"],
            &["change", "sources", "/etc/shadow#0"],
            &["change", "sources", "/etc/apt/sources.list.d/../../shadow.sources#0"],
        ] {
            assert!(Task::from_args(&strings(args)).is_err(), "{args:?} was taken");
        }
    }

    #[test]
    fn a_repair_finishes_dpkg_before_apt() {
        let commands = Task::Repair.commands().unwrap_or_default();
        assert_eq!(commands.len(), 2);
        assert_eq!(commands[0][0], "dpkg");
        assert_eq!(commands[1].last().map(String::as_str), Some("install"));
        assert!(commands[1].contains(&"--fix-broken".to_string()));
        assert!(Task::Repair.changes_packages() && Task::Autoremove.changes_packages());
        assert!(!Task::Refresh.changes_packages());
    }

    #[test]
    fn only_system_changes_need_root() {
        assert!(!Task::Flatpak { refs: strings(&["org.x"]), user: true }.needs_root());
        assert!(Task::Flatpak { refs: strings(&["org.x"]), user: false }.needs_root());
        assert!(Task::Snap(strings(&["firefox"])).needs_root());
        assert!(!Task::Uvenv(strings(&["ruff"])).needs_root());
        let firmware = Task::Firmware(strings(&[
            "362301da643102b9f38477387e2193e57abaa590",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        ]));
        assert_eq!(firmware.commands().map(|commands| commands.len()), Ok(2));
        assert!(Task::TITLES.contains(&Task::Mirror(String::new()).title()));
        assert!(Task::TITLES.contains(&Task::Sources(Vec::new()).title()));
        assert!(Task::TITLES.contains(&Task::Track(release::Track::Lts).title()));
    }

    #[test]
    fn colours_are_left_out_of_the_log() {
        assert_eq!(plain("\u{1b}[32mcowsay\u{1b}[39m is at \u{1b}[1;36m6.1\u{1b}[0m!"), "cowsay is at 6.1!");
        assert_eq!(plain("no colour"), "no colour");
    }

    #[test]
    fn uvenv_updates_itself_last() {
        let commands = Task::Uvenv(strings(&["uvenv", "ruff", "b2"])).commands().expect("valid names");
        let words: Vec<Vec<&str>> =
            commands.iter().map(|command| command[1..].iter().map(String::as_str).collect()).collect();
        assert_eq!(words, [vec!["upgrade", "ruff", "b2"], vec!["self", "update"]]);
        assert!(commands.iter().all(|command| command[0].ends_with("uvenv")));
        assert_eq!(Task::Uvenv(strings(&["uvenv"])).commands().map(|commands| commands.len()), Ok(1));
        assert!(Task::Uvenv(strings(&["--force"])).commands().is_err());
        assert!(Task::TITLES.contains(&Task::Uvenv(Vec::new()).title()));
    }

    #[test]
    fn failures_are_told_in_apts_words() {
        assert_eq!(reason("W: something\nE: Unable to lock\nE: second\n"), "Unable to lock");
        assert_eq!(reason("dpkg: error\n  \n"), "dpkg: error");
        assert_eq!(reason(""), "the command failed");
    }
}
