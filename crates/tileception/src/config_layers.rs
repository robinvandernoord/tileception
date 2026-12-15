//! The files the configuration is read from, and which of them a setting
//! is written to.
//!
//! - `config.toml`: what every computer of the same person can share.
//! - `hosts/<host name>.toml`, beside it: settings for this computer only,
//!   such as its screens. Each computer reads its own file alone, so the
//!   whole config directory can be synced without leaving anything out.
//! - `secrets.toml` in the private directory, outside the config directory:
//!   settings that must not be synced as they are, such as the handoff
//!   passphrase.
//!
//! A setting is `section.key` (`theme.accent`, `outputs."eDP-1"`,
//! `plugins.weather`) or a whole top-level list (`rules`). The host file
//! overrides `config.toml` setting by setting, and the secrets file
//! overrides both. Everything else in Tileception sees the three as one
//! document: `Files::read` gives it, and `Files::write` puts each setting
//! of a changed document back into the file it belongs to.

use std::path::{Path, PathBuf};

use toml_edit::{DocumentMut, Item, Key};

use crate::config_edit::{keep_place, table};

/// One of the files the configuration is read from, lowest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Layer {
    Shared,
    Host,
    Secret,
}

/// Where the three files are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Files {
    pub shared: PathBuf,
    pub host: PathBuf,
    pub secret: PathBuf,
}

/// The three files as read: a missing or empty file is an empty document.
#[derive(Debug, Clone, Default)]
pub struct Docs {
    pub shared: DocumentMut,
    pub host: DocumentMut,
    pub secret: DocumentMut,
}

/// The files read as one text, for loading: an upper file that is not TOML
/// is left out and named in `problems`.
#[derive(Debug, Clone)]
pub struct Combined {
    pub text: String,
    /// The file and what is wrong with it.
    pub problems: Vec<(PathBuf, String)>,
    /// For messages about `text`, which holds the secrets.
    pub redactor: Redactor,
}

/// A setting: its section and name, or a top-level item that is not a
/// table, such as the `rules` list.
type Setting = (String, Option<String>);

const HOST_HEADER: &str = "\
# Settings for this computer only. Each one here replaces the same setting in
# config.toml, which every computer can share. Tileception keeps this
# computer's screens and touchscreens here.
";

const SECRET_HEADER: &str = "\
# Settings to keep to this computer, such as the handoff passphrase. Each one
# here replaces the same setting in config.toml and the host file. Do not
# sync this file as it is.
";

/// The secret settings, as `(section, name)`. Each one is written to the
/// secrets file alone, whichever file or flag a change names; is moved there
/// from `config.toml` and the host file at startup (`Files::move_secrets`);
/// is left out of the last-good copy of `config.toml` and of the text
/// Settings' editors show; and its value is never quoted in an error. A
/// setting added here gets all of that.
pub const SECRETS: [(&str, &str); 1] = [("handoff", "passphrase")];

/// Whether `section.name` is one of `SECRETS`.
pub fn is_secret(section: &str, name: Option<&str>) -> bool {
    name.is_some_and(|name| SECRETS.contains(&(section, name)))
}

/// The file Tileception writes a setting to when no file has it yet.
/// Screens and touchscreens are this computer's hardware, as are the name
/// it shows to other computers and the addresses it finds them at.
pub fn home_layer(section: &str, name: Option<&str>) -> Layer {
    if is_secret(section, name) {
        return Layer::Secret;
    }
    match (section, name) {
        ("outputs" | "touchscreens", _) | ("handoff", Some("name" | "peers")) => Layer::Host,
        _ => Layer::Shared,
    }
}

/// Takes the secret settings out of a document, and a section they leave
/// empty unless a comment is on it. Returns whether there were any.
pub fn remove_secrets(doc: &mut DocumentMut) -> bool {
    let mut removed = false;
    for (section, name) in SECRETS {
        let setting: Setting = (section.into(), Some(name.into()));
        if item(doc, &setting).is_some() {
            remove_setting(doc, &setting);
            removed = true;
        }
    }
    removed
}

/// A setting's value without its comments, to compare.
fn bare(item: &Item) -> String {
    match item.as_value() {
        Some(value) => value.clone().decorated("", "").to_string(),
        None => item.to_string(),
    }
}

/// A config text without its secret settings, for showing or keeping it
/// somewhere less private. A text that is not TOML is returned as it is:
/// it is a file as written, with nothing laid over it.
pub fn hide_secrets(text: &str) -> String {
    match text.parse::<DocumentMut>() {
        Ok(mut doc) => {
            if remove_secrets(&mut doc) {
                doc.to_string()
            } else {
                text.to_string()
            }
        }
        Err(_) => text.to_string(),
    }
}

/// `edited`, a text `hide_secrets` was shown, with the secret settings of
/// `from` put back where it has none of its own.
pub fn restore_secrets(edited: &str, from: &str) -> String {
    let (Ok(mut doc), Ok(from)) = (edited.parse::<DocumentMut>(), from.parse::<DocumentMut>()) else {
        return edited.to_string();
    };
    let mut restored = false;
    for (section, name) in SECRETS {
        let setting: Setting = (section.into(), Some(name.into()));
        if item(&doc, &setting).is_some() {
            continue;
        }
        if let Some(found) = item(&from, &setting).cloned() {
            let mut found = found;
            place_at_end(&mut found);
            restored |= put(&mut doc, &setting, key(&from, &setting), found).is_ok();
        }
    }
    if restored { doc.to_string() } else { edited.to_string() }
}

/// Says where a text is not TOML. The line itself is shown, as the parser
/// gives it, unless `private` (the secrets file) or the line names a
/// secret setting: then only where.
fn syntax_error(text: &str, error: &toml_edit::TomlError, private: bool) -> String {
    let start = error.span().map_or(0, |span| span.start.min(text.len()));
    let line_start = text[..start].rfind('\n').map_or(0, |offset| offset + 1);
    let line_end = text[start..].find('\n').map_or(text.len(), |offset| start + offset);
    let line = &text[line_start..line_end];
    let names_secret = SECRETS.iter().any(|(_, name)| line.contains(name));
    if !private && !names_secret {
        return error.to_string();
    }
    let number = text[..start].matches('\n').count() + 1;
    let column = text[line_start..start].chars().count() + 1;
    format!("not valid TOML at line {number}, column {column} (the line is not shown, as it may hold a secret)")
}

/// Hides what the secrets file holds from a message about the files: its
/// text values, and any other value long enough to be a secret, such as a
/// number used as a passphrase.
#[derive(Clone, Default)]
pub struct Redactor {
    hidden: Vec<String>,
}

impl std::fmt::Debug for Redactor {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "Redactor({} values)", self.hidden.len())
    }
}

impl Redactor {
    /// What to hide: every value in the secrets file, and the secret
    /// settings of the other files.
    fn new(docs: [&DocumentMut; 3]) -> Redactor {
        fn collect(value: &toml_edit::Value, hidden: &mut Vec<String>) {
            match value {
                toml_edit::Value::String(text) => hidden.push(text.value().clone()),
                toml_edit::Value::Array(items) => items.iter().for_each(|item| collect(item, hidden)),
                toml_edit::Value::InlineTable(table) => table.iter().for_each(|(_, item)| collect(item, hidden)),
                toml_edit::Value::Boolean(_) => {}
                other => {
                    let shown = other.clone().decorated("", "").to_string();
                    if shown.len() >= 4 {
                        hidden.push(shown);
                    }
                }
            }
        }
        fn walk(item: &Item, hidden: &mut Vec<String>) {
            match item {
                Item::Value(value) => collect(value, hidden),
                Item::Table(table) => table.iter().for_each(|(_, item)| walk(item, hidden)),
                Item::ArrayOfTables(tables) => {
                    tables.iter().for_each(|table| table.iter().for_each(|(_, item)| walk(item, hidden)));
                }
                Item::None => {}
            }
        }
        let [shared, host, secret] = docs;
        let mut hidden = Vec::new();
        walk(secret.as_item(), &mut hidden);
        for doc in [shared, host] {
            for (section, name) in SECRETS {
                if let Some(item) = item(doc, &(section.into(), Some(name.into()))) {
                    walk(item, &mut hidden);
                }
            }
        }
        hidden.retain(|text| !text.is_empty());
        // The longest first, so that a value inside another goes with it.
        hidden.sort_by_key(|text| std::cmp::Reverse(text.len()));
        hidden.dedup();
        Redactor { hidden }
    }

