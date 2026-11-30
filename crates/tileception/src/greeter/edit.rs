//! `tileception greeter`: reads and changes the login screen's settings in
//! `/etc/tileception/greeter.toml`, keeping the file's comments, as
//! `tileception config` does for a session's settings.
//!
//! The file belongs to root. Run by anyone else, `set` works out the new file
//! and checks it, then hands it to `pkexec tileception greeter write`, so an
//! administrator authenticates first (Tileception asks, as the session's
//! polkit agent). That privileged part takes the file on standard input,
//! checks it again the way the greeter reads it, and writes only that file.

use std::{
    io::{Read, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::Path,
    process::{Command, Stdio},
};

use toml_edit::{DocumentMut, Item, Value};

use super::GreeterFile;
use crate::config_edit::{show, table, typed};

/// The commented defaults, which also tell the type of a setting.
const DEFAULTS: &str = include_str!("../../../../resources/greeter.toml");
/// The file the privileged `write` changes.
const SYSTEM_FILE: &str = "/etc/tileception/greeter.toml";
/// The largest file `write` takes.
const MAX_BYTES: u64 = 1 << 20;

/// What `tileception greeter --help` prints.
pub const HELP: &str = "\
Usage: tileception greeter <command>

Reads or changes one of the login screen's settings in
/etc/tileception/greeter.toml, keeping comments and the rest of the file. A
change that would make the file invalid is refused. The file belongs to root,
so a change asks for an administrator's password first. The login screen reads
its settings when it starts.

Commands:
  show                        print the file, or the commented defaults when
                              there is none
  get <key>                   print the value in effect: the file's, else the
                              default
  set <key> <value>           set a value, checked as the greeter reads it
  path                        print the file's path

Keys are a name at the top of the file, such as users_as, or section.name,
such as per_user.wallpaper_fallback.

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
            // As root, or a file of one's own (as in tests), it is written
            // here. pkexec starts the privileged part with a clean
            // environment, so it only ever writes the system's file.
            let read = fingerprint(exists.then_some(before.as_str()));
            if is_root() || path != Path::new(SYSTEM_FILE) {
                commit(&path, &read, &after)
            } else {
                write_as_admin(&read, &after)
            }
        }
        [cmd, read] if cmd == "write" => {
            if !is_root() {
                return Err("write takes the file from `greeter set` as root; use `greeter set`".into());
            }
            let mut after = String::new();
            std::io::stdin()
                .lock()
                .take(MAX_BYTES + 1)
                .read_to_string(&mut after)
                .map_err(|error| format!("standard input: {error}"))?;
            if after.len() as u64 > MAX_BYTES {
                return Err("not changed: the file is too large".into());
            }
            check(&after)?;
            commit(Path::new(SYSTEM_FILE), read, &after)
        }
        _ => Err(format!("unknown arguments {args:?}; see tileception greeter --help")),
    }
}

/// Tells one version of the file from another (FNV-1a), or that there was
/// none, for `write` to check that nothing changed it meanwhile.
fn fingerprint(text: Option<&str>) -> String {
    let Some(text) = text else { return "none".into() };
    let hash = text
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3));
    format!("{hash:016x}")
}

/// The file's text, else the commented defaults; and whether the file exists.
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

/// Refuses a file the greeter would not take: it would fall back to its
/// defaults, which is not what anyone asked for.
fn check(text: &str) -> Result<(), String> {
    GreeterFile::parse(text).map(|_| ()).map_err(|error| format!("not changed, the result would be invalid: {error}"))
}

/// A key's section (`None` at the top of the file) and name.
fn split(key: &str) -> Result<(Option<&str>, &str), String> {
    let valid = |part: &str| !part.is_empty() && !part.contains('.');
    match key.split_once('.') {
        None if valid(key) => Ok((None, key)),
        Some((section, name)) if valid(section) && valid(name) => Ok((Some(section), name)),
        _ => Err(format!("{key:?} is not a key, such as users_as or per_user.wallpaper_fallback")),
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
        .ok_or_else(|| format!("{key} is not set; the greeter's default applies (see tileception greeter show)"))
}

/// Sets one value, keeping the comments around it.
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
                return Err(format!("[{name}] is a section; give one of its keys, such as {name}.<key>"));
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

/// Writes `after` if the file is still the `read` one. Two changes at once
/// would each replace the whole file, the second undoing the first, so the
/// check and the write hold a lock on the file's folder between them.
fn commit(path: &Path, read: &str, after: &str) -> Result<(), String> {
    let dir = path.parent().filter(|dir| !dir.as_os_str().is_empty()).unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir).map_err(|error| format!("{}: {error}", dir.display()))?;
    let folder = std::fs::File::open(dir).map_err(|error| format!("{}: {error}", dir.display()))?;
    lock(&folder).map_err(|error| format!("{}: {error}", dir.display()))?;
    let (now, exists) = text(path)?;
    if fingerprint(exists.then_some(now.as_str())) != read {
        return Err("not changed: the file changed meanwhile; run the command again".into());
    }
    // The lock goes with `folder` when it closes.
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

/// Writes through a temporary file beside it, so the greeter never reads
/// half a file, readable by everyone as the greeter's user must.
fn write(path: &Path, text: &str) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|error| format!("{}: {error}", dir.display()))?;
    }
    // A name of its own, so two writes at once never share one file.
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

/// Where the greeter's own tileception is installed: the package's, then
/// install-greeter.sh's. Their polkit policies name these paths.
const GREETER_BINARIES: [&str; 2] = ["/usr/bin/tileception", "/usr/local/bin/tileception"];

/// Has `pkexec` run `greeter write` with `text`, after an administrator
/// authenticated, if the file is still the `read` one. It runs the greeter's
/// own tileception, which checks the file as the login screen will read it,
/// matches the polkit policy that gives the prompt its message, and is not
/// a copy in someone's home folder. Without one, this program writes.
fn write_as_admin(read: &str, text: &str) -> Result<(), String> {
    let exe = match GREETER_BINARIES.iter().map(Path::new).find(|path| path.is_file()) {
        Some(path) => path.to_path_buf(),
        None => std::env::current_exe().map_err(|error| format!("cannot find this program: {error}"))?,
    };
    let mut child =
        Command::new("pkexec").arg(&exe).args(["greeter", "write", read]).stdin(Stdio::piped()).spawn().map_err(
            |error| {
                if error.kind() == std::io::ErrorKind::NotFound {
                    "not changed: pkexec is not installed; run this with sudo instead".to_string()
                } else {
                    format!("not changed: cannot run pkexec: {error}")
                }
            },
        )?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(text.as_bytes()).map_err(|error| format!("not changed: pkexec: {error}"))?;
    }
    let status = child.wait().map_err(|error| format!("not changed: pkexec: {error}"))?;
    match status.code() {
        Some(0) => Ok(()),
        // pkexec's own: not authorized, or the dialog was dismissed.
        Some(126 | 127) => Err("not changed: an administrator's password is needed".into()),
        _ => Err(format!("not changed: the privileged write failed ({status})")),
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
