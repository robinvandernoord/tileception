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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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

/// The file Tileception writes a setting to when no file has it yet.
/// Screens and touchscreens are this computer's hardware, as are the name
/// it shows to other computers and the addresses it finds them at.
pub fn home_layer(section: &str, name: Option<&str>) -> Layer {
    match (section, name) {
        ("outputs" | "touchscreens", _) | ("handoff", Some("name" | "peers")) => Layer::Host,
        ("handoff", Some("passphrase")) => Layer::Secret,
        _ => Layer::Shared,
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
        let mut problems = Vec::new();
        let mut upper = |path: &Path| match read_upper(path) {
            Ok(doc) => doc,
            Err(error) => {
                problems.push((path.to_path_buf(), error));
                DocumentMut::new()
            }
        };
        let (host, secret) = (upper(&self.host), upper(&self.secret));
        if host.is_empty() && secret.is_empty() {
            // Nothing to lay over it: the file exactly as it is written.
            return Ok(Combined { text: shared_text.to_string(), problems });
        }
        let shared = parse(shared_text)?;
        Ok(Combined { text: Docs { shared, host, secret }.combined().to_string(), problems })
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
        read_upper(path).map_err(|error| format!("{}: {error}", path.display()))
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
        *docs.layer_mut(layer) = parse(content)?;
        crate::config::Config::parse(&docs.combined().to_string()).map(|_| ())
    }

    /// Writes a changed document: each setting goes back into the file it
    /// came from, and a new one into the file `home_layer` gives. Only
    /// files whose text changed are written, each through a temporary file,
    /// the upper ones first. Nothing is written when the result would not
    /// load.
    pub fn write(&self, after: &DocumentMut) -> Result<(), String> {
        crate::config::Config::parse(&after.to_string())
            .map_err(|error| format!("not changed, the result would be invalid: {error}"))?;
        let shared_text = match std::fs::read_to_string(&self.shared) {
            Ok(text) => Some(text),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(format!("{}: {error}", self.shared.display())),
        };
        let Ok(shared) = parse(shared_text.as_deref().unwrap_or(crate::config::DEFAULT)) else {
            // A config.toml that is not TOML is being repaired: `after` is
            // that file alone, and the other files stay as they are.
            let docs = Docs {
                shared: after.clone(),
                host: self.read_upper(Layer::Host)?,
                secret: self.read_upper(Layer::Secret)?,
            };
            crate::config::Config::parse(&docs.combined().to_string())
                .map_err(|error| format!("not changed, the result would be invalid: {error}"))?;
            return write_file(&self.shared, &after.to_string(), false);
        };
        let old = Docs { shared, host: self.read_upper(Layer::Host)?, secret: self.read_upper(Layer::Secret)? };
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
        crate::config::Config::parse(&docs.combined().to_string())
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

/// What `Files::move_passphrase` did with a handoff passphrase in
/// `config.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PassphraseMove {
    /// `config.toml` has none.
    Nothing,
    /// It is in the secrets file now and gone from `config.toml`.
    Moved,
    /// It is in the secrets file, and `config.toml` still has it, because
    /// of this: the file is a link, or could not be written.
    Left(String),
    /// The secrets file has another one, which is used; `config.toml` is
    /// left alone.
    Differs,
    /// Nothing changed: a file could not be read or written.
    Failed(String),
}

impl PassphraseMove {
    /// One line for the log, when there is something to say.
    pub fn describe(&self, files: &Files) -> Option<String> {
        let (shared, secret) = (files.shared.display(), files.secret.display());
        match self {
            PassphraseMove::Nothing => None,
            PassphraseMove::Moved => Some(format!("moved the handoff passphrase from {shared} to {secret}")),
            PassphraseMove::Left(why) => Some(format!(
                "the handoff passphrase is kept in {secret}, but is still in {shared} too, because {why}: \
                 remove the passphrase line there"
            )),
            PassphraseMove::Differs => Some(format!(
                "{shared} and {secret} hold different handoff passphrases; the one in {secret} is used: \
                 remove the passphrase line from {shared}, or put the right one in {secret}"
            )),
            PassphraseMove::Failed(error) => Some(format!(
                "could not move the handoff passphrase from {shared} to {secret} ({error}); it is still used from {shared}"
            )),
        }
    }

    /// Whether the user has something to do or to know is wrong.
    pub fn needs_attention(&self) -> bool {
        matches!(self, PassphraseMove::Left(_) | PassphraseMove::Differs | PassphraseMove::Failed(_))
    }
}

impl Files {
    /// Moves a handoff passphrase from `config.toml`, which may be shared
    /// between computers, to the secrets file. Safe to run at every start:
    /// the secrets file is written first, and only then is the line taken
    /// out of `config.toml`, whose other lines and comments stay as they
    /// are. A passphrase already in the secrets file is never replaced. A
    /// `config.toml` that is a link is not rewritten, as that would put a
    /// file in place of the link.
    pub fn move_passphrase(&self) -> PassphraseMove {
        const SETTING: (&str, &str) = ("handoff", "passphrase");
        let Ok(text) = std::fs::read_to_string(&self.shared) else { return PassphraseMove::Nothing };
        // As written: old names in the file stay until something else changes it.
        let Ok(mut shared) = text.parse::<DocumentMut>() else { return PassphraseMove::Nothing };
        let setting: Setting = (SETTING.0.into(), Some(SETTING.1.into()));
        let Some(found) = item(&shared, &setting).cloned() else { return PassphraseMove::Nothing };
        let mut secret = match self.read_upper(Layer::Secret) {
            Ok(secret) => secret,
            Err(error) => return PassphraseMove::Failed(error),
        };
        match item(&secret, &setting) {
            Some(kept) if kept.as_str() != found.as_str() => return PassphraseMove::Differs,
            // An earlier move got this far.
            Some(_) => {}
            None => {
                let written = put(&mut secret, &setting, key(&shared, &setting), found)
                    .and_then(|()| write_file(&self.secret, &with_header(&self.secret, SECRET_HEADER, &secret), true));
                if let Err(error) = written {
                    return PassphraseMove::Failed(error);
                }
            }
        }
        let linked =
            |path: &Path| std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_symlink());
        if linked(&self.shared) || self.shared.parent().is_some_and(linked) {
            return PassphraseMove::Left("it is a link, perhaps into a folder shared with other computers".into());
        }
        remove(&mut shared, &setting);
        // A section left with nothing in it goes, unless a comment is on it.
        let bare = shared.get(SETTING.0).and_then(Item::as_table).is_some_and(|table| {
            table.is_empty()
                && !table.decor().prefix().and_then(|prefix| prefix.as_str()).is_some_and(|text| text.contains('#'))
        });
        if bare {
            shared.remove(SETTING.0);
        }
        match write_file(&self.shared, &shared.to_string(), false) {
            Ok(()) => PassphraseMove::Moved,
            Err(error) => PassphraseMove::Left(format!("it could not be written ({error})")),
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
        let mut doc = self.shared.clone();
        for upper in [&self.host, &self.secret] {
            for setting in settings(upper) {
                let Some(mut item) = item(upper, &setting).cloned() else { continue };
                place_at_end(&mut item);
                // A section that is not a table is left for validation to report.
                let _ = put(&mut doc, &setting, key(upper, &setting), item);
            }
        }
        doc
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
                // to its file once its value changes. A secret that
                // config.toml still has stays there: `move_passphrase`
                // takes it out at startup, and where that could not be
                // done a change of value should not do it either.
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

/// A file above `config.toml`: empty when it is missing.
fn read_upper(path: &Path) -> Result<DocumentMut, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => parse(&text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(DocumentMut::new()),
        Err(error) => Err(error.to_string()),
    }
}

/// A config text as a document, with old names given their current ones.
pub(crate) fn parse(text: &str) -> Result<DocumentMut, String> {
    let mut doc: DocumentMut = text.parse().map_err(|error| format!("{error}"))?;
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
                // Already in config.toml: it stays there until moved by hand.
                doc["handoff"]["passphrase"] = toml_edit::value("new shared words");
            })
            .unwrap();
        assert_eq!(fixture.text(Layer::Host), "# this laptop\n[theme]\n# small panel\nfont_size = 16\n");
        assert_eq!(
            fixture.text(Layer::Shared),
            "[theme]\nradius = 5\nfont_size = 13\n\n[handoff]\npassphrase = \"new shared words\"\n"
        );
        assert!(!fixture.files.secret.exists());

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
        assert_eq!(fixture.files.move_passphrase(), PassphraseMove::Nothing, "no config.toml");
        let text = "# mine\n[general]\ngap = 4 # tight\n\n[doctor]\n\n# sharing\n[handoff]\nenabled = true\n# three words\npassphrase = \"citizen calzone dazzler\" # ours\nport = 24000\n";
        fixture.write(Layer::Shared, text);
        assert_eq!(fixture.files.move_passphrase(), PassphraseMove::Moved);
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
        assert!(PassphraseMove::Moved.describe(&fixture.files).unwrap().contains("moved"));

        // Again: nothing to do, and nothing changes.
        let (shared, secret) = (fixture.text(Layer::Shared), fixture.text(Layer::Secret));
        assert_eq!(fixture.files.move_passphrase(), PassphraseMove::Nothing);
        assert_eq!((fixture.text(Layer::Shared), fixture.text(Layer::Secret)), (shared, secret));
    }

    #[test]
    fn a_section_left_empty_by_the_move_goes_with_it() {
        let fixture = Fixture::new("move-empty");
        fixture.write(Layer::Shared, "[general]\ngap = 4\n\n[handoff]\npassphrase = \"citizen calzone dazzler\"\n");
        fixture.write(Layer::Secret, "[theme]\nradius = 3\n");
        assert_eq!(fixture.files.move_passphrase(), PassphraseMove::Moved);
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
        assert_eq!(fixture.files.move_passphrase(), PassphraseMove::Moved);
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
        let result = fixture.files.move_passphrase();
        assert_eq!(result, PassphraseMove::Differs);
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
        let result = fixture.files.move_passphrase();
        assert!(matches!(result, PassphraseMove::Left(_)), "{result:?}");
        assert!(result.describe(&fixture.files).unwrap().contains("is a link"));
        assert_eq!(std::fs::read_to_string(&target).unwrap(), text);
        assert!(std::fs::symlink_metadata(&fixture.files.shared).unwrap().file_type().is_symlink());
        assert!(fixture.text(Layer::Secret).contains("citizen calzone dazzler"));
        assert_eq!(mode(&fixture.files.secret), 0o600);
        // And on every later start, with nothing written.
        let secret = fixture.text(Layer::Secret);
        assert!(matches!(fixture.files.move_passphrase(), PassphraseMove::Left(_)));
        assert_eq!(fixture.text(Layer::Secret), secret);
    }

    #[test]
    fn a_config_that_cannot_be_written_keeps_its_passphrase() {
        let fixture = Fixture::new("move-readonly");
        let text = "[handoff]\npassphrase = \"citizen calzone dazzler\"\n";
        fixture.write(Layer::Shared, text);
        // The temporary file's place is taken by a folder: no write gets
        // through, whoever runs the test.
        std::fs::create_dir_all(fixture.files.shared.with_extension("toml.new").join("in-the-way")).unwrap();
        let result = fixture.files.move_passphrase();
        assert!(matches!(result, PassphraseMove::Left(_)), "{result:?}");
        assert!(result.describe(&fixture.files).unwrap().contains("could not be written"));
        assert_eq!(fixture.text(Layer::Shared), text);
        assert!(fixture.text(Layer::Secret).contains("citizen calzone dazzler"));
        assert_eq!(fixture.config().file.handoff.passphrase.as_deref(), Some("citizen calzone dazzler"));
    }

    #[test]
    fn a_broken_secrets_file_stops_the_move() {
        let fixture = Fixture::new("move-broken");
        let text = "[handoff]\npassphrase = \"citizen calzone dazzler\"\n";
        fixture.write(Layer::Shared, text);
        fixture.write(Layer::Secret, "[handoff\n");
        assert!(matches!(fixture.files.move_passphrase(), PassphraseMove::Failed(_)));
        assert_eq!((fixture.text(Layer::Shared).as_str(), fixture.text(Layer::Secret).as_str()), (text, "[handoff\n"));
        // A config.toml that is not TOML is left to be repaired.
        fixture.write(Layer::Shared, "[handoff\npassphrase = \"x\"\n");
        assert_eq!(fixture.files.move_passphrase(), PassphraseMove::Nothing);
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