    pub fn apply(&self, message: &str) -> String {
        let mut message = message.to_string();
        for text in &self.hidden {
            message = message.replace(text.as_str(), "(hidden)");
        }
        message
    }
}

/// Checks a combined configuration as loading does, naming each setting
/// that is wrong rather than quoting lines of a text no file has.
fn validate(text: &str, redactor: &Redactor) -> Result<(), String> {
    match crate::config::Config::parse_lenient(text) {
        Ok((_, problems)) if problems.is_empty() => Ok(()),
        Ok((_, problems)) => Err(redactor.apply(&crate::config::describe(&problems))),
        Err(error) => Err(redactor.apply(&error)),
    }
}

/// `$XDG_DATA_HOME/tileception/private`: what stays on this computer and
/// is never synced as it is. Outside the config directory, so that syncing
/// that directory cannot take it along, and outside the state directory,
/// which the Wizard's agent may read without asking.
pub fn private_dir() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/share"))
        .join("tileception/private")
}

/// This computer's name as a file name: lower case, with anything but
/// letters, digits, `.`, `-` and `_` replaced.
pub fn host_file_stem(host_name: &str) -> String {
    let stem: String = host_name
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

fn host_name() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .or_else(|_| std::fs::read_to_string("/etc/hostname"))
        .unwrap_or_default()
}

impl Files {
    /// The files of this session: `config.toml` with its host file beside
    /// it, and the secrets file in the private directory.
    pub fn standard() -> Files {
        let shared = crate::config::path();
        let host = Files::host_beside(&shared, &host_name());
        Files { shared, host, secret: private_dir().join("secrets.toml") }
    }

    /// The standard files when `path` is this session's `config.toml`. Any
    /// other file is a config of its own, without layers.
    pub fn for_path(path: &Path) -> Option<Files> {
        (path == crate::config::path()).then(Files::standard)
    }

    fn host_beside(shared: &Path, host_name: &str) -> PathBuf {
        shared.parent().unwrap_or(Path::new(".")).join("hosts").join(format!("{}.toml", host_file_stem(host_name)))
    }

    pub fn path(&self, layer: Layer) -> &Path {
        match layer {
            Layer::Shared => &self.shared,
            Layer::Host => &self.host,
            Layer::Secret => &self.secret,
        }
    }

    pub fn paths(&self) -> [&Path; 3] {
        [&self.shared, &self.host, &self.secret]
    }

    /// `shared_text` with the host and secrets files laid over it.
    pub fn combine(&self, shared_text: &str) -> Result<Combined, String> {
        // Parsed even when nothing is laid over it, so that a line with a
        // secret in it is never quoted.
        let shared = parse(shared_text)?;
        let mut problems = Vec::new();
        let mut upper = |layer: Layer| match read_upper(self.path(layer), layer == Layer::Secret) {
            Ok(doc) => doc,
            Err(error) => {
                problems.push((self.path(layer).to_path_buf(), error));
                DocumentMut::new()
            }
        };
        let mut docs = Docs { host: upper(Layer::Host), secret: upper(Layer::Secret), shared };
        let redactor = Redactor::new([&docs.shared, &docs.host, &docs.secret]);
        let mut changed = false;
        for layer in [Layer::Shared, Layer::Host, Layer::Secret] {
            for (section, name) in SECRETS {
                let setting: Setting = (section.into(), Some(name.into()));
                let doc = docs.layer_mut(layer);
                if item(doc, &setting).is_some_and(|found| found.as_str().is_none()) {
                    remove(doc, &setting);
                    changed = true;
                    problems.push((
                        self.path(layer).to_path_buf(),
                        format!("{section}.{name}: left out, it must be text (the value is not shown)"),
                    ));
                }
            }
        }
        let (combined, mixed) = docs.merge();
        problems.extend(mixed.into_iter().map(|(layer, message)| (self.path(layer).to_path_buf(), message)));
        let text = if docs.host.is_empty() && docs.secret.is_empty() && !changed {
            // Nothing laid over it: the file exactly as it is written.
            shared_text.to_string()
        } else {
            combined.to_string()
        };
        Ok(Combined { text, problems, redactor })
    }

    /// The three files as they are; an upper file that is not TOML is an
    /// error, so that it is never written over.
    pub fn read_docs(&self) -> Result<Docs, String> {
        let shared = match std::fs::read_to_string(&self.shared) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => crate::config::DEFAULT.to_string(),
            Err(error) => return Err(format!("{}: {error}", self.shared.display())),
        };
        let shared = parse(&shared).map_err(|error| format!("{}: {error}", self.shared.display()))?;
        Ok(Docs { shared, host: self.read_upper(Layer::Host)?, secret: self.read_upper(Layer::Secret)? })
    }

    fn read_upper(&self, layer: Layer) -> Result<DocumentMut, String> {
        let path = self.path(layer);
        read_upper(path, layer == Layer::Secret).map_err(|error| format!("{}: {error}", path.display()))
    }

    /// The configuration in effect as one document.
    pub fn read(&self) -> Result<DocumentMut, String> {
        Ok(self.read_docs()?.combined())
    }

    /// Whether `content` in place of the file at `path` leaves a
    /// configuration that loads; any other path is not checked.
    pub fn check(&self, path: &Path, content: &str) -> Result<(), String> {
        let Some(layer) =
            [Layer::Shared, Layer::Host, Layer::Secret].into_iter().find(|layer| self.path(*layer) == path)
        else {
            return Ok(());
        };
        // When another of the files is broken, this one is checked alone.
        let mut docs = self.read_docs().unwrap_or_default();
        let new = if layer == Layer::Secret { parse_private(content)? } else { parse(content)? };
        if layer != Layer::Secret {
            // A secret goes to the secrets file alone: one that is new or
            // changed here is refused, one the file already had is left
            // for the move at startup.
            for (section, name) in SECRETS {
                let setting: Setting = (section.into(), Some(name.into()));
                let value = |doc: &DocumentMut| item(doc, &setting).map(bare);
                if value(&new).is_some() && value(&new) != value(docs.layer(layer)) {
                    return Err(secret_elsewhere(section, name, &self.secret));
                }
            }
        }
        *docs.layer_mut(layer) = new;
        let redactor = Redactor::new([&docs.shared, &docs.host, &docs.secret]);
        validate(&docs.combined().to_string(), &redactor)
    }

    /// Writes a changed document: each setting goes back into the file it
    /// came from, and a new one into the file `home_layer` gives. Only
    /// files whose text changed are written, each through a temporary file,
    /// the upper ones first. Nothing is written when the result would not
    /// load.
    pub fn write(&self, after: &DocumentMut) -> Result<(), String> {
        let invalid = |error: String| format!("not changed, the result would be invalid: {error}");
        let shared_text = match std::fs::read_to_string(&self.shared) {
            Ok(text) => Some(text),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(format!("{}: {error}", self.shared.display())),
        };
        let (host, secret) = (self.read_upper(Layer::Host)?, self.read_upper(Layer::Secret)?);
        let redactor = Redactor::new([after, &host, &secret]);
        validate(&after.to_string(), &redactor).map_err(invalid)?;
        let Ok(shared) = parse(shared_text.as_deref().unwrap_or(crate::config::DEFAULT)) else {
            // A config.toml that is not TOML is being repaired: `after` is
            // that file alone, and the other files stay as they are. A
            // secret in it goes to the secrets file on the way, as at
            // startup, unless that file has another one.
            let mut docs = Docs { shared: after.clone(), host, secret };
            validate(&docs.combined().to_string(), &redactor).map_err(invalid)?;
            let mut moved = false;
            for (section, name) in SECRETS {
                let setting: Setting = (section.into(), Some(name.into()));
                let Some(found) = item(&docs.shared, &setting).cloned() else { continue };
                match item(&docs.secret, &setting) {
                    Some(kept) if bare(kept) != bare(&found) => continue,
                    Some(_) => {}
                    None => {
                        put(&mut docs.secret, &setting, key(&docs.shared, &setting), found)?;
                        moved = true;
                    }
                }
                remove_setting(&mut docs.shared, &setting);
            }
            if moved {
                write_file(&self.secret, &with_header(&self.secret, SECRET_HEADER, &docs.secret), true)?;
            }
            return write_file(&self.shared, &docs.shared.to_string(), false);
        };
        let old = Docs { shared, host, secret };
        let new = old.split(after)?;
        // Each setting must come out of the files as the document has it.
        if values(&new.combined()) != values(after) {
            return Err("not changed: the settings could not be divided over the config files".into());
        }
        for (layer, header) in [(Layer::Secret, SECRET_HEADER), (Layer::Host, HOST_HEADER)] {
            let (path, doc) = (self.path(layer), new.layer(layer));
            if doc.to_string() == old.layer(layer).to_string() {
                continue;
            }
            write_file(path, &with_header(path, header, doc), layer == Layer::Secret)?;
        }
        let text = new.shared.to_string();
        if shared_text.as_deref() != Some(text.as_str()) {
            write_file(&self.shared, &text, false)?;
        }
        Ok(())
    }

    /// Writes one file's document as it is, for a setting put into a
    /// particular file by hand (`tileception config --host set ...`).
    pub fn write_layer(&self, layer: Layer, docs: &Docs) -> Result<(), String> {
        let redactor = Redactor::new([&docs.shared, &docs.host, &docs.secret]);
        validate(&docs.combined().to_string(), &redactor)
            .map_err(|error| format!("not changed, the result would be invalid: {error}"))?;
        let path = self.path(layer);
        let header = match layer {
            Layer::Shared => "",
            Layer::Host => HOST_HEADER,
            Layer::Secret => SECRET_HEADER,
        };
        write_file(path, &with_header(path, header, docs.layer(layer)), layer == Layer::Secret)
    }
}

