//! The Plugins page: every plugin Tileception found, bundled or installed,
//! with a switch that turns it on or off. A plugin's own page in Settings
//! shows only while it is on, so this is where one is switched on first.
//!
//! The switch writes `[plugins.<id>] enabled` to config.toml at once, as
//! choosing a dashboard plugin does, outside the draft: the plugins reload
//! with the config.

use super::*;

/// The page's title, as it appears in [`CATEGORIES`].
pub(super) const TITLE: &str = "Plugins";

const ROW: f64 = 60.;
const HEADING: f64 = 24.;
const BUTTON_W: f64 = 96.;

/// The page's index in [`CATEGORIES`].
pub(super) fn plugins_page() -> usize {
    CATEGORIES.iter().position(|category| category.title == TITLE).expect("Plugins is a page")
}

/// A plugin as the page lists it.
pub(super) struct Entry {
    pub plugin: String,
    pub name: String,
    pub detail: String,
    pub enabled: bool,
    /// Its own page in Settings, while it is on and offers one.
    pub page: Option<usize>,
}

/// Where the page's rows go, below its heading.
pub(super) struct PluginsFrame {
    pub card: Rect,
    /// Each plugin's row, switch and Settings button, by its place in the
    /// list.
    pub rows: Vec<(Rect, Rect, Option<Rect>, usize)>,
    pub height: f64,
}

impl PluginsFrame {
    pub(super) fn shift(&mut self, amount: f64) {
        self.card.y += amount;
        for (row, switch, open, _) in &mut self.rows {
            row.y += amount;
            switch.y += amount;
            if let Some(open) = open {
                open.y += amount;
            }
        }
    }

    pub(super) fn hits(&self) -> Vec<(Rect, Hit)> {
        let mut hits = Vec::new();
        for (_, switch, open, index) in &self.rows {
            hits.push((*switch, Hit::PluginOn(*index)));
            hits.extend(open.map(|open| (open, Hit::PluginOpen(*index))));
        }
        hits
    }
}

/// A plugin id as a name, for a plugin that does not run to say its own:
/// `tileception-odoo` reads Odoo.
fn name_from_id(plugin: &str) -> String {
    let words: Vec<String> = plugin
        .split(['-', '_'])
        .filter(|word| !word.is_empty())
        .map(|word| {
            let mut letters = word.chars();
            letters.next().map_or_else(String::new, |first| first.to_uppercase().chain(letters).collect())
        })
        .collect();
    words.join(" ")
}

impl Tileception {
    /// The plugins to list, by name.
    pub(super) fn settings_plugin_entries(&self) -> Vec<Entry> {
        let Some(host) = &self.plugins else { return Vec::new() };
        let mut entries: Vec<Entry> = host
            .listed()
            .iter()
            .map(|listed| {
                let name = host.display_name(&listed.plugin).unwrap_or_else(|| name_from_id(&listed.plugin));
                let detail = if listed.bundled {
                    "Part of Tileception".to_string()
                } else if let Some(source) = self.settings.plugin_sources.get(&listed.plugin) {
                    format!("Installed from {source}")
                } else {
                    "Added by hand".to_string()
                };
                let page = listed.enabled.then(|| self.settings_plugin_page_of(&listed.plugin)).flatten();
                Entry { plugin: listed.plugin.clone(), name, detail, enabled: listed.enabled, page }
            })
            .collect();
        entries.sort_by_key(|entry| entry.name.to_lowercase());
        entries
    }

    /// Notes where installed plugins came from, on arriving at the page.
    pub(super) fn settings_plugins_arrive(&mut self) {
        self.settings.plugin_sources = crate::plugin_install::Record::load()
            .plugins
            .into_iter()
            .map(|(plugin, installed)| (plugin, installed.source))
            .collect();
    }

