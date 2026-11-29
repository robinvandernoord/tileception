use crate::{App, AppAction};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

pub(crate) fn groups(text: &str) -> HashMap<String, HashMap<String, String>> {
    let mut result = HashMap::new();
    let mut group = String::new();
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('#') || line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            group = line[1..line.len() - 1].to_owned();
        } else if let Some((key, value)) = line.split_once('=') {
            result
                .entry(group.clone())
                .or_insert_with(HashMap::new)
                .insert(key.trim().to_owned(), value.trim().to_owned());
        }
    }
    result
}

pub(crate) fn unescape(value: &str) -> String {
    let mut output = String::new();
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            output.push(c);
            continue;
        }
        match chars.next() {
            Some('s') => output.push(' '),
            Some('n') => output.push('\n'),
            Some('t') => output.push('\t'),
            Some('r') => output.push('\r'),
            Some('\\') => output.push('\\'),
            Some(c) => {
                output.push('\\');
                output.push(c);
            }
            None => output.push('\\'),
        }
    }
    output
}

fn list(value: &str) -> Vec<String> {
    let mut values = Vec::new();
    let mut current = String::new();
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        match c {
            ';' => {
                if !current.is_empty() {
                    values.push(unescape(&current));
                }
                current.clear();
            }
            '\\' => match chars.next() {
                Some(';') => current.push(';'),
                Some(c) => {
                    current.push('\\');
                    current.push(c);
                }
                None => current.push('\\'),
            },
            c => current.push(c),
        }
    }
    if !current.is_empty() {
        values.push(unescape(&current));
    }
    values
}

fn locale_keys(locale: &str) -> Vec<String> {
    let (base, modifier) = locale.split_once('@').map_or((locale, None), |(base, modifier)| (base, Some(modifier)));
    let base = base.split('.').next().unwrap_or(base);
    if base == "C" || base == "POSIX" {
        return Vec::new();
    }
    let language = base.split('_').next().unwrap_or(base);
    let mut keys = Vec::new();
    if let Some(modifier) = modifier {
        keys.push(format!("{base}@{modifier}"));
    }
    keys.push(base.to_owned());
    if language != base {
        if let Some(modifier) = modifier {
            keys.push(format!("{language}@{modifier}"));
        }
        keys.push(language.to_owned());
    }
    keys
}

pub(crate) fn parse(text: &str, id: &str, desktop: &str, locale: &str, path: &[PathBuf]) -> Option<App> {
    let groups = groups(text);
    parse_groups(&groups, id, desktop, locale, path)
}

pub(crate) fn parse_groups(
    groups: &HashMap<String, HashMap<String, String>>,
    id: &str,
    desktop: &str,
    locale: &str,
    path: &[PathBuf],
) -> Option<App> {
    let values = groups.get("Desktop Entry")?;
    let boolean = |key: &str| values.get(key).is_some_and(|value| value == "true");
    let hidden = boolean("Hidden");
    if values.get("Type").map(String::as_str) != Some("Application") && !hidden {
        return None;
    }
    // An empty TryExec names nothing to look for, as GLib reads it.
    if let Some(executable) = values.get("TryExec").filter(|executable| !executable.is_empty()) {
        let executable = unescape(executable);
        let executable = Path::new(&executable);
        let found = if executable.is_absolute() {
            executable_file(executable)
        } else if executable.components().count() == 1 {
            path.iter().any(|dir| executable_file(&dir.join(executable)))
        } else {
            false
        };
        if !found {
            return None;
        }
    }
    let locales = locale_keys(locale);
    let localized = |key: &str| {
        locales.iter().find_map(|locale| values.get(&format!("{key}[{locale}]"))).or_else(|| values.get(key)).cloned()
    };
    let string = |key: &str| values.get(key).map(|value| unescape(value));
    let desktops = desktop.split(':').collect::<Vec<_>>();
    let includes =
        values.get("OnlyShowIn").is_none_or(|value| list(value).iter().any(|name| desktops.contains(&name.as_str())));
    let excludes =
        values.get("NotShowIn").is_some_and(|value| list(value).iter().any(|name| desktops.contains(&name.as_str())));
    let name = localized("Name").map(|value| unescape(&value));
    let exec = values.get("Exec").and_then(|value| exec_line(&unescape(value)));
    if !hidden && (name.as_ref().is_none_or(String::is_empty) || exec.is_none()) {
        return None;
    }
    let (args, extra_args_at) = exec.unwrap_or_default();
    Some(App {
        id: id.to_owned(),
        name: name.unwrap_or_else(|| id.to_owned()),
        generic_name: localized("GenericName").map(|value| unescape(&value)),
        comment: localized("Comment").map(|value| unescape(&value)),
        keywords: localized("Keywords").map(|value| list(&value)).unwrap_or_default(),
        icon: string("Icon"),
        exec: args.iter().map(|arg| shell_quote(arg)).collect::<Vec<_>>().join(" "),
        args,
        extra_args_at,
        terminal: boolean("Terminal"),
        categories: values.get("Categories").map(|value| list(value)).unwrap_or_default(),
        wm_class: string("StartupWMClass"),
        hidden: hidden || boolean("NoDisplay") || !includes || excludes,
        actions: values.get("Actions").map(|value| actions(groups, value, &locales)).unwrap_or_default(),
        terminal_args: crate::TerminalArgs {
            exec: string("X-TerminalArgExec").filter(|value| !value.is_empty()),
            dir: string("X-TerminalArgDir").filter(|value| !value.is_empty()),
        },
        mime_types: values.get("MimeType").map(|value| list(value)).unwrap_or_default(),
        source: PathBuf::new(),
    })
}

