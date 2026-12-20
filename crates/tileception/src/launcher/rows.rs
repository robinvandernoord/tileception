//! Displays answers from plugins that handle queries without a prefix. It ranks source rows by use,
//! like apps. Built-in answers use the same row format and display options as plugins
//! ([`answer_row`]).

use std::{
    collections::HashMap,
    path::PathBuf,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use tileception_apps::Usage;

use super::{Entry, StoredUsage, quality};
use crate::{
    Tileception,
    answers::{Answer, Look},
    plugins::{Action, ActionKind, Row},
};

/// Deadline for inserting plugin answers to queries without a prefix. The launcher shows its own
/// results immediately and drops late answers to keep rows stable while users read them.
pub(super) const ANSWER_BUDGET: Duration = Duration::from_millis(100);

/// Consecutive late answers allowed before the launcher stops querying a plugin until plugins
/// reload.
const LATE_ANSWERS: u32 = 3;

/// Maximum answer rows across all plugins.
const MOST_ANSWERS: usize = 3;

/// Minimum query length for plugin answers.
const ANSWER_FROM: usize = 3;

/// Maximum number of ranked rows to track across all plugins.
const REMEMBERED_ROWS: usize = 500;

/// Latest query and its plugin answers.
#[derive(Default)]
pub(super) struct Answers {
    /// Generation and time of the latest query.
    asked: Option<(u64, Instant)>,
    /// Answer rows in plugin priority order.
    pub(super) rows: Vec<Entry>,
    /// Keeps stale answers visible until replacements arrive or the deadline passes. This prevents
    /// flicker on each keystroke. Stale rows cannot be selected.
    pub(super) stale: bool,
    /// Consecutive late answers by plugin.
    late: HashMap<String, u32>,
}

/// Checks whether a query is long enough for plugin answers. Excludes commands, character searches,
/// paths and plugin management.
fn wants_answers(text: &str) -> bool {
    text.chars().count() >= ANSWER_FROM
        && !text.starts_with([':', '>', '/', '~'])
        && !text.starts_with("plugin ")
        && !text.starts_with("plugins ")
}

impl Tileception {
    /// Sends the query to plugins with answers enabled unless a prefix selected a source. Keeps
    /// previous answers visible but marks them stale until replacements arrive.
    pub(super) fn ask_for_answers(&mut self) {
        let text = self.launcher.input.text.trim();
        let skipped: Vec<String> = self
            .launcher
            .answers
            .late
            .iter()
            .filter(|(_, late)| **late >= LATE_ANSWERS)
            .map(|(plugin, _)| plugin.clone())
            .collect();
        let asking = self.launcher.open
            && self.launcher.plugin_query.is_none()
            && self.launcher.pick.is_none()
            && self.launcher.details.is_none()
            && wants_answers(text);
        let generation = match &self.plugins {
            Some(plugins) if asking => plugins.answer(text, &skipped),
            Some(plugins) => {
                plugins.cancel(crate::plugins::Place::Answers);
                None
            }
            None => None,
        };
        let answers = &mut self.launcher.answers;
        let Some(generation) = generation else {
            answers.asked = None;
            answers.rows.clear();
            answers.stale = false;
            return;
        };
        answers.asked = Some((generation, Instant::now()));
        answers.stale = !answers.rows.is_empty();
        if answers.stale {
            let timer = smithay::reexports::calloop::timer::Timer::from_duration(ANSWER_BUDGET);
            let expiring = self.loop_handle.insert_source(timer, move |_, _, state| {
                state.answers_expired(generation);
                smithay::reexports::calloop::timer::TimeoutAction::Drop
            });
            if let Err(error) = expiring {
                tracing::warn!("could not start the launcher answer timer: {error}");
            }
        }
    }

    /// Clears stale answers when no plugin responds before the deadline.
    fn answers_expired(&mut self, generation: u64) {
        let answers = &mut self.launcher.answers;
        if answers.asked.map(|(asked, _)| asked) != Some(generation) || !answers.stale {
            return;
        }
        answers.rows.clear();
        answers.stale = false;
        self.launcher_rows_changed();
    }

    /// Inserts on-time answers above other results in plugin priority order.
    pub(super) fn plugin_answered(&mut self, generation: u64, plugin: String, result: Result<Vec<Row>, String>) {
        let Some((asked, when)) = self.launcher.answers.asked else { return };
        if !self.launcher.open || asked != generation {
            return;
        }
        let late = self.launcher.answers.late.entry(plugin.clone()).or_default();
        if when.elapsed() > ANSWER_BUDGET {
            *late += 1;
            if *late == LATE_ANSWERS {
                tracing::warn!(
                    "Paused launcher queries for plugin {plugin} after {LATE_ANSWERS} late answers in a row. Queries resume when plugins reload."
                );
            }
            return;
        }
        *late = 0;
        let rows = result.unwrap_or_else(|error| {
            tracing::debug!("Launcher answer from plugin {plugin} failed: {error}");
            Vec::new()
        });
        let order: Vec<String> = self.plugins.as_ref().map(|plugins| plugins.answerers.clone()).unwrap_or_default();
        let answers = &mut self.launcher.answers;
        if std::mem::take(&mut answers.stale) {
            answers.rows.clear();
        }
        answers.rows.retain(|entry| !matches!(entry, Entry::Plugin { plugin: answered, .. } if *answered == plugin));
        answers.rows.extend(rows.into_iter().map(|row| Entry::Plugin { plugin: plugin.clone(), row }));
        let rank = |entry: &Entry| match entry {
            Entry::Plugin { plugin, .. } => order.iter().position(|answerer| answerer == plugin).unwrap_or(usize::MAX),
            _ => usize::MAX,
        };
        answers.rows.sort_by_key(rank);
        answers.rows.truncate(MOST_ANSWERS);
        self.launcher_rows_changed();
    }

    /// Clears late-response counts when plugins reload.
    pub(super) fn answers_forgiven(&mut self) {
        self.launcher.answers.late.clear();
    }

    /// Checks whether to ignore Enter because the row is from a previous query.
    pub(super) fn stale_answer(&self, entry: &Entry) -> bool {
        self.launcher.answers.stale && self.launcher.answers.rows.contains(entry)
    }

    /// Preserves the selected row when results change. If the first row was selected, keeps the
    /// selection on the first row.
    fn launcher_rows_changed(&mut self) {
        let chosen = self.launcher.entries.get(self.launcher.selected).cloned();
        let untouched = self.launcher.selected == 0;
        self.launcher.entries = self.launcher_entries();
        let index = if untouched {
            0
        } else {
            chosen.and_then(|chosen| self.launcher.entries.iter().position(|entry| *entry == chosen)).unwrap_or(0)
        };
        self.launcher.selected = index.min(self.launcher.entries.len().saturating_sub(1));
        self.launcher.first = self.launcher.first.min(self.launcher.selected);
        self.schedule_render();
    }

    /// Checks whether the plugin enabled usage ranking.
    pub(super) fn ranked_source(&self, plugin: &str) -> bool {
        self.plugins
            .as_ref()
            .and_then(|plugins| plugins.routes.iter().find(|route| route.plugin_id == plugin))
            .is_some_and(|route| route.info.ranked)
    }

    /// Records a selection for a source ranked by use.
    pub(super) fn count_row_use(&mut self, plugin: &str, row: &Row) {
        let Some(key) =
            row.key.as_deref().filter(|_| self.ranked_source(plugin)).map(|row_id| usage_key(plugin, row_id))
        else {
            return;
        };
        let usage = &mut self.launcher.row_usage;
        let entry = usage.entry(key).or_insert(Usage { count: 0, last_used: UNIX_EPOCH });
        entry.count = entry.count.saturating_add(1);
        entry.last_used = SystemTime::now();
        forget_oldest(usage, REMEMBERED_ROWS);
        save_usage(usage, &row_usage_path(), "launcher row usage");
    }
}

/// Builds the usage key from the plugin and row IDs.
fn usage_key(plugin: &str, row_id: &str) -> String {
    format!("{plugin}/{row_id}")
}

/// Keeps the most recently used rows, up to `most`.
fn forget_oldest(usage: &mut HashMap<String, Usage>, most: usize) {
    if usage.len() <= most {
        return;
    }
    let mut by_age: Vec<(SystemTime, String)> = usage.iter().map(|(key, used)| (used.last_used, key.clone())).collect();
    by_age.sort();
    for (_, key) in by_age.into_iter().take(usage.len() - most) {
        usage.remove(&key);
    }
}

/// Ranks source rows like apps, by title match, frequency of use and most recent use. Ties keep the
/// plugin's order, including unused rows with the same match.
pub(super) fn ranked(mut rows: Vec<Row>, query: &str, plugin: &str, usage: &HashMap<String, Usage>) -> Vec<Row> {
    let query = query.trim().to_lowercase();
    let used = |row: &Row| row.key.as_deref().and_then(|row_id| usage.get(&usage_key(plugin, row_id)));
    rows.sort_by(|left, right| {
        let matched = |row: &Row| quality(&query, &row.title.to_lowercase()).unwrap_or(4);
        let (left_used, right_used) = (used(left), used(right));
        matched(left)
            .cmp(&matched(right))
            .then_with(|| right_used.map_or(0, |used| used.count).cmp(&left_used.map_or(0, |used| used.count)))
            .then_with(|| right_used.map(|used| used.last_used).cmp(&left_used.map(|used| used.last_used)))
    });
    rows
}

/// Reads usage counts stored by [`save_usage`].
pub(super) fn load_usage(path: &std::path::Path) -> HashMap<String, Usage> {
    let stored: HashMap<String, StoredUsage> =
        std::fs::read_to_string(path).ok().and_then(|text| toml::from_str(&text).ok()).unwrap_or_default();
    stored
        .into_iter()
        .map(|(key, value)| {
            (key, Usage { count: value.count, last_used: UNIX_EPOCH + Duration::from_secs(value.last_used) })
        })
        .collect()
}

/// Saves usage counts and uses `what` to identify them in a warning.
pub(super) fn save_usage(usage: &HashMap<String, Usage>, path: &std::path::Path, what: &str) {
    let stored: HashMap<_, _> = usage
        .iter()
        .map(|(key, used)| {
            let last_used = used.last_used.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
            (key.clone(), StoredUsage { count: used.count, last_used })
        })
        .collect();
    if let Ok(data) = toml::to_string(&stored)
        && let Some(parent) = path.parent()
        && let Err(error) = std::fs::create_dir_all(parent).and_then(|_| std::fs::write(path, data))
    {
        tracing::warn!("could not save {what}: {error}");
    }
}

/// Returns the plugin row usage path alongside the app usage file.
pub(super) fn row_usage_path() -> PathBuf {
    super::usage_path().with_file_name("launcher-row-usage.toml")
}

/// Builds a built-in answer row with a large title and a copy action on Enter. Uses a glyph for a
/// calculation, time or date, a swatch for a colour or a tile for a character.
pub(super) fn answer_row(answer: &Answer) -> Row {
    let copy = Action { title: "Copy".into(), kind: ActionKind::Copy { text: answer.copy.clone(), sensitive: false } };
    let mut row = Row {
        title: answer.title.clone(),
        detail: answer.detail.clone(),
        large: true,
        actions: vec![copy],
        ..Row::default()
    };
    match answer.look {
        Look::Sum => row.icon = Some("glyph:calculator".into()),
        Look::Clock => row.icon = Some("glyph:clock".into()),
        Look::Calendar => row.icon = Some("glyph:calendar".into()),
        Look::Colour([red, green, blue]) => row.swatch = Some(format!("#{red:02x}{green:02x}{blue:02x}")),
        Look::Character => {
            // The character is the tile; its name is the title.
            row.character = Some(answer.title.clone());
            row.title = answer.detail.clone();
            row.detail = String::new();
        }
    }
    row
}

/// Parses a row's `swatch` from `#rrggbb` into RGB channels.
pub(super) fn swatch(text: &str) -> Option<[u8; 3]> {
    let hex = text.strip_prefix('#')?;
    if hex.len() != 6 || !hex.is_ascii() {
        return None;
    }
    let part = |start: usize| u8::from_str_radix(&hex[start..start + 2], 16).ok();
    Some([part(0)?, part(2)?, part(4)?])
}

/// Maximum characters in a row's `character` tile.
const TILE_CHARACTERS: usize = 4;

/// Truncates a row's `character` to fit its tile.
pub(super) fn tile(text: &str) -> String {
    text.trim().chars().take(TILE_CHARACTERS).collect()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test assertions")]
mod tests {
    use super::*;

    fn row(row_id: Option<&str>, title: &str) -> Row {
        Row { key: row_id.map(str::to_string), title: title.into(), ..Row::default() }
    }

    #[test]
    fn ranks_rows_by_match_then_use() {
        let now = SystemTime::now();
        let usage = HashMap::from([
            ("notes/b".to_string(), Usage { count: 5, last_used: now }),
            ("notes/c".to_string(), Usage { count: 5, last_used: now - Duration::from_secs(60) }),
            ("other/a".to_string(), Usage { count: 50, last_used: now }),
        ]);
        let rows = vec![row(Some("a"), "Alpha"), row(None, "Beta"), row(Some("b"), "Bravo"), row(Some("c"), "Charlie")];
        let titles = |rows: Vec<Row>| rows.into_iter().map(|row| row.title).collect::<Vec<_>>();
        // With an empty query, rank by frequency, then recency. Ignore other plugins' counts and
        // preserve the order of the remaining rows.
        assert_eq!(titles(ranked(rows.clone(), "", "notes", &usage)), ["Bravo", "Charlie", "Alpha", "Beta"]);
        // Prefer a better title match regardless of usage.
        assert_eq!(titles(ranked(rows, "be", "notes", &usage)), ["Beta", "Bravo", "Charlie", "Alpha"]);
    }

    #[test]
    fn forgets_the_oldest_rows() {
        let now = SystemTime::now();
        let mut usage: HashMap<String, Usage> = (0..5u64)
            .map(|age| (format!("p/{age}"), Usage { count: 1, last_used: now - Duration::from_secs(age) }))
            .collect();
        forget_oldest(&mut usage, 3);
        let mut kept: Vec<&str> = usage.keys().map(String::as_str).collect();
        kept.sort_unstable();
        assert_eq!(kept, ["p/0", "p/1", "p/2"]);
    }

    #[test]
    fn answers_only_for_plain_text() {
        assert!(wants_answers("set a timer for 10 minutes"));
        assert!(wants_answers("tea"));
        for text in ["te", ":smile", "> ls", "/etc", "~/src", "plugins add a/b"] {
            assert!(!wants_answers(text), "{text}");
        }
    }

    #[test]
    fn answers_are_rows() {
        let answer =
            |title: &str, look| Answer { title: title.into(), detail: "about".into(), copy: "copied".into(), look };
        let colour = answer_row(&answer("#3366ff", Look::Colour([0x33, 0x66, 0xff])));
        assert_eq!(colour.swatch.as_deref(), Some("#3366ff"));
        assert_eq!(swatch(colour.swatch.as_deref().unwrap()), Some([0x33, 0x66, 0xff]));
        assert!(colour.large && colour.icon.is_none());
        assert!(matches!(&colour.actions[0].kind, ActionKind::Copy { text, .. } if text == "copied"));

        let character = answer_row(&answer("\u{b1}", Look::Character));
        assert_eq!((character.character.as_deref(), character.title.as_str()), (Some("\u{b1}"), "about"));
        assert!(character.detail.is_empty());
        assert_eq!(answer_row(&answer("4", Look::Sum)).icon.as_deref(), Some("glyph:calculator"));

        // Plugins can produce the same row format.
        let sent = crate::plugins::parse_rows(serde_json::json!({ "rows": [
            { "id": "red", "title": "Red", "swatch": "#ff0000", "large": true, "shortcut": "Super+R" },
            { "title": "Smile", "character": "\u{1f600}" },
        ]}))
        .unwrap();
        assert_eq!(sent[0].key.as_deref(), Some("red"));
        assert_eq!(sent[0].shortcut.as_deref(), Some("Super+R"));
        assert_eq!(swatch(sent[0].swatch.as_deref().unwrap()), Some([255, 0, 0]));
        assert_eq!(sent[1].character.as_deref(), Some("\u{1f600}"));
        for wrong in ["ff0000", "#ff00", "#gg0000", "#ff00000", "#\u{e9}e0000"] {
            assert_eq!(swatch(wrong), None, "{wrong}");
        }
        assert_eq!(tile(" abcdef "), "abcd");
    }
}
