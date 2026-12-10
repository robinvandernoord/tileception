//! CLI for reading and updating `/etc/tileception/greeter.toml` while preserving
//! comments and formatting (analogous to `tileception config`).
//!
//! Because the system file is owned by root, unprivileged `set` invocations validate
//! the edited file locally and pass it via stdin to `pkexec tileception greeter write`,
//! which re-validates and writes `/etc/tileception/greeter.toml` atomically.

use std::{
    io::{Read, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::Path,
    process::{Command, Stdio},
};

use toml_edit::{DocumentMut, Item, Value};

use super::GreeterFile;
use crate::config_edit::{show, table, typed};

/// Commented default config, also used to infer setting types.
const DEFAULTS: &str = include_str!("../../../../resources/greeter.toml");
/// Target file written by the privileged `write` subcommand.
const SYSTEM_FILE: &str = "/etc/tileception/greeter.toml";
/// Maximum input size accepted by `write`.
const MAX_BYTES: u64 = 1 << 20;

/// Help text printed by `tileception greeter --help`.
pub const HELP: &str = "\
Usage: tileception greeter <command>

Reads or edits login screen settings in /etc/tileception/greeter.toml while
preserving comments and formatting. Invalid changes are rejected. Because the
file is owned by root, modifying it prompts for administrator authentication.
Changes take effect the next time the login screen starts.

Commands:
  show                        print the file, or the default config if missing
  get <key>                   print the effective value (from file or default)
  set <key> <value>           validate and update a setting
  path                        print the config file path

Keys are top-level names (such as users_as) or section.name (such as
per_user.wallpaper_fallback).

Examples:
  tileception greeter get users_as
  tileception greeter set users_as tiles
  tileception greeter set per_user.wallpaper_fallback rain
  tileception greeter set panels.columns '[[\"login\"], [\"clock\", \"session\"]]'
";

pub fn run(args: &[String]) -> Result<(), String> {
    let path = GreeterFile::path();
    match args {
        [] => {
            print!("{HELP}");
            Ok(())
        }
        [help] if matches!(help.as_str(), "-h" | "--help" | "help") => {
            print!("{HELP}");
            Ok(())
        }
        [cmd] if cmd == "path" => {
            println!("{}", path.display());
            Ok(())
        }
        [cmd] if cmd == "show" => {
            print!("{}", text(&path)?.0);
            Ok(())
        }
        [cmd, key] if cmd == "get" => {
            println!("{}", get(&parse(&text(&path)?.0)?, key)?);
            Ok(())
        }
        [cmd, key, value] if cmd == "set" => {
            let (before, exists) = text(&path)?;
            let mut doc = parse(&before)?;
            set(&mut doc, key, value)?;
            let after = doc.to_string();
            check(&after)?;
            if after == before && exists {
                return Ok(());
            }
            // Write directly when already root or targeting a non-system path (e.g. tests).
            // pkexec runs with a sanitized environment and only ever writes SYSTEM_FILE.
            let read = fingerprint(exists.then_some(before.as_str()));
            if is_root() || path != Path::new(SYSTEM_FILE) {
                commit(&path, &read, &after)
            } else {
                write_as_admin(&read, &after)
            }
        }
        [cmd, read] if cmd == "write" => {
            if !is_root() {
                return Err("`greeter write` is an internal root helper; use `tileception greeter set` instead".into());
            }
            let mut after = String::new();
            std::io::stdin()
                .lock()
                .take(MAX_BYTES + 1)
                .read_to_string(&mut after)
                .map_err(|error| format!("standard input: {error}"))?;
            if after.len() as u64 > MAX_BYTES {
                return Err("not saved: input exceeds maximum file size".into());
            }
            check(&after)?;
            commit(Path::new(SYSTEM_FILE), read, &after)
        }
        _ => Err(format!("unknown arguments {args:?}; see tileception greeter --help")),
    }
}

/// FNV-1a fingerprint of file contents (or `"none"` if missing) used for optimistic concurrency checks.
fn fingerprint(text: Option<&str>) -> String {
    let Some(text) = text else { return "none".into() };
    let hash = text
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3));
    format!("{hash:016x}")
}

/// Reads `path` (falling back to [`DEFAULTS`] if missing) and returns `(contents, existed)`.
fn text(path: &Path) -> Result<(String, bool), String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok((text, true)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok((DEFAULTS.to_string(), false)),
        Err(error) => Err(format!("{}: {error}", path.display())),
    }
}