    /// The page's card with its top left at (left, top).
    pub(super) fn settings_plugins_layout(&self, left: f64, top: f64, width: f64) -> PluginsFrame {
        let entries = self.settings_plugin_entries();
        let card = Rect::new(left, top + HEADING, width, entries.len().max(1) as f64 * ROW);
        let rows = entries
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                let row = Rect::new(card.x, card.y + index as f64 * ROW, card.w, ROW);
                let switch = Rect::new(row.right() - 58., row.y + (ROW - 22.) / 2., 40., 22.);
                let open =
                    entry.page.map(|_| Rect::new(switch.x - 16. - BUTTON_W, row.y + (ROW - 32.) / 2., BUTTON_W, 32.));
                (row, switch, open, index)
            })
            .collect();
        PluginsFrame { card, rows, height: HEADING + card.h }
    }

    /// Switches a plugin on or off in config.toml, or opens its page.
    pub(super) fn settings_plugins_activate(&mut self, hit: Hit) {
        let entries = self.settings_plugin_entries();
        match hit {
            Hit::PluginOn(index) => {
                let Some(entry) = entries.get(index) else { return };
                let path = crate::config::path();
                match crate::config_edit::set_plugin_enabled(&path, &entry.plugin, !entry.enabled) {
                    Ok(()) => {
                        let state = if entry.enabled { "off" } else { "on" };
                        self.settings.message = format!("Switched {} {state}.", entry.name);
                        self.settings.error = false;
                        // The watcher would too; at once, so the switch follows.
                        if let Err(error) = self.reload_config() {
                            self.settings.message = error;
                            self.settings.error = true;
                        }
                    }
                    Err(error) => {
                        self.settings.message = format!("{}: {error}", path.display());
                        self.settings.error = true;
                    }
                }
            }
            Hit::PluginOpen(index) => {
                if let Some(page) = entries.get(index).and_then(|entry| entry.page) {
                    self.open_settings_page(page);
                }
            }
            _ => {}
        }
    }

    pub(super) fn settings_draw_plugins_page(&self, painter: &mut Painter<'_>, frame: &PluginsFrame, pointer: Point) {
        let theme = &self.theme;
        let entries = self.settings_plugin_entries();
        painter.text(
            "INSTALLED PLUGINS",
            Rect::new(frame.card.x + 2., frame.card.y - 24., frame.card.w, 20.),
            Style::new(10., theme.muted).weight(600),
        );
        painter.shape(frame.card, Shape { border_width: 1., border: theme.border, ..Shape::filled(theme.surface, 8.) });
        if entries.is_empty() {
            painter.text(
                "No plugins yet. Type plugins add owner/repo in the launcher to install one.",
                Rect::new(frame.card.x + 18., frame.card.y, frame.card.w - 36., frame.card.h),
                Style::new(11., theme.muted),
            );
            return;
        }
        let last = frame.rows.len().saturating_sub(1);
        for (position, (row, switch, open, index)) in frame.rows.iter().enumerate() {
            let Some(entry) = entries.get(*index) else { continue };
            if position != last {
                painter.fill(Rect::new(row.x + 16., row.bottom() - 1., row.w - 32., 1.), theme.border, 0.);
            }
            let right = open.map_or(switch.x, |open| open.x) - 16.;
            let top = row.y + (ROW - 42.) / 2.;
            let colour = if entry.enabled { theme.text } else { theme.muted };
            painter.text(
                &entry.name,
                Rect::new(row.x + 18., top, right - row.x - 18., 21.),
                Style::new(12., colour).weight(500),
            );
            painter.text(
                &entry.detail,
                Rect::new(row.x + 18., top + 22., right - row.x - 18., 20.),
                Style::new(11., theme.muted),
            );
            crate::panel::draw_switch(painter, *switch, entry.enabled, false, true);
            if self.settings.focus == Some(Hit::PluginOn(*index)) {
                painter.shape(
                    switch.inset(-3.),
                    Shape { border_width: 1., border: theme.accent, radius: 14., ..Default::default() },
                );
            }
            if let Some(open) = open {
                let focused = self.settings.focus == Some(Hit::PluginOpen(*index));
                painter.button(*open, Button::new("Settings", Look::Plain).focused(focused), open.contains(pointer));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_read_as_names() {
        assert_eq!(name_from_id("home"), "Home");
        assert_eq!(name_from_id("odoo-chat_bot"), "Odoo Chat Bot");
        assert_eq!(name_from_id("2fas"), "2fas");
    }
}