/// The `[Desktop Action id]` groups named in `Actions=`; those without a
/// name or a usable Exec line are left out.
fn actions(groups: &HashMap<String, HashMap<String, String>>, ids: &str, locales: &[String]) -> Vec<AppAction> {
    list(ids)
        .into_iter()
        .filter_map(|id| {
            let values = groups.get(&format!("Desktop Action {id}"))?;
            let name = locales
                .iter()
                .find_map(|locale| values.get(&format!("Name[{locale}]")))
                .or_else(|| values.get("Name"))
                .map(|value| unescape(value))
                .filter(|name| !name.is_empty())?;
            let (args, _) = exec_line(&unescape(values.get("Exec")?))?;
            let exec = args.iter().map(|arg| shell_quote(arg)).collect::<Vec<_>>().join(" ");
            Some(AppAction { id, name, icon: values.get("Icon").map(|value| unescape(value)), exec })
        })
        .collect()
}

fn executable_file(path: &Path) -> bool {
    let Ok(metadata) = fs::metadata(path) else { return false };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// The arguments with field codes removed, and where extra arguments go: at the
/// first file or URL code, ahead of a Flatpak `@@u`/`@@` forwarding marker, or
/// at the end.
fn exec_line(value: &str) -> Option<(Vec<String>, usize)> {
    exec_line_with_context(value, None)
}

/// Autostart entries have no files to open, but may refer to their own name,
/// icon and desktop file. Launcher callers keep their existing field handling.
pub(crate) fn exec_line_with_context(
    value: &str,
    context: Option<(&str, &Path, Option<&str>)>,
) -> Option<(Vec<String>, usize)> {
    let args = arguments(value)?;
    let mut cleaned: Vec<String> = Vec::new();
    let mut extra_at = None;
    for arg in args {
        if arg == "%i" {
            if let Some((_, _, Some(icon))) = context {
                cleaned.extend(["--icon".to_owned(), icon.to_owned()]);
                continue;
            }
        }
        let mut output = String::new();
        let mut chars = arg.chars();
        let mut removed = false;
        let mut files = false;
        while let Some(c) = chars.next() {
            if c != '%' {
                output.push(c);
                continue;
            }
            match chars.next()? {
                '%' => output.push('%'),
                'c' if context.is_some() => output.push_str(context?.0),
                'k' if context.is_some() => output.push_str(&context?.1.to_string_lossy()),
                'f' | 'F' | 'u' | 'U' => (removed, files) = (true, true),
                'i' | 'c' | 'k' | 'd' | 'D' | 'n' | 'N' | 'v' | 'm' => removed = true,
                _ => return None,
            }
        }
        if files && extra_at.is_none() {
            let at = cleaned.len();
            let marker = at > 0 && matches!(cleaned[at - 1].as_str(), "@@" | "@@u");
            // A code inside a shell's command, as in `sh -c 'steam %U'`:
            // the files go after the command, never in front of it, where
            // the shell would run one as its command.
            let command = !output.is_empty() && shell_command_follows(&cleaned);
            extra_at = Some(if command {
                at + 1
            } else if marker {
                at - 1
            } else {
                at
            });
        }
        if !output.is_empty() || !removed {
            cleaned.push(output);
        }
    }
    if cleaned.is_empty() {
        None
    } else {
        let at = extra_at.unwrap_or(cleaned.len());
        Some((cleaned, at))
    }
}

/// Whether the next argument after `args` is a shell's command: they end
/// with an option such as `-c` or `-lc`, after a shell.
fn shell_command_follows(args: &[String]) -> bool {
    let Some((option, before)) = args.split_last() else { return false };
    let command = option.starts_with('-') && !option.starts_with("--") && option.contains('c');
    command
        && before.iter().any(|arg| {
            Path::new(arg).file_name().and_then(|name| name.to_str()).is_some_and(|name| SHELLS.contains(&name))
        })
}

/// An Exec line's arguments. The specification quotes with double quotes
/// only, but single quotes are taken as a shell takes them, as GLib does:
/// entries such as Valve's Steam (`sh -c 'VAR=1 steam %U'`) rely on it.
fn arguments(value: &str) -> Option<Vec<String>> {
    let mut result = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut started = false;
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        match c {
            '\'' if !quoted => {
                started = true;
                loop {
                    match chars.next()? {
                        '\'' => break,
                        c => current.push(c),
                    }
                }
            }
            '"' => {
                quoted = !quoted;
                started = true;
            }
            '\\' => {
                let next = chars.next()?;
                if quoted && !matches!(next, '"' | '`' | '$' | '\\') {
                    current.push('\\');
                }
                current.push(next);
                started = true;
            }
            c if c.is_whitespace() && !quoted => {
                if started {
                    result.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            c => {
                current.push(c);
                started = true;
            }
        }
    }
    if quoted {
        return None;
    }
    if started {
        result.push(current);
    }
    Some(result)
}

pub(crate) fn shell_quote(value: &str) -> String {
    if !value.is_empty() && value.chars().all(|c| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c)) {
        value.to_owned()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

pub(crate) fn program(exec: &str) -> String {
    // The shell representation is generated by us, so single quotes can be decoded here.
    let mut output = String::new();
    let mut quoted = false;
    let mut chars = exec.chars();
    while let Some(c) = chars.next() {
        match c {
            '\'' => quoted = !quoted,
            '\\' if !quoted => {
                if let Some(c) = chars.next() {
                    output.push(c);
                }
            }
            c if c.is_whitespace() && !quoted => break,
            c => output.push(c),
        }
    }
    Path::new(&output).file_name().map(|value| value.to_string_lossy().into_owned()).unwrap_or(output)
}

/// Shells an entry may start its program through.
const SHELLS: &[&str] = &["sh", "bash", "dash", "zsh", "ksh", "mksh", "fish"];
/// Wrappers looked through at most, well past any real entry's nesting.
const MAX_WRAPPERS: usize = 4;

/// The program an Exec line's arguments run, looking through what starts
/// it: `env` with its options and `VAR=value` settings, `exec`, and a shell
/// given a command (`sh -c '...'`) or a script. Valve's Steam entry, for one,
/// is `sh -c 'STEAM_FRAME_FORCE_CLOSE=1 steam %U'`, which runs `steam`, not
/// `sh`. `None` when no program is left, as for a bare shell.
pub(crate) fn launched_program(args: &[String]) -> Option<String> {
    let mut args = args.to_vec();
    for _ in 0..MAX_WRAPPERS {
        let mut rest = args.iter().skip_while(|arg| arg.as_str() == "exec" || is_assignment(arg));
        let first = rest.next()?;
        let name = Path::new(first).file_name()?.to_str()?;
        if name == "env" {
            let mut remaining = Vec::new();
            let mut takes_value = false;
            for arg in rest {
                if remaining.is_empty() && (std::mem::take(&mut takes_value) || is_assignment(arg)) {
                    continue;
                }
                if !remaining.is_empty() {
                    remaining.push(arg.clone());
                } else if arg.starts_with('-') {
                    takes_value = matches!(arg.as_str(), "-u" | "-C" | "--unset" | "--chdir");
                } else {
                    remaining.push(arg.clone());
                }
            }
            args = remaining;
        } else if SHELLS.contains(&name) {
            let mut command = false;
            let mut operand = None;
            for arg in rest {
                if arg.starts_with('-') && !arg.starts_with("--") && arg.len() > 1 {
                    command |= arg.contains('c');
                } else if !arg.starts_with("--") {
                    operand = Some(arg.clone());
                    break;
                }
            }
            let operand = operand?;
            // The command is a line for the shell; a script runs as it is.
            args = if command { shell_words(&operand) } else { vec![operand] };
        } else {
            return Some(first.clone());
        }
    }
    None
}

/// `NAME=value`, a variable set for the command that follows.
fn is_assignment(arg: &str) -> bool {
    arg.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty()
            && !name.starts_with(|c: char| c.is_ascii_digit())
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

/// A shell command line's words, with single and double quotes and
/// backslashes undone. Enough to find the program; nothing is expanded.
fn shell_words(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut started = false;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                started = true;
                current.extend(chars.by_ref().take_while(|&c| c != '\''));
            }
            '"' => {
                started = true;
                while let Some(c) = chars.next() {
                    match c {
                        '"' => break,
                        '\\' => current.extend(chars.next()),
                        c => current.push(c),
                    }
                }
            }
            '\\' => {
                started = true;
                current.extend(chars.next());
            }
            // A command list: the program is in the first command.
            ';' | '&' | '|' | '\n' => break,
            c if c.is_whitespace() => {
                if std::mem::take(&mut started) {
                    words.push(std::mem::take(&mut current));
                }
            }
            c => {
                started = true;
                current.push(c);
            }
        }
    }
    if started {
        words.push(current);
    }
    words
}