fn parse(text: &str) -> Result<DocumentMut, String> {
    text.parse().map_err(|error| format!("{}: {error}", GreeterFile::path().display()))
}

/// Validates `text` with [`GreeterFile::parse`] so invalid edits cannot force a fallback to defaults.
fn check(text: &str) -> Result<(), String> {
    GreeterFile::parse(text).map(|_| ()).map_err(|error| format!("not saved: invalid config: {error}"))
}

/// Splits `key` into `(section, name)`, with `section == None` for top-level keys.
fn split(key: &str) -> Result<(Option<&str>, &str), String> {
    let valid = |part: &str| !part.is_empty() && !part.contains('.');
    match key.split_once('.') {
        None if valid(key) => Ok((None, key)),
        Some((section, name)) if valid(section) && valid(name) => Ok((Some(section), name)),
        _ => Err(format!("invalid key {key:?} (expected a name like users_as or per_user.wallpaper_fallback)")),
    }
}

fn lookup<'doc>(doc: &'doc DocumentMut, section: Option<&str>, name: &str) -> Option<&'doc Value> {
    match section {
        Some(section) => doc.get(section)?.get(name)?.as_value(),
        None => doc.get(name)?.as_value(),
    }
}

fn get(doc: &DocumentMut, key: &str) -> Result<String, String> {
    let (section, name) = split(key)?;
    let defaults = parse(DEFAULTS)?;
    lookup(doc, section, name)
        .or_else(|| lookup(&defaults, section, name))
        .map(show)
        .ok_or_else(|| format!("{key} is not set (default applies; see `tileception greeter show`)"))
}

/// Updates a single key while preserving surrounding comments and formatting.
fn set(doc: &mut DocumentMut, key: &str, text: &str) -> Result<(), String> {
    let (section, name) = split(key)?;
    let defaults = parse(DEFAULTS)?;
    let current = lookup(doc, section, name).cloned();
    let mut value = typed(current.as_ref().or_else(|| lookup(&defaults, section, name)), text, key)?;
    if let Some(old) = &current {
        *value.decor_mut() = old.decor().clone();
    }
    match section {
        Some(section) => table(doc, section)?[name] = Item::Value(value),
        None => {
            if doc.get(name).is_some_and(|item| !item.is_value()) {
                return Err(format!("[{name}] is a section; specify a key such as {name}.<key>"));
            }
            doc[name] = Item::Value(value);
        }
    }
    Ok(())
}

#[allow(unsafe_code, reason = "the effective user id comes from libc's geteuid")]
fn is_root() -> bool {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() == 0 }
}

/// Atomically writes `after` if the file still matches `read`, holding an exclusive
/// directory lock across the check and write to prevent concurrent overwrites.
fn commit(path: &Path, read: &str, after: &str) -> Result<(), String> {
    let dir = path.parent().filter(|dir| !dir.as_os_str().is_empty()).unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir).map_err(|error| format!("{}: {error}", dir.display()))?;
    let folder = std::fs::File::open(dir).map_err(|error| format!("{}: {error}", dir.display()))?;
    lock(&folder).map_err(|error| format!("{}: {error}", dir.display()))?;
    let (now, exists) = text(path)?;
    if fingerprint(exists.then_some(now.as_str())) != read {
        return Err("not saved: file was modified concurrently; please retry".into());
    }
    // Lock is released when `folder` is dropped.
    write(path, after)
}

#[allow(unsafe_code, reason = "flock has no safe wrapper in std")]
fn lock(file: &std::fs::File) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    // SAFETY: the descriptor belongs to `file`, which outlives the call.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// Writes `text` to a world-readable temp file in the same directory and renames it into place.
fn write(path: &Path, text: &str) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|error| format!("{}: {error}", dir.display()))?;
    }
    // Include the PID so concurrent writes do not collide on the temp filename.
    let tmp = path.with_extension(format!("toml.{}.new", std::process::id()));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .open(&tmp)
        .map_err(|error| format!("{}: {error}", tmp.display()))?;
    file.set_permissions(std::fs::Permissions::from_mode(0o644))
        .and_then(|()| file.write_all(text.as_bytes()))
        .and_then(|()| file.sync_all())
        .map_err(|error| {
            let _ = std::fs::remove_file(&tmp);
            format!("{}: {error}", tmp.display())
        })?;
    std::fs::rename(&tmp, path).map_err(|error| {
        let _ = std::fs::remove_file(&tmp);
        format!("{}: {error}", path.display())
    })
}