/// What `Files::move_secret` did with a secret setting in `config.toml` or
/// the host file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretMove {
    /// The file has none.
    Nothing,
    /// It is in the secrets file now and gone from the file.
    Moved,
    /// It is in the secrets file, and the file still has it, because of
    /// this: the file is a link, read-only, or could not be written.
    Left(String),
    /// The secrets file has another value, which is used; the file is left
    /// alone.
    Differs,
    /// Nothing changed: a file could not be read or written.
    Failed(String),
}

impl SecretMove {
    /// One line for the log, when there is something to say. Never the
    /// value.
    pub fn describe(&self, setting: &str, from: &Path, secret: &Path) -> Option<String> {
        let (from, secret) = (from.display(), secret.display());
        match self {
            SecretMove::Nothing => None,
            SecretMove::Moved => Some(format!("moved {setting} from {from} to {secret}")),
            SecretMove::Left(why) => Some(format!(
                "{setting} is kept in {secret}, but is still in {from} too, because {why}: remove it there"
            )),
            SecretMove::Differs => Some(format!(
                "{from} and {secret} hold different values of {setting}; the one in {secret} is used: \
                 remove it from {from}, or put the right one in {secret}"
            )),
            SecretMove::Failed(error) => Some(format!(
                "could not move {setting} from {from} to {secret} ({error}); it is still used from {from}"
            )),
        }
    }

    /// Whether the user has something to do or to know is wrong.
    pub fn needs_attention(&self) -> bool {
        matches!(self, SecretMove::Left(_) | SecretMove::Differs | SecretMove::Failed(_))
    }
}

/// Why a secret is not written to another file than the secrets file.
fn secret_elsewhere(section: &str, name: &str, secret: &Path) -> String {
    format!(
        "{section}.{name} is a secret and is kept only in {}, which is never synced: \
         set it with `tileception config set {section}.{name} ...` instead",
        secret.display()
    )
}

/// Takes a setting out, and the section it leaves empty unless a comment
/// is on it.
fn remove_setting(doc: &mut DocumentMut, setting: &Setting) {
    remove(doc, setting);
    let bare = doc.get(&setting.0).and_then(Item::as_table).is_some_and(|table| {
        table.is_empty()
            && !table.decor().prefix().and_then(|prefix| prefix.as_str()).is_some_and(|text| text.contains('#'))
    });
    if bare {
        doc.remove(&setting.0);
    }
}

/// Whether `path`, or one of the `levels` directories above it, is a link.
fn linked(path: &Path, levels: usize) -> bool {
    path.ancestors()
        .take(levels + 1)
        .any(|path| std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_symlink()))
}

impl Files {
    /// Moves every secret setting (`SECRETS`) out of the host file and
    /// `config.toml`, which may be shared between computers, into the
    /// secrets file: the host file first, as its value is the one in
    /// effect. Returns what happened, by file and setting.
    pub fn move_secrets(&self) -> Vec<(Layer, String, SecretMove)> {
        let mut moves = Vec::new();
        for from in [Layer::Host, Layer::Shared] {
            for (section, name) in SECRETS {
                let moved = self.move_secret(from, section, name);
                if moved != SecretMove::Nothing {
                    moves.push((from, format!("{section}.{name}"), moved));
                }
            }
        }
        moves
    }

    /// Moves one secret setting from `config.toml` or the host file to the
    /// secrets file. Safe to run at every start: the secrets file is written
    /// first, and only then is the setting taken out of the file, whose
    /// other lines and comments stay as they are. A value already in the
    /// secrets file is never replaced. A file that is a link, or lies in a
    /// linked directory, is not rewritten, as that would put a file in place
    /// of the link; nor is one without write permission, which says it is
    /// not to be changed (whoever runs Tileception, root included).
    pub fn move_secret(&self, from: Layer, section: &str, name: &str) -> SecretMove {
        let path = self.path(from);
        let Ok(text) = std::fs::read_to_string(path) else { return SecretMove::Nothing };
        // As written: old names in the file stay until something else changes it.
        let Ok(mut source) = text.parse::<DocumentMut>() else { return SecretMove::Nothing };
        let setting: Setting = (section.into(), Some(name.into()));
        let Some(found) = item(&source, &setting).cloned() else { return SecretMove::Nothing };
        let mut secret = match self.read_upper(Layer::Secret) {
            Ok(secret) => secret,
            Err(error) => return SecretMove::Failed(error),
        };
        match item(&secret, &setting) {
            Some(kept) if bare(kept) != bare(&found) => return SecretMove::Differs,
            // An earlier move got this far.
            Some(_) => {}
            None => {
                let written = put(&mut secret, &setting, key(&source, &setting), found)
                    .and_then(|()| write_file(&self.secret, &with_header(&self.secret, SECRET_HEADER, &secret), true));
                if let Err(error) = written {
                    return SecretMove::Failed(error);
                }
            }
        }
        // config.toml and its directory; the host file, hosts/ and that.
        if linked(path, if from == Layer::Host { 2 } else { 1 }) {
            return SecretMove::Left("it is a link, perhaps into a folder shared with other computers".into());
        }
        if std::fs::metadata(path).is_ok_and(|metadata| metadata.permissions().readonly()) {
            return SecretMove::Left("it is read-only".into());
        }
        remove_setting(&mut source, &setting);
        match write_file(path, &source.to_string(), false) {
            Ok(()) => SecretMove::Moved,
            Err(error) => SecretMove::Left(format!("it could not be written ({error})")),
        }
    }
}

impl Docs {
    pub fn layer(&self, layer: Layer) -> &DocumentMut {
        match layer {
            Layer::Shared => &self.shared,
            Layer::Host => &self.host,
            Layer::Secret => &self.secret,
        }
    }

    pub fn layer_mut(&mut self, layer: Layer) -> &mut DocumentMut {
        match layer {
            Layer::Shared => &mut self.shared,
            Layer::Host => &mut self.host,
            Layer::Secret => &mut self.secret,
        }
    }

    /// The shared file with the host file and then the secrets file laid
    /// over it, setting by setting.
    pub fn combined(&self) -> DocumentMut {
        self.merge().0
    }

