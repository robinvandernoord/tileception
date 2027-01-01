use crate::{App, AppAction};
use std::collections::HashMap;
use std::fs;
use std::io::Read;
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
    while let Some(character) = chars.next() {
        if character != '\\' {
            output.push(character);
            continue;
        }
        match chars.next() {
            Some('s') => output.push(' '),
            Some('n') => output.push('\n'),
            Some('t') => output.push('\t'),
            Some('r') => output.push('\r'),
            Some('\\') => output.push('\\'),
            Some(character) => {
                output.push('\\');
                output.push(character);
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
    while let Some(character) = chars.next() {
        match character {
            ';' => {
                if !current.is_empty() {
                    values.push(unescape(&current));
                }
                current.clear();
            }
            '\\' => match chars.next() {
                Some(';') => current.push(';'),
                Some(character) => {
                    current.push('\\');
                    current.push(character);
                }
                None => current.push('\\'),
            },
            character => current.push(character),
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

pub(crate) fn parse(text: &str, desktop_id: &str, desktop: &str, locale: &str, path: &[PathBuf]) -> Option<App> {
    let groups = groups(text);
    parse_groups(&groups, desktop_id, desktop, locale, path)
}

pub(crate) fn parse_groups(
    groups: &HashMap<String, HashMap<String, String>>,
    desktop_id: &str,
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
        desktop_id: desktop_id.to_owned(),
        name: name.unwrap_or_else(|| desktop_id.to_owned()),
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
        .filter_map(|action_id| {
            let values = groups.get(&format!("Desktop Action {action_id}"))?;
            let name = locales
                .iter()
                .find_map(|locale| values.get(&format!("Name[{locale}]")))
                .or_else(|| values.get("Name"))
                .map(|value| unescape(value))
                .filter(|name| !name.is_empty())?;
            let (args, _) = exec_line(&unescape(values.get("Exec")?))?;
            let exec = args.iter().map(|arg| shell_quote(arg)).collect::<Vec<_>>().join(" ");
            Some(AppAction { action_id, name, icon: values.get("Icon").map(|value| unescape(value)), exec })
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
    // With a shell on the line, as in `sh -c 'steam %U'`, the files go
    // after every argument. Anywhere else, in front of or in place of the
    // shell's command line, the shell could run the first one as its
    // command (`sh -c '%U'`, `bash -c -- 'app %U'`).
    let mut at_end = false;
    for arg in args {
        if arg == "%i"
            && let Some((_, _, Some(icon))) = context
        {
            cleaned.extend(["--icon".to_owned(), icon.to_owned()]);
            continue;
        }
        let mut output = String::new();
        let mut chars = arg.chars();
        let mut removed = false;
        let mut files = false;
        while let Some(character) = chars.next() {
            if character != '%' {
                output.push(character);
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
        let shell = runs_shell(&cleaned);
        if files && extra_at.is_none() && !at_end {
            let position = cleaned.len();
            let marker = position > 0 && matches!(cleaned[position - 1].as_str(), "@@" | "@@u");
            if shell {
                at_end = true;
            } else {
                extra_at = Some(if marker { position - 1 } else { position });
            }
        }
        // After a shell's option, an argument emptied of its codes stays,
        // empty: left out, the next one would move into its place, as
        // `sh -c '%U'` would take a file for its command.
        let command = shell && cleaned.last().is_some_and(|before| before.starts_with('-'));
        if !output.is_empty() || !removed || command {
            cleaned.push(output);
        }
    }
    if cleaned.is_empty() {
        None
    } else {
        let position = if at_end { cleaned.len() } else { extra_at.unwrap_or(cleaned.len()) };
        Some((cleaned, position))
    }
}

/// Whether the program the arguments start is a shell, which may take a
/// command line (`sh -c`, `bash -o pipefail -c`, `bash -c --`): the first
/// one, or the one `env` or `exec` starts. A shell's name elsewhere, as in
/// `viewer /tmp/sh %F`, is only an argument.
fn runs_shell(args: &[String]) -> bool {
    let mut rest = args.iter().skip_while(|arg| arg.as_str() == "exec" || is_assignment(arg));
    let Some(first) = rest.next() else { return false };
    if Path::new(first).file_name().is_some_and(|name| name == "env") {
        return rest.find(|arg| !arg.starts_with('-') && !is_assignment(arg)).is_some_and(|arg| is_shell(arg));
    }
    is_shell(first)
}

fn is_shell(arg: &str) -> bool {
    Path::new(arg).file_name().and_then(|name| name.to_str()).is_some_and(|name| SHELLS.contains(&name))
}

/// Whether an apostrophe before `rest` opens quoted text: a partner
/// follows, and the quote starts the word or ends it.
fn quotes_from_here(rest: &str, started: bool) -> bool {
    rest.find('\'').is_some_and(|end| {
        let after = &rest[end + 1..];
        !started || after.is_empty() || after.starts_with(char::is_whitespace)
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
    while let Some(character) = chars.next() {
        match character {
            // Quoted text starts a word (`sh -c 'steam %U'`) or ends one
            // (`--title='Two Words'`). An apostrophe inside a word, as in
            // `--title=Bob's`, or with no partner, is itself: entries relying
            // on GLib's leniency still start.
            '\'' if !quoted && quotes_from_here(chars.as_str(), started) => {
                started = true;
                current.extend(chars.by_ref().take_while(|&character| character != '\''));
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
            character if character.is_whitespace() && !quoted => {
                if started {
                    result.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            character => {
                current.push(character);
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
    if !value.is_empty()
        && value.chars().all(|character| character.is_ascii_alphanumeric() || "_@%+=:,./-".contains(character))
    {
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
    while let Some(character) = chars.next() {
        match character {
            '\'' => quoted = !quoted,
            '\\' if !quoted => {
                if let Some(character) = chars.next() {
                    output.push(character);
                }
            }
            character if character.is_whitespace() && !quoted => break,
            character => output.push(character),
        }
    }
    Path::new(&output).file_name().map(|value| value.to_string_lossy().into_owned()).unwrap_or(output)
}

/// Shells an entry may start its program through.
const SHELLS: &[&str] = &["sh", "bash", "dash", "zsh", "ksh", "mksh", "fish"];
/// Wrappers looked through at most, well past any real entry's nesting.
const MAX_WRAPPERS: usize = 4;

/// Whether a program, by its file name, runs scripts in a language other than
/// the shell's: `python3.12`, for one.
fn is_interpreter(name: &str) -> bool {
    interpreter_options(name).is_some()
}

/// An interpreter's options that take the next argument as their value, and
/// those followed by code instead of a script. `None` for other programs.
fn interpreter_options(name: &str) -> Option<(&'static [&'static str], &'static [&'static str])> {
    Some(match name.trim_end_matches(|character: char| character.is_ascii_digit() || character == '.') {
        "python" => (&["-W", "-X"], &["-c"]),
        "perl" => (&["-I"], &["-e", "-E"]),
        "ruby" => (&["-I", "-r", "-C"], &["-e"]),
        "node" => (&["-r", "--require", "--import", "-C", "--conditions"], &["-e", "--eval", "-p", "--print"]),
        "gjs" | "gjs-console" => (&["-I", "--include-path", "-C", "--coverage-prefix"], &["-c", "--command"]),
        "java" => (
            &[
                "-cp",
                "-classpath",
                "--class-path",
                "-p",
                "--module-path",
                "--add-modules",
                "--add-opens",
                "--add-exports",
            ],
            &[],
        ),
        _ => return None,
    })
}

/// For a process of an interpreter or a shell, by its executable and command
/// line, the script it runs, as [`launched_program`] finds it. The inner
/// `None` is one without a script, which says nothing about the application;
/// the outer one is any other program.
pub fn interpreted_program(executable: &Path, cmdline: &[String]) -> Option<Option<String>> {
    let name = |path: &Path| path.file_name().and_then(|name| name.to_str()).map(str::to_owned).unwrap_or_default();
    let interprets = |name: &str| is_interpreter(name) || SHELLS.contains(&name);
    if !interprets(&name(executable)) {
        return None;
    }
    let args: Vec<String> =
        std::iter::once(executable.to_string_lossy().into_owned()).chain(cmdline.iter().skip(1).cloned()).collect();
    Some(launched_program(&args).filter(|program| !interprets(&name(Path::new(program)))))
}

/// The program an Exec line's arguments run, looking through what starts
/// it: `env` with its options and `VAR=value` settings, `exec`, a shell
/// given a command (`sh -c '...'`) or a script, and the interpreter of a
/// script (`python3 /opt/app.py`). Valve's Steam entry, for one, is
/// `sh -c 'STEAM_FRAME_FORCE_CLOSE=1 steam %U'`, which runs `steam`, not
/// `sh`. `None` when no program is left, as for a bare shell. A bare
/// interpreter is a program of its own.
pub fn launched_program(args: &[String]) -> Option<String> {
    launched(args).map(|(program, _)| program)
}

/// The script an Exec line's arguments run in another language than the
/// shell's, because they name its interpreter or the file itself does
/// (`#!/usr/bin/python3`). A shell script is none: it often starts a program
/// kept elsewhere.
pub(crate) fn launched_script(args: &[String]) -> Option<String> {
    let (program, interpreted) = launched(args)?;
    (interpreted || names_interpreter(Path::new(&program))).then_some(program)
}

/// Whether a file's first line has an interpreter run it.
fn names_interpreter(file: &Path) -> bool {
    let mut start = Vec::new();
    // A program named without its directory is not looked for.
    if !file.is_absolute()
        || !file.is_file()
        || fs::File::open(file).and_then(|file| file.take(256).read_to_end(&mut start)).is_err()
    {
        return false;
    }
    let start = String::from_utf8_lossy(&start);
    start.lines().next().and_then(|line| line.strip_prefix("#!")).is_some_and(|line| {
        line.split_whitespace().filter_map(|word| Path::new(word).file_name()?.to_str()).any(is_interpreter)
    })
}

/// [`launched_program`], and whether an interpreter was named to run it.
fn launched(args: &[String]) -> Option<(String, bool)> {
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
        } else if let Some((with_value, with_code)) = interpreter_options(name) {
            let mut rest = rest.peekable();
            if rest.peek().is_none() {
                return Some((first.clone(), false));
            }
            while let Some(arg) = rest.next() {
                if with_code.contains(&arg.as_str()) {
                    return None;
                } else if with_value.contains(&arg.as_str()) {
                    rest.next();
                } else if !arg.starts_with('-') {
                    return Some((arg.clone(), true));
                }
            }
            return None;
        } else {
            return Some((first.clone(), false));
        }
    }
    None
}

/// `NAME=value`, a variable set for the command that follows.
fn is_assignment(arg: &str) -> bool {
    arg.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty()
            && !name.starts_with(|character: char| character.is_ascii_digit())
            && name.chars().all(|character| character.is_ascii_alphanumeric() || character == '_')
    })
}

/// A shell command line's words, with single and double quotes and
/// backslashes undone. Enough to find the program; nothing is expanded.
fn shell_words(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut started = false;
    let mut chars = line.chars();
    while let Some(character) = chars.next() {
        match character {
            '\'' => {
                started = true;
                current.extend(chars.by_ref().take_while(|&character| character != '\''));
            }
            '"' => {
                started = true;
                while let Some(character) = chars.next() {
                    match character {
                        '"' => break,
                        '\\' => current.extend(chars.next()),
                        character => current.push(character),
                    }
                }
            }
            '\\' => {
                started = true;
                current.extend(chars.next());
            }
            // A command list: the program is in the first command.
            ';' | '&' | '|' | '\n' => break,
            character if character.is_whitespace() => {
                if std::mem::take(&mut started) {
                    words.push(std::mem::take(&mut current));
                }
            }
            character => {
                started = true;
                current.push(character);
            }
        }
    }
    if started {
        words.push(current);
    }
    words
}