/// System install paths referenced by the polkit policy (package and `install-greeter.sh`).
const GREETER_BINARIES: [&str; 2] = ["/usr/bin/tileception", "/usr/local/bin/tileception"];

/// Invokes `pkexec <tileception> greeter write <read>` with `text` on stdin.
/// Prefers the system-installed binary so it matches the installed polkit policy.
fn write_as_admin(read: &str, text: &str) -> Result<(), String> {
    let exe = match GREETER_BINARIES.iter().map(Path::new).find(|path| path.is_file()) {
        Some(path) => path.to_path_buf(),
        None => std::env::current_exe().map_err(|error| format!("could not locate the tileception binary: {error}"))?,
    };
    let mut child =
        Command::new("pkexec").arg(&exe).args(["greeter", "write", read]).stdin(Stdio::piped()).spawn().map_err(
            |error| {
                if error.kind() == std::io::ErrorKind::NotFound {
                    "not saved: pkexec is not installed; run with sudo instead".to_string()
                } else {
                    format!("not saved: failed to start pkexec: {error}")
                }
            },
        )?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(text.as_bytes()).map_err(|error| format!("not saved: pkexec failed: {error}"))?;
    }
    let status = child.wait().map_err(|error| format!("not saved: pkexec failed: {error}"))?;
    match status.code() {
        Some(0) => Ok(()),
        // pkexec exits 126 (dismissed) or 127 (not authorized).
        Some(126 | 127) => Err("not saved: administrator authentication required".into()),
        _ => Err(format!("not saved: privileged write failed ({status})")),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test setup and assertions should fail immediately on unexpected errors")]
mod tests {
    use super::*;

    fn edited(text: &str, key: &str, value: &str) -> Result<String, String> {
        let mut doc = parse(text)?;
        set(&mut doc, key, value)?;
        let after = doc.to_string();
        check(&after)?;
        Ok(after)
    }

    #[test]
    fn sets_keys_at_the_top_and_in_sections_keeping_comments() {
        let after = edited(DEFAULTS, "per_user.wallpaper_fallback", "rain").unwrap();
        assert!(after.contains("wallpaper_fallback = \"rain\""));
        assert!(after.contains("# generated (from the accent), system"));
        let after = edited(&after, "users_as", "tiles").unwrap();
        assert!(after.contains("users_as = \"tiles\""));
        assert!(matches!(GreeterFile::parse(&after).unwrap().users_as, super::super::settings::UsersAs::Tiles));
        let after = edited(&after, "reduce_motion", "true").unwrap();
        assert!(GreeterFile::parse(&after).unwrap().reduce_motion);
        // Only what was asked changed.
        assert_eq!(after.lines().count(), DEFAULTS.lines().count());
    }

    #[test]
    fn refuses_what_the_greeter_would_not_take() {
        assert!(edited(DEFAULTS, "per_user.wallpaper_fallback", "snow").is_err());
        assert!(edited(DEFAULTS, "reduce_motion", "maybe").is_err());
        assert!(edited(DEFAULTS, "no_such_key", "1").is_err());
        assert!(edited(DEFAULTS, "panels.columns", "[[\"clock\"]]").is_err());
        assert!(edited(DEFAULTS, "panels", "1").is_err());
        assert!(split("a.b.c").is_err());
        assert!(split("").is_err());
    }

    #[test]
    fn fingerprints_tell_versions_apart() {
        assert_eq!(fingerprint(None), "none");
        assert_eq!(fingerprint(Some(DEFAULTS)), fingerprint(Some(DEFAULTS)));
        assert_ne!(fingerprint(Some("a = 1\n")), fingerprint(Some("a = 2\n")));
        assert_ne!(fingerprint(Some("")), fingerprint(None));
    }

    #[test]
    fn gets_the_value_in_effect() {
        let doc = parse("users_as = \"tiles\"\n").unwrap();
        assert_eq!(get(&doc, "users_as").unwrap(), "tiles");
        assert_eq!(get(&doc, "per_user.wallpaper_fallback").unwrap(), "generated");
        assert!(get(&doc, "motd.file").is_err());
    }
}