    /// `combined`, and where a section is a table in one file and not in
    /// another (`theme = false` under `[theme] font_size = 15`). The table's
    /// settings are kept and the other is left out, named with its file:
    /// one mistake must not cost the valid settings of another file.
    pub fn merge(&self) -> (DocumentMut, Vec<(Layer, String)>) {
        let mut doc = self.shared.clone();
        let mut problems = Vec::new();
        // The file each top-level item of `doc` came from.
        let from = |doc: &DocumentMut, section: &str, below: Layer| {
            [Layer::Host, Layer::Shared]
                .into_iter()
                .filter(|layer| *layer < below)
                .find(|layer| {
                    self.layer(*layer)
                        .get(section)
                        .is_some_and(|item| item.is_table_like() == doc.get(section).is_some_and(Item::is_table_like))
                })
                .unwrap_or(Layer::Shared)
        };
        for (upper_layer, upper) in [(Layer::Host, &self.host), (Layer::Secret, &self.secret)] {
            for setting in settings(upper) {
                let Some(mut item) = item(upper, &setting).cloned() else { continue };
                let section = setting.0.as_str();
                let lower_is_table = doc.get(section).map(Item::is_table_like);
                match (&setting.1, lower_is_table) {
                    // A setting in a section that is something else below.
                    (Some(_), Some(false)) => {
                        let lower = from(&doc, section, upper_layer);
                        problems.push((lower, format!("{section}: left out, it is not a table")));
                        doc.remove(section);
                    }
                    // Something else over a table of settings below.
                    (None, Some(true)) if !item.is_table_like() => {
                        problems.push((upper_layer, format!("{section}: left out, it is not a table")));
                        continue;
                    }
                    _ => {}
                }
                place_at_end(&mut item);
                // Not expected to fail now: the section is a table or absent.
                let _ = put(&mut doc, &setting, key(upper, &setting), item);
            }
        }
        (doc, problems)
    }

    /// The file that has a setting, highest first.
    fn owner(&self, setting: &Setting) -> Option<Layer> {
        [Layer::Secret, Layer::Host, Layer::Shared]
            .into_iter()
            .find(|layer| item(self.layer(*layer), setting).is_some())
    }

    /// The files after the combined document became `after`.
    fn split(&self, after: &DocumentMut) -> Result<Docs, String> {
        // Read back from text, as `after` was, so that unchanged settings
        // compare equal down to their comments.
        let before = parse(&self.combined().to_string())?;
        let mut new = Docs { shared: after.clone(), host: self.host.clone(), secret: self.secret.clone() };
        let mut all = settings(&before);
        for setting in settings(after) {
            if !all.contains(&setting) {
                all.push(setting);
            }
        }
        for setting in all {
            let owner = self.owner(&setting);
            let Some(now) = item(after, &setting) else {
                // Taken out: out of every file, or a lower one would show again.
                remove(&mut new.host, &setting);
                remove(&mut new.secret, &setting);
                continue;
            };
            if is_secret(&setting.0, setting.1.as_deref()) && excerpt(after, &setting) != excerpt(&before, &setting) {
                // A secret is written to the secrets file alone, and taken
                // out of the others, whichever had it.
                let mut changed = now.clone();
                match item(&self.secret, &setting) {
                    Some(old) => keep_place(&mut changed, Some(old)),
                    None => place_at_end(&mut changed),
                }
                put(&mut new.secret, &setting, key(after, &setting), changed)?;
                remove_setting(&mut new.host, &setting);
                remove_setting(&mut new.shared, &setting);
                continue;
            }
            let upper = match owner {
                Some(layer @ (Layer::Host | Layer::Secret)) => {
                    if excerpt(after, &setting) != excerpt(&before, &setting) {
                        let mut changed = now.clone();
                        keep_place(&mut changed, item(self.layer(layer), &setting));
                        put(new.layer_mut(layer), &setting, key(after, &setting), changed)?;
                    }
                    true
                }
                // In config.toml or new: a setting of this computer moves
                // to its file once its value changes. An unchanged secret
                // that config.toml still has stays there for
                // `move_secrets` at startup.
                _ => match home_layer(&setting.0, setting.1.as_deref()) {
                    Layer::Shared => false,
                    Layer::Secret if owner == Some(Layer::Shared) => false,
                    layer => {
                        let changed = value(after, &setting) != value(&before, &setting);
                        if changed {
                            let mut moved = now.clone();
                            place_at_end(&mut moved);
                            put(new.layer_mut(layer), &setting, key(after, &setting), moved)?;
                        }
                        changed
                    }
                },
            };
            if upper {
                // config.toml keeps what it had under an overriding setting.
                match item(&self.shared, &setting).filter(|_| owner != Some(Layer::Shared)) {
                    Some(kept) => {
                        let mut kept = kept.clone();
                        keep_place(&mut kept, Some(now));
                        put(&mut new.shared, &setting, key(&self.shared, &setting), kept)?;
                    }
                    None => remove(&mut new.shared, &setting),
                }
            }
        }
        // Sections that only held settings of the other files.
        let emptied: Vec<String> = new
            .shared
            .iter()
            .filter(|(section, item)| {
                item.as_table_like().is_some_and(|table| table.is_empty()) && !self.shared.contains_key(section)
            })
            .map(|(section, _)| section.to_string())
            .collect();
        for section in emptied {
            new.shared.remove(&section);
        }
        Ok(new)
    }
}

/// A file's text: a new host or secrets file starts by saying what it is.
fn with_header(path: &Path, header: &str, doc: &DocumentMut) -> String {
    let text = doc.to_string();
    if path.exists() || header.is_empty() { text } else { format!("{header}\n{}", text.trim_start()) }
}

/// A file above `config.toml`: empty when it is missing. The secrets file
/// is `private`: where it is not TOML, its text is never quoted.
fn read_upper(path: &Path, private: bool) -> Result<DocumentMut, String> {
    match std::fs::read_to_string(path) {
        Ok(text) if private => parse_private(&text),
        Ok(text) => parse(&text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(DocumentMut::new()),
        Err(error) => Err(error.to_string()),
    }
}

/// A config text as a document, with old names given their current ones.
/// Where it is not TOML, the line is quoted unless it names a secret.
pub(crate) fn parse(text: &str) -> Result<DocumentMut, String> {
    parse_as(text, false)
}

/// `parse` for the secrets file: where it is not TOML, only where.
fn parse_private(text: &str) -> Result<DocumentMut, String> {
    parse_as(text, true)
}

fn parse_as(text: &str, private: bool) -> Result<DocumentMut, String> {
    let mut doc: DocumentMut = text.parse().map_err(|error| syntax_error(text, &error, private))?;
    use_current_names(&mut doc);
    Ok(doc)
}

/// Settings that were renamed are read under their old names too; anything
/// written uses the new ones, so a file never ends up with both. `[doctor]`
/// is now `[wizard]`, and `[shell] doctor` is `[shell] wizard`.
pub(crate) fn use_current_names(doc: &mut DocumentMut) {
    if !doc.contains_key("wizard")
        && let Some(item) = doc.remove("doctor")
    {
        doc.insert("wizard", item);
    }
    if let Some(shell) = doc.get_mut("shell").and_then(Item::as_table_like_mut)
        && !shell.contains_key("wizard")
        && let Some(item) = shell.remove("doctor")
    {
        shell.insert("wizard", item);
    }
}

fn values(doc: &DocumentMut) -> Option<toml::Table> {
    toml::from_str(&doc.to_string()).ok()
}

/// Every setting a document has, in its order.
fn settings(doc: &DocumentMut) -> Vec<Setting> {
    let mut all = Vec::new();
    for (section, item) in doc.iter() {
        match item.as_table_like() {
            Some(table) => all.extend(table.iter().map(|(name, _)| (section.to_string(), Some(name.to_string())))),
            None => all.push((section.to_string(), None)),
        }
    }
    all
}

fn item<'doc>(doc: &'doc DocumentMut, (section, name): &Setting) -> Option<&'doc Item> {
    let item = doc.get(section)?;
    match name {
        Some(name) => item.as_table_like()?.get(name),
        None => item.as_table_like().is_none().then_some(item),
    }
}

/// The key as written, with the comments above it.
fn key<'doc>(doc: &'doc DocumentMut, (section, name): &Setting) -> Option<&'doc Key> {
    match name {
        Some(name) => doc.get(section)?.as_table_like()?.key(name),
        None => doc.key(section),
    }
}

fn remove(doc: &mut DocumentMut, (section, name): &Setting) {
    match name {
        Some(name) => {
            if let Some(table) = doc.get_mut(section).and_then(Item::as_table_like_mut) {
                table.remove(name);
            }
        }
        None => {
            doc.remove(section);
        }
    }
}

/// Sets a setting, under `key` as written, with the comments above it.
fn put(doc: &mut DocumentMut, (section, name): &Setting, key: Option<&Key>, item: Item) -> Result<(), String> {
    let Some(name) = name else {
        match key {
            Some(key) => doc.insert_formatted(key, item),
            None => doc.insert(section, item),
        };
        return Ok(());
    };
    if !doc.contains_key(section) {
        // Shown only once it holds a value: `[outputs."eDP-1"]` needs no
        // `[outputs]` above it.
        let mut made = toml_edit::Table::new();
        made.set_implicit(true);
        made.set_position(Some(isize::MAX));
        doc.insert(section, Item::Table(made));
    }
    let table = table(doc, section)?;
    match key {
        Some(key) => table.insert_formatted(key, item),
        None => table.insert(name, item),
    };
    Ok(())
}

/// Tables print in the order of their positions, which are places in the
/// file they were read from: in another document they go after the rest.
fn place_at_end(item: &mut Item) {
    fn table(table: &mut toml_edit::Table) {
        table.set_position(Some(isize::MAX));
        for (_, child) in table.iter_mut() {
            place_at_end(child);
        }
    }
    match item {
        Item::Table(inner) => table(inner),
        Item::ArrayOfTables(entries) => entries.iter_mut().for_each(table),
        _ => {}
    }
}

/// A setting alone, as its file would write it: its value with its
/// comments.
fn excerpt(doc: &DocumentMut, setting: &Setting) -> Option<String> {
    let mut alone = DocumentMut::new();
    let mut copy = item(doc, setting)?.clone();
    place_at_end(&mut copy);
    put(&mut alone, setting, key(doc, setting), copy).ok()?;
    Some(alone.to_string())
}

fn value(doc: &DocumentMut, setting: &Setting) -> Option<toml::Table> {
    toml::from_str(&excerpt(doc, setting)?).ok()
}

/// Replaces a file in one step, so a crash never leaves half of it. A
/// private file, and the directory made for it, are for their owner only.
fn write_file(path: &Path, text: &str, private: bool) -> Result<(), String> {
    use std::{
        io::Write,
        os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    };
    if let Some(dir) = path.parent().filter(|dir| !dir.exists()) {
        let made = dir.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| {
            let mut builder = std::fs::DirBuilder::new();
            if private {
                builder.mode(0o700);
            }
            match builder.create(dir) {
                Err(error) if error.kind() != std::io::ErrorKind::AlreadyExists => Err(error),
                _ => Ok(()),
            }
        });
        made.map_err(|error| format!("{}: {error}", dir.display()))?;
    }
    let extension = path.extension().and_then(|extension| extension.to_str()).unwrap_or("toml");
    let temporary = path.with_extension(format!("{extension}.new"));
    let written = (|| {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        if private {
            options.mode(0o600);
        }
        let mut file = options.open(&temporary)?;
        if private {
            // A temporary file left by an earlier run may be more open.
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        file.write_all(text.as_bytes())?;
        if private {
            file.sync_all()?;
        }
        Ok::<(), std::io::Error>(())
    })();
    written.map_err(|error| format!("{}: {error}", temporary.display()))?;
    std::fs::rename(&temporary, path).map_err(|error| {
        let _ = std::fs::remove_file(&temporary);
        format!("{}: {error}", path.display())
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test setup and assertions should fail immediately on unexpected errors")]
mod tests {
    use super::*;

    /// A config directory and a private directory of their own.
    struct Fixture {
        root: PathBuf,
        files: Files,
    }

    impl Fixture {
        fn new(name: &str) -> Fixture {
            let root = std::env::temp_dir().join(format!("tileception-layers-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            let shared = root.join("config/tileception/config.toml");
            let files = Files {
                host: Files::host_beside(&shared, "Laptop"),
                secret: root.join("data/tileception/private/secrets.toml"),
                shared,
            };
            Fixture { root, files }
        }

        fn write(&self, layer: Layer, text: &str) {
            let path = self.files.path(layer);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }

        fn text(&self, layer: Layer) -> String {
            std::fs::read_to_string(self.files.path(layer)).unwrap_or_default()
        }

        /// Changes the combined document as Settings or `config set` would.
        fn change(&self, change: impl FnOnce(&mut DocumentMut)) -> Result<(), String> {
            // Through text, as Settings holds the document.
            let mut doc = parse(&self.files.read()?.to_string())?;
            change(&mut doc);
            self.files.write(&doc)
        }

        fn move_shared(&self) -> SecretMove {
            self.files.move_secret(Layer::Shared, "handoff", "passphrase")
        }

        fn describe(&self, result: &SecretMove) -> String {
            result.describe("handoff.passphrase", &self.files.shared, &self.files.secret).unwrap()
        }

        fn config(&self) -> crate::config::Config {
            let combined = self.files.combine(&self.text(Layer::Shared)).unwrap();
            assert!(combined.problems.is_empty(), "{:?}", combined.problems);
            crate::config::Config::parse(&combined.text).unwrap()
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn the_host_file_is_named_after_the_computer() {
        assert_eq!(host_file_stem("Laptop\n"), "laptop");
        assert_eq!(host_file_stem("work.example.org"), "work.example.org");
        assert_eq!(host_file_stem("../etc/passwd"), "-etc-passwd");
        assert_eq!(host_file_stem(" "), "localhost");
        let fixture = Fixture::new("name");
        assert!(fixture.files.host.ends_with("config/tileception/hosts/laptop.toml"));
    }

    #[test]
    fn the_host_file_overrides_setting_by_setting_and_secrets_override_both() {
        let fixture = Fixture::new("precedence");
        fixture.write(
            Layer::Shared,
            "[general]\ngap = 4\ntab_height = 20\n\n[theme]\nradius = 3\n\n[handoff]\npassphrase = \"shared words here\"\nport = 24000\n\n[outputs.\"*\"]\nscale = 1\n\n[outputs.\"DP-1\"]\nscale = 1.5\nposition = [10, 0]\n",
        );
        fixture.write(Layer::Host, "[general]\ngap = 9\n\n[outputs.\"DP-1\"]\nscale = 2\n");
        fixture.write(Layer::Secret, "[handoff]\npassphrase = \"secret words here\"\n\n[general]\ngap = 11\n");
        let config = fixture.config().file;
        assert_eq!(config.general.gap, 11.0, "the secrets file is above the host file");
        assert_eq!(config.general.tab_height, 20.0, "other settings of the section stay");
        assert_eq!(config.theme.radius, 3.0);
        assert_eq!(config.handoff.passphrase.as_deref(), Some("secret words here"));
        assert_eq!(config.handoff.port, 24000);
        // A screen's entry is one setting: the host's replaces it whole.
        assert_eq!(config.outputs["DP-1"].position, None);
        assert_eq!(config.outputs["DP-1"].scale, crate::scale::ScaleSetting::Fixed(2.0));
        assert_eq!(config.outputs["*"].scale, crate::scale::ScaleSetting::Fixed(1.0));
    }

    #[test]
    fn without_other_files_the_config_is_read_as_written() {
        let fixture = Fixture::new("alone");
        let text = "# mine\n[doctor]\n\n[general]\ngap = 4 # tight\n";
        fixture.write(Layer::Shared, text);
        assert_eq!(fixture.files.combine(text).unwrap().text, text);
        fixture.write(Layer::Host, "# nothing yet\n");
        assert_eq!(fixture.files.combine(text).unwrap().text, text);
    }

    #[test]
    fn a_broken_upper_file_is_left_out_and_never_written_over() {
        let fixture = Fixture::new("broken");
        fixture.write(Layer::Shared, "[general]\ngap = 4\n");
        fixture.write(Layer::Host, "[general\ngap = 9\n");
        let combined = fixture.files.combine(&fixture.text(Layer::Shared)).unwrap();
        assert_eq!(combined.problems.len(), 1);
        assert_eq!(combined.problems[0].0, fixture.files.host);
        assert_eq!(crate::config::Config::parse(&combined.text).unwrap().file.general.gap, 4.0);
        let error = fixture.files.read().unwrap_err();
        assert!(error.contains("hosts/laptop.toml"), "{error}");
        let mut doc = parse("[general]\ngap = 5\n").unwrap();
        doc["general"]["gap"] = toml_edit::value(6);
        assert!(fixture.files.write(&doc).is_err());
        assert_eq!(fixture.text(Layer::Host), "[general\ngap = 9\n");
        assert_eq!(fixture.text(Layer::Shared), "[general]\ngap = 4\n");
    }

    #[test]
    fn a_shared_setting_is_written_to_config_toml_alone() {
        let fixture = Fixture::new("shared");
        let text = "# mine\n[general]\ngap = 4 # tight\n\n[theme]\n# round\nradius = 3\n";
        fixture.write(Layer::Shared, text);
        fixture.change(|doc| doc["general"]["gap"] = toml_edit::value(8)).unwrap();
        // (A plain assignment, as here, drops the comment after the value.)
        assert_eq!(fixture.text(Layer::Shared), text.replace("gap = 4 # tight", "gap = 8"));
        assert!(!fixture.files.host.exists() && !fixture.files.secret.exists());
    }

    #[test]
    fn screens_are_written_to_the_host_file() {
        let fixture = Fixture::new("screens");
        fixture.write(
            Layer::Shared,
            "[general]\ngap = 4\n\n[outputs.\"*\"]\nscale = 1\n\n[binds]\n\"Super+Y\" = \"close\"\n",
        );
        fixture
            .change(|doc| {
                let mut screen = toml_edit::Table::new();
                screen["scale"] = toml_edit::value(2);
                doc["outputs"]["eDP-1"] = Item::Table(screen);
                let mut touch = toml_edit::Table::new();
                touch["output"] = toml_edit::value("eDP-1");
                doc["touchscreens"] = Item::Table(toml_edit::Table::new());
                doc["touchscreens"]["Panel"] = Item::Table(touch);
            })
            .unwrap();
        let host = fixture.text(Layer::Host);
        assert!(host.starts_with("# Settings for this computer only."), "{host}");
        assert!(host.contains("[outputs.eDP-1]\nscale = 2\n"), "{host}");
        assert!(host.contains("[touchscreens.Panel]\noutput = \"eDP-1\"\n"), "{host}");
        // The untouched entry stays shared, and nothing else moved.
        assert_eq!(
            fixture.text(Layer::Shared),
            "[general]\ngap = 4\n\n[outputs.\"*\"]\nscale = 1\n\n[binds]\n\"Super+Y\" = \"close\"\n"
        );
        let config = fixture.config().file;
        assert_eq!(config.outputs.len(), 2);
        assert_eq!(config.touchscreens["Panel"].output, "eDP-1");

        // A changed entry of config.toml moves; one taken out goes from both.
        fixture
            .change(|doc| {
                doc["outputs"]["*"]["scale"] = toml_edit::value(1.5);
                doc["touchscreens"].as_table_mut().unwrap().remove("Panel");
            })
            .unwrap();
        let (shared, host) = (fixture.text(Layer::Shared), fixture.text(Layer::Host));
        assert!(!shared.contains("outputs") && !shared.contains("touchscreens"), "{shared}");
        assert!(host.contains("[outputs.\"*\"]\nscale = 1.5\n") && !host.contains("Panel"), "{host}");
        assert_eq!(fixture.config().file.outputs["*"].scale, crate::scale::ScaleSetting::Fixed(1.5));
    }

    #[test]
    fn a_setting_goes_back_into_the_file_that_has_it() {
        let fixture = Fixture::new("owner");
        fixture.write(
            Layer::Shared,
            "[theme]\nradius = 3\nfont_size = 13\n\n[handoff]\npassphrase = \"old shared words\"\n",
        );
        fixture.write(Layer::Host, "# this laptop\n[theme]\n# small panel\nfont_size = 15\n");
        fixture
            .change(|doc| {
                doc["theme"]["font_size"] = toml_edit::value(16);
                doc["theme"]["radius"] = toml_edit::value(5);
            })
            .unwrap();
        assert_eq!(fixture.text(Layer::Host), "# this laptop\n[theme]\n# small panel\nfont_size = 16\n");
        assert_eq!(
            fixture.text(Layer::Shared),
            "[theme]\nradius = 5\nfont_size = 13\n\n[handoff]\npassphrase = \"old shared words\"\n",
            "an unchanged secret is left for the move at startup"
        );
        assert!(!fixture.files.secret.exists());
        // A secret, though, goes to the secrets file alone once it changes.
        fixture.change(|doc| doc["handoff"]["passphrase"] = toml_edit::value("new private words")).unwrap();
        assert_eq!(fixture.text(Layer::Shared), "[theme]\nradius = 5\nfont_size = 13\n");
        assert!(fixture.text(Layer::Secret).ends_with("[handoff]\npassphrase = \"new private words\"\n"));

        // Taken out in the document: out of both files.
        fixture.change(|doc| drop(doc["theme"].as_table_mut().unwrap().remove("font_size"))).unwrap();
        assert_eq!(fixture.text(Layer::Host), "# this laptop\n[theme]\n");
        assert_eq!(fixture.config().file.theme.font_size, crate::theme::ThemeFile::default().font_size);
    }

    #[test]
    fn a_new_passphrase_is_kept_private() {
        use std::os::unix::fs::PermissionsExt;
        let fixture = Fixture::new("secret");
        fixture.write(Layer::Shared, "[handoff]\nenabled = true\n");
        fixture.change(|doc| doc["handoff"]["passphrase"] = toml_edit::value("citizen calzone dazzler")).unwrap();
        assert_eq!(fixture.text(Layer::Shared), "[handoff]\nenabled = true\n");
        let secret = fixture.text(Layer::Secret);
        assert!(secret.ends_with("[handoff]\npassphrase = \"citizen calzone dazzler\"\n"), "{secret}");
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&fixture.files.secret), 0o600);
        assert_eq!(mode(fixture.files.secret.parent().unwrap()), 0o700);
        assert_eq!(fixture.config().file.handoff.passphrase.as_deref(), Some("citizen calzone dazzler"));
        // Changed again: still there, and still private.
        fixture.change(|doc| doc["handoff"]["passphrase"] = toml_edit::value("other words entirely")).unwrap();
        assert!(fixture.text(Layer::Secret).contains("other words entirely"));
        assert_eq!(mode(&fixture.files.secret), 0o600);
        assert!(!fixture.text(Layer::Shared).contains("passphrase"));
    }

    fn mode(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn a_passphrase_in_config_toml_moves_to_the_secrets_file_once() {
        let fixture = Fixture::new("move");
        assert_eq!(fixture.move_shared(), SecretMove::Nothing, "no config.toml");
        let text = "# mine\n[general]\ngap = 4 # tight\n\n[doctor]\n\n# sharing\n[handoff]\nenabled = true\n# three words\npassphrase = \"citizen calzone dazzler\" # ours\nport = 24000\n";
        fixture.write(Layer::Shared, text);
        assert_eq!(fixture.move_shared(), SecretMove::Moved);
        // Only that line went: comments, order and old names stay.
        assert_eq!(
            fixture.text(Layer::Shared),
            text.replace("# three words\npassphrase = \"citizen calzone dazzler\" # ours\n", "")
        );
        let secret = fixture.text(Layer::Secret);
        assert!(secret.starts_with("# Settings to keep to this computer"), "{secret}");
        assert!(
            secret.ends_with("[handoff]\n# three words\npassphrase = \"citizen calzone dazzler\" # ours\n"),
            "{secret}"
        );
        assert_eq!(mode(&fixture.files.secret), 0o600);
        assert_eq!(mode(fixture.files.secret.parent().unwrap()), 0o700);
        let config = fixture.config().file;
        assert_eq!(config.handoff.passphrase.as_deref(), Some("citizen calzone dazzler"));
        assert!(config.handoff.enabled && config.handoff.port == 24000);
        assert!(fixture.describe(&SecretMove::Moved).contains("moved"));

        // Again: nothing to do, and nothing changes.
        let (shared, secret) = (fixture.text(Layer::Shared), fixture.text(Layer::Secret));
        assert_eq!(fixture.move_shared(), SecretMove::Nothing);
        assert_eq!((fixture.text(Layer::Shared), fixture.text(Layer::Secret)), (shared, secret));
    }

    #[test]
    fn a_section_left_empty_by_the_move_goes_with_it() {
        let fixture = Fixture::new("move-empty");
        fixture.write(Layer::Shared, "[general]\ngap = 4\n\n[handoff]\npassphrase = \"citizen calzone dazzler\"\n");
        fixture.write(Layer::Secret, "[theme]\nradius = 3\n");
        assert_eq!(fixture.move_shared(), SecretMove::Moved);
        assert_eq!(fixture.text(Layer::Shared), "[general]\ngap = 4\n");
        // What the secrets file had stays, without a header put on top.
        assert_eq!(
            fixture.text(Layer::Secret),
            "[theme]\nradius = 3\n\n[handoff]\npassphrase = \"citizen calzone dazzler\"\n"
        );
        assert_eq!(mode(&fixture.files.secret), 0o600);
    }

    #[test]
    fn an_interrupted_move_is_finished() {
        let fixture = Fixture::new("move-again");
        // The secrets file was written, config.toml not yet.
        fixture.write(Layer::Shared, "[handoff]\nenabled = true\npassphrase = \"citizen calzone dazzler\"\n");
        let secret = "[handoff]\npassphrase = \"citizen calzone dazzler\"\n";
        fixture.write(Layer::Secret, secret);
        assert_eq!(fixture.move_shared(), SecretMove::Moved);
        assert_eq!(fixture.text(Layer::Shared), "[handoff]\nenabled = true\n");
        assert_eq!(fixture.text(Layer::Secret), secret);
    }

    #[test]
    fn a_passphrase_in_the_secrets_file_is_never_replaced() {
        let fixture = Fixture::new("move-differs");
        let shared = "[handoff]\npassphrase = \"old shared words\"\n";
        let secret = "[handoff]\npassphrase = \"this computer's words\"\n";
        fixture.write(Layer::Shared, shared);
        fixture.write(Layer::Secret, secret);
        let result = fixture.move_shared();
        assert_eq!(result, SecretMove::Differs);
        assert!(result.needs_attention());
        assert_eq!((fixture.text(Layer::Shared).as_str(), fixture.text(Layer::Secret).as_str()), (shared, secret));
        assert_eq!(fixture.config().file.handoff.passphrase.as_deref(), Some("this computer's words"));
    }

    #[test]
    fn a_linked_config_keeps_its_passphrase_and_the_secrets_file_gets_a_copy() {
        let fixture = Fixture::new("move-link");
        let text = "[handoff]\npassphrase = \"citizen calzone dazzler\"\n";
        let target = fixture.root.join("dotfiles/config.toml");
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::write(&target, text).unwrap();
        std::fs::create_dir_all(fixture.files.shared.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&target, &fixture.files.shared).unwrap();
        let result = fixture.move_shared();
        assert!(matches!(result, SecretMove::Left(_)), "{result:?}");
        assert!(fixture.describe(&result).contains("is a link"));
        assert_eq!(std::fs::read_to_string(&target).unwrap(), text);
        assert!(std::fs::symlink_metadata(&fixture.files.shared).unwrap().file_type().is_symlink());
        assert!(fixture.text(Layer::Secret).contains("citizen calzone dazzler"));
        assert_eq!(mode(&fixture.files.secret), 0o600);
        // And on every later start, with nothing written.
        let secret = fixture.text(Layer::Secret);
        assert!(matches!(fixture.move_shared(), SecretMove::Left(_)));
        assert_eq!(fixture.text(Layer::Secret), secret);
    }

    #[test]
    fn a_read_only_config_keeps_its_passphrase() {
        use std::os::unix::fs::PermissionsExt;
        let fixture = Fixture::new("move-readonly");
        let text = "[handoff]\npassphrase = \"citizen calzone dazzler\"\n";
        fixture.write(Layer::Shared, text);
        // Its folder can be written, so a rename could replace it: the
        // file's own permission says it is not to be changed, also to root.
        std::fs::set_permissions(&fixture.files.shared, std::fs::Permissions::from_mode(0o444)).unwrap();
        let result = fixture.move_shared();
        assert_eq!(result, SecretMove::Left("it is read-only".into()));
        assert!(fixture.describe(&result).contains("read-only"));
        assert_eq!(fixture.text(Layer::Shared), text);
        assert_eq!(mode(&fixture.files.shared), 0o444, "the same file, untouched");
        assert!(fixture.text(Layer::Secret).contains("citizen calzone dazzler"));
        assert_eq!(fixture.config().file.handoff.passphrase.as_deref(), Some("citizen calzone dazzler"));
    }

    #[test]
    fn a_config_whose_replacement_cannot_be_written_keeps_its_passphrase() {
        let fixture = Fixture::new("move-blocked");
        let text = "[handoff]\npassphrase = \"citizen calzone dazzler\"\n";
        fixture.write(Layer::Shared, text);
        // The temporary file's place is taken by a folder, as a full disk
        // or a folder without write permission would stop it.
        std::fs::create_dir_all(fixture.files.shared.with_extension("toml.new").join("in-the-way")).unwrap();
        let result = fixture.move_shared();
        assert!(matches!(result, SecretMove::Left(_)), "{result:?}");
        assert!(fixture.describe(&result).contains("could not be written"));
        assert_eq!(fixture.text(Layer::Shared), text);
        assert!(fixture.text(Layer::Secret).contains("citizen calzone dazzler"));
    }

    #[test]
    fn a_secret_in_the_host_file_moves_too() {
        let fixture = Fixture::new("move-host");
        fixture.write(Layer::Shared, "[handoff]\nenabled = true\npassphrase = \"old shared words\"\n");
        fixture.write(Layer::Host, "# desk\n[handoff]\nname = \"desk\"\npassphrase = \"host words here\"\n");
        let moves = fixture.files.move_secrets();
        // The host file's, in effect, moves; config.toml's differs and stays.
        assert_eq!(
            moves,
            [
                (Layer::Host, "handoff.passphrase".to_string(), SecretMove::Moved),
                (Layer::Shared, "handoff.passphrase".to_string(), SecretMove::Differs)
            ]
        );
        assert_eq!(fixture.text(Layer::Host), "# desk\n[handoff]\nname = \"desk\"\n");
        assert!(fixture.text(Layer::Secret).contains("host words here"));
        assert_eq!(fixture.config().file.handoff.passphrase.as_deref(), Some("host words here"));
        let line = moves[0].2.describe(&moves[0].1, &fixture.files.host, &fixture.files.secret).unwrap();
        assert!(line.contains("hosts/laptop.toml") && !line.contains("words"), "{line}");
    }

    #[test]
    fn a_secret_is_only_ever_written_to_the_secrets_file() {
        let fixture = Fixture::new("secret-routing");
        fixture.write(Layer::Shared, "[handoff]\nenabled = true\n");
        // Put in the host file by hand, before the move at startup.
        fixture.write(Layer::Host, "[handoff]\npassphrase = \"host words here\"\n");
        fixture.change(|doc| doc["handoff"]["passphrase"] = toml_edit::value("new private words")).unwrap();
        assert!(!fixture.text(Layer::Host).contains("passphrase"), "{}", fixture.text(Layer::Host));
        assert!(fixture.text(Layer::Secret).contains("new private words"));
        // The Wizard writing one into config.toml or the host file is refused.
        let error =
            fixture.files.check(&fixture.files.shared, "[handoff]\npassphrase = \"agent words\"\n").unwrap_err();
        assert!(error.contains("secret") && !error.contains("agent words"), "{error}");
        assert!(fixture.files.check(&fixture.files.host, "[handoff]\npassphrase = \"agent words\"\n").is_err());
        assert!(fixture.files.check(&fixture.files.shared, "[handoff]\nenabled = false\n").is_ok());
        // Repairing a config.toml that is not TOML takes the secret along.
        fixture.write(Layer::Shared, "[handoff\nenabled = true\n");
        std::fs::remove_file(&fixture.files.secret).unwrap();
        let repaired = parse("[handoff]\nenabled = true\npassphrase = \"repaired words\"\n").unwrap();
        fixture.files.write(&repaired).unwrap();
        assert_eq!(fixture.text(Layer::Shared), "[handoff]\nenabled = true\n");
        assert!(fixture.text(Layer::Secret).contains("repaired words"));
        assert_eq!(mode(&fixture.files.secret), 0o600);
    }

    #[test]
    fn a_broken_secrets_file_is_never_quoted() {
        let fixture = Fixture::new("quote");
        fixture.write(Layer::Shared, "[general]\ngap = 4\n");
        fixture.write(Layer::Secret, "[handoff]\npassphrase = \"private words here\" stray\n");
        let combined = fixture.files.combine(&fixture.text(Layer::Shared)).unwrap();
        assert_eq!(combined.problems.len(), 1);
        let (path, message) = &combined.problems[0];
        assert_eq!(path, &fixture.files.secret);
        assert!(message.contains("line 2") && !message.contains("words"), "{message}");
        for error in [
            fixture.files.read().unwrap_err(),
            fixture.files.check(&fixture.files.secret, &fixture.text(Layer::Secret)).unwrap_err(),
            fixture.change(|doc| doc["general"]["gap"] = toml_edit::value(5)).unwrap_err(),
        ] {
            assert!(!error.contains("words") && !error.contains("stray"), "{error}");
        }
        // Nor a line of config.toml that holds a secret.
        let error = parse("[handoff]\npassphrase = \"private words here\" stray\n").unwrap_err();
        assert!(error.contains("line 2") && !error.contains("words"), "{error}");
        // Other lines of config.toml are quoted, to be fixed.
        assert!(parse("[general]\ngap = 4 stray\n").unwrap_err().contains("gap = 4 stray"));
    }

    #[test]
    fn a_secret_that_is_not_text_is_left_out_unquoted() {
        let fixture = Fixture::new("not-text");
        fixture.write(Layer::Shared, "[general]\ngap = 4\n");
        fixture.write(Layer::Secret, "[handoff]\npassphrase = 918273645\n\n[general]\npasphrase = \"typo words\"\n");
        let combined = fixture.files.combine(&fixture.text(Layer::Shared)).unwrap();
        assert!(combined.problems.iter().any(|(_, message)| message.contains("must be text")));
        let all = format!("{:?}", combined.problems);
        assert!(!all.contains("918273645"), "{all}");
        let (_, problems) = crate::config::Config::parse_lenient(&combined.text).unwrap();
        let named = combined.redactor.apply(&crate::config::describe(&problems));
        assert!(named.contains("general.pasphrase") && !named.contains("typo words"), "{named}");
        let error = fixture.change(|doc| doc["general"]["gap"] = toml_edit::value(5)).unwrap_err();
        assert!(!error.contains("typo words") && !error.contains("918273645"), "{error}");
    }

    #[test]
    fn settings_editors_show_no_secret_and_keep_it() {
        let text = "[general]\ngap = 4\n\n# sharing\n[handoff]\nenabled = true\npassphrase = \"private words\"\n";
        let shown = hide_secrets(text);
        assert_eq!(shown, "[general]\ngap = 4\n\n# sharing\n[handoff]\nenabled = true\n");
        let edited = shown.replace("gap = 4", "gap = 6");
        let back = restore_secrets(&edited, text);
        assert_eq!(back, text.replace("gap = 4", "gap = 6"));
        // A passphrase typed into the editor is the one kept.
        let typed = format!("{edited}passphrase = \"typed words\"\n");
        assert_eq!(restore_secrets(&typed, text), typed);
        // A section that held nothing else goes, and comes back.
        let alone = "[general]\ngap = 4\n\n[handoff]\npassphrase = \"private words\"\n";
        assert_eq!(hide_secrets(alone), "[general]\ngap = 4\n");
        let back = restore_secrets(&hide_secrets(alone), alone);
        assert_eq!(parse(&back).unwrap()["handoff"]["passphrase"].as_str(), Some("private words"));
    }

    #[test]
    fn a_broken_shared_section_leaves_the_host_settings_in_it() {
        let fixture = Fixture::new("mixed");
        fixture.write(Layer::Shared, "theme = false\n\n[general]\ngap = 4\n");
        fixture.write(Layer::Host, "[theme]\nfont_size = 15\n");
        let combined = fixture.files.combine(&fixture.text(Layer::Shared)).unwrap();
        assert_eq!(combined.problems, [(fixture.files.shared.clone(), "theme: left out, it is not a table".into())]);
        let config = crate::config::Config::parse(&combined.text).unwrap().file;
        assert_eq!((config.theme.font_size, config.general.gap), (15.0, 4.0));
        // And the other way round: a host file's mistake does not cost
        // config.toml's section.
        fixture.write(Layer::Shared, "[theme]\nfont_size = 13\n");
        fixture.write(Layer::Host, "theme = false\n");
        let combined = fixture.files.combine(&fixture.text(Layer::Shared)).unwrap();
        assert_eq!(combined.problems, [(fixture.files.host.clone(), "theme: left out, it is not a table".into())]);
        assert_eq!(crate::config::Config::parse(&combined.text).unwrap().file.theme.font_size, 13.0);
    }

    #[test]
    fn a_broken_secrets_file_stops_the_move() {
        let fixture = Fixture::new("move-broken");
        let text = "[handoff]\npassphrase = \"citizen calzone dazzler\"\n";
        fixture.write(Layer::Shared, text);
        fixture.write(Layer::Secret, "[handoff\n");
        assert!(matches!(fixture.move_shared(), SecretMove::Failed(_)));
        assert_eq!((fixture.text(Layer::Shared).as_str(), fixture.text(Layer::Secret).as_str()), (text, "[handoff\n"));
        // A config.toml that is not TOML is left to be repaired.
        fixture.write(Layer::Shared, "[handoff\npassphrase = \"x\"\n");
        assert_eq!(fixture.move_shared(), SecretMove::Nothing);
    }

    #[test]
    fn nothing_is_written_when_the_result_would_not_load() {
        let fixture = Fixture::new("invalid");
        fixture.write(Layer::Shared, "[general]\ngap = 4\n");
        fixture.write(Layer::Host, "[theme]\nradius = 3\n");
        let error = fixture.change(|doc| doc["theme"]["radius"] = toml_edit::value("big")).unwrap_err();
        assert!(error.contains("invalid"), "{error}");
        assert_eq!(fixture.text(Layer::Host), "[theme]\nradius = 3\n");
        assert!(fixture.files.check(&fixture.files.host, "[theme]\nradius = \"big\"\n").is_err());
        assert!(fixture.files.check(&fixture.files.host, "[theme]\nradius = 4\n").is_ok());
        assert!(fixture.files.check(&fixture.files.shared, "[general]\nbogus = 1\n").is_err());
        assert!(fixture.files.check(Path::new("/elsewhere/config.toml"), "not toml [").is_ok());
    }

    #[test]
    fn repairing_a_config_that_is_not_toml_leaves_the_other_files() {
        let fixture = Fixture::new("repair");
        fixture.write(Layer::Shared, "[general\ngap = 4\n");
        fixture.write(Layer::Host, "[theme]\nradius = 3\n");
        fixture.files.write(&parse("[general]\ngap = 4\n").unwrap()).unwrap();
        assert_eq!(fixture.text(Layer::Shared), "[general]\ngap = 4\n");
        assert_eq!(fixture.text(Layer::Host), "[theme]\nradius = 3\n");
    }

    #[test]
    fn a_missing_config_is_written_with_the_defaults() {
        let fixture = Fixture::new("missing");
        fixture.change(|doc| doc["general"]["gap"] = toml_edit::value(8)).unwrap();
        let shared = fixture.text(Layer::Shared);
        assert!(shared.starts_with("# Tileception configuration.") && shared.contains("\ngap = 8\n"), "{shared}");
        assert!(!fixture.files.host.exists());
    }

    #[test]
    fn whole_lists_and_tables_of_tables_keep_their_file() {
        let fixture = Fixture::new("lists");
        fixture.write(
            Layer::Shared,
            "[[rules]]\napp_id = \"one\"\nfloat = true\n\n[plugins.weather]\ncommand = \"weather\"\n",
        );
        fixture.write(Layer::Host, "[[rules]]\napp_id = \"host\"\nfloat = false\n\n[plugins.weather]\ncommand = \"weather-here\"\n\n[plugins.weather.bar]\n");
        let config = fixture.config().file;
        assert_eq!(config.rules.len(), 1, "the host's list replaces the shared one");
        assert_eq!(config.plugins["weather"].command.as_deref(), Some("weather-here"));
        assert!(config.plugins["weather"].in_bar());
        // An unrelated change leaves both files' entries where they were.
        let (shared, host) = (fixture.text(Layer::Shared), fixture.text(Layer::Host));
        fixture
            .change(|doc| {
                doc["general"] = Item::Table(toml_edit::Table::new());
                doc["general"]["gap"] = toml_edit::value(8);
            })
            .unwrap();
        assert_eq!(fixture.text(Layer::Host), host);
        assert_eq!(fixture.text(Layer::Shared), format!("{shared}\n[general]\ngap = 8\n"));
    }
}
