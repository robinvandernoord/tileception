//! Native collection screens. The source item travels with each row so moving
//! or changing an entry retains comments rather than materialising defaults.

mod displays;
mod draw;
pub(super) use draw::draw_scrollbar;
pub(super) mod model;

use super::*;
use crate::{handoff::Link, launcher::Paste, text_input::TextInput};
use model::{Field, Form, Kind, Path, Row, Screen};
use tileception_handoff::PeerId;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Row(usize),
    Field(usize),
    /// One option of a choice shown as buttons.
    Choose(usize, usize),
    Add,
    Remove,
    Up,
    Down,
    AddValue,
    RemoveValue(usize),
    Pick(usize),
    Record,
    Identify,
    /// Full-edge crossing between screens, kept with the arrangement.
    Edges,
    Automatic,
    Reveal,
    Generate,
    Advanced,
    Search,
    Cancel,
    Back,
    Stage,
    Touchscreens,
    /// A button of a computer or browser on the Sharing page.
    Peer(PeerId, PeerAction),
}

/// What a button of a computer or browser on the Sharing page does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PeerAction {
    ShowScreen,
    HideScreen,
    /// The browser mirrors this screen instead of extending it.
    Mirror,
    Extend,
    /// The browser shares nothing until it is allowed again.
    Stop,
    /// Shares again with a browser stopped from here.
    Allow,
    /// Brings this machine's windows back from where they wait.
    BringBack,
    /// Unpairs a browser, on the second click.
    Forget,
}

/// A computer or browser on the Sharing page.
#[derive(PartialEq)]
struct PeerRow {
    peer: PeerId,
    name: String,
    status: String,
    actions: Vec<PeerAction>,
}

/// How many buttons each row has, which decides how tall it is.
fn button_counts(rows: &[PeerRow]) -> Vec<usize> {
    rows.iter().map(|row| row.actions.len()).collect()
}

struct Layout {
    panel: Rect,
    list: Rect,
    body: Rect,
    map: Option<Rect>,
    hits: Vec<(Rect, Action)>,
    fields: Vec<(Rect, Field)>,
    max_scroll: f64,
}

#[derive(Clone, PartialEq)]
enum PointerAction {
    Action(Action),
    Choose { field: usize, value: String },
    Search,
    Dismiss,
    Monitor(usize),
}

impl crate::ui::PointerAction for PointerAction {
    fn activate(&self, state: &mut Tileception, _: Rect, point: Point) {
        match self {
            Self::Action(action) => state.section_activate(*action),
            Self::Choose { field, value } => state.section_choose_value(*field, value),
            Self::Search => {}
            Self::Dismiss => {
                if let Some(screen) = &mut state.settings.section {
                    screen.menu = None;
                }
            }
            Self::Monitor(row) => {
                if let Some(area) = state.section_layout().map {
                    state.section_map_start(*row, point, area);
                }
            }
        }
        state.schedule_render();
    }
}

struct Menu {
    field: usize,
    options: Vec<(String, String)>,
    selected: usize,
    first: usize,
    /// How far the list is scrolled, in pixels of scrolling; `first` is
    /// its nearest row.
    scrolled: f64,
    filter: TextInput,
    picker: bool,
    icons: std::collections::BTreeMap<String, String>,
}

impl Tileception {
    /// Places the caret in the field that was pressed: a picker's filter,
    /// the search, or the value being edited. `extend` selects.
    pub(super) fn section_text_caret(&mut self, point: Point, extend: bool) {
        let layout = self.section_layout();
        let menu = self.section_menu_rect(&layout);
        let Some(screen) = self.settings.section.as_mut() else { return };
        let mut text = self.text.borrow_mut();
        let font = &self.theme.font;
        // As each is drawn in `section_draw`.
        if let Some(open) = screen.menu.as_mut() {
            if open.picker {
                let search = Rect::new(menu.x + 8., menu.y + 7., menu.w - 16., 30.);
                let x_pos = (point.x - search.x - 32.).max(0.) as f32;
                open.filter.click(&mut text, font, 12., (search.w - 44.) as f32, x_pos, extend);
            }
        } else if screen.searching {
            let Some((rect, _)) = layout.hits.iter().find(|(_, action)| *action == Action::Search) else { return };
            let x_pos = (point.x - rect.x - 10.).max(0.) as f32;
            screen.search.click(&mut text, font, 11., (rect.w - 20.) as f32, x_pos, extend);
        } else if let Some((field, input)) = &mut screen.edit {
            let Some((rect, _)) = layout
                .fields
                .iter()
                .find(|(_, candidate)| candidate.path == field.path && candidate.label == field.label)
            else {
                return;
            };
            let width = rect.w - draw::field_extra(field, screen.kind) - 24.;
            // A secret stays masked until it is revealed.
            input.secret = matches!(field.form, Form::Secret);
            input.hidden = input.secret && !screen.reveal;
            input.click_masked(
                &mut text,
                "*",
                font,
                12.,
                width as f32,
                (point.x - rect.x - 12.).max(0.) as f32,
                extend,
            );
        }
    }

    /// What is selected in the field the pointer was in, for a middle click.
    pub(super) fn section_selected_text(&self) -> Option<String> {
        let screen = self.settings.section.as_ref()?;
        match (&screen.menu, &screen.edit) {
            (Some(menu), _) => menu.filter.selected_text(),
            (None, _) if screen.searching => screen.search.selected_text(),
            (None, Some((_, input))) => input.selected_text(),
            (None, None) => None,
        }
    }

    pub(super) fn section_pointer_target(&self, point: Point) -> Option<interaction::Target> {
        use smithay::input::pointer::CursorIcon;
        let screen = self.settings.section.as_ref()?;
        let layout = self.section_layout();
        if let Some(menu) = &screen.menu {
            let rect = self.section_menu_rect(&layout);
            if rect.contains(point) {
                if point.y < rect.y + 44. && menu.picker {
                    return Some(interaction::Target::new(
                        Rect::new(rect.x, rect.y, rect.w, 44.),
                        PointerAction::Search,
                        CursorIcon::Text,
                    ));
                }
                let offset = ((point.y - rect.y - 44.) / 32.).floor();
                if offset >= 0. && menu.first + (offset as usize) < menu.filtered().len() {
                    return Some(interaction::Target::button(
                        Rect::new(rect.x, rect.y + 44. + offset * 32., rect.w, 32.),
                        PointerAction::Choose {
                            field: menu.field,
                            value: menu.filtered()[menu.first + offset as usize].1.to_string(),
                        },
                    ));
                }
            }
            return Some(interaction::Target::new(
                self.settings_frame().panel,
                PointerAction::Dismiss,
                CursorIcon::Default,
            ));
        }
        if !layout.panel.contains(point) {
            return self.settings_main_target(point);
        }
        if let Some(map) = layout.map
            && map.contains(point)
        {
            let equal = self.settings.draft[edges()].as_ref().and_then(toml::Value::as_bool).unwrap_or(false);
            let (origin, factor) = screen.display_map(map, equal);
            return screen.display_map_rects(equal).iter().rev().find_map(|(index, rect)| {
                let shown =
                    Rect::new(origin.x + rect.x * factor, origin.y + rect.y * factor, rect.w * factor, rect.h * factor);
                shown
                    .contains(point)
                    .then(|| interaction::Target::new(shown, PointerAction::Monitor(*index), CursorIcon::Grab))
            });
        }
        layout.hits.iter().rev().find_map(|(rect, action)| {
            if !rect.contains(point) {
                return None;
            }
            let cursor = match action {
                Action::Search => CursorIcon::Text,
                Action::Field(index)
                    if layout
                        .fields
                        .get(*index)
                        .is_some_and(|(_, field)| !matches!(field.form, Form::Toggle | Form::Choice(_))) =>
                {
                    CursorIcon::Text
                }
                _ => CursorIcon::Pointer,
            };
            let action = PointerAction::Action(*action);
            Some(if cursor == CursorIcon::Pointer {
                interaction::Target::button(*rect, action)
            } else {
                interaction::Target::new(*rect, action, cursor)
            })
        })
    }

    pub(super) fn section_is_page(&self) -> bool {
        self.settings.section.as_ref().is_some_and(|screen| {
            matches!((self.settings.page, screen.kind), (Some(8), Kind::Displays) | (Some(9), Kind::Sharing))
        })
    }

    pub(super) fn open_settings_page_section(&mut self) {
        self.settings_plugin_arrive();
        if self.settings.page == Some(5) {
            self.settings_home_arrive();
        }
        if self.settings.page == Some(apps_page()) {
            self.settings_load_apps();
        }
        if self.settings.page == Some(network_page::network_page()) {
            self.network_request(crate::network::manager::Request::Scan);
        }
        if self.settings.section.is_some() {
            return;
        }
        let key = match self.settings.page {
            Some(8) => "outputs",
            Some(9) => "handoff",
            _ => return,
        };
        if let Some(index) = FIELDS.iter().position(|field| field.key == key) {
            self.open_settings_section(index);
        }
    }

    pub(super) fn open_settings_section(&mut self, index: usize) {
        let result = (|| {
            if let Some(position) = self.settings.parked_sections.iter().position(|screen| screen.field == index) {
                return Ok(self.settings.parked_sections.remove(position));
            }
            let source = self.settings_document()?;
            let mut screen = Screen::new(index, &source)?;
            self.section_detected_displays(&mut screen);
            Ok::<_, String>(screen)
        })();
        match result {
            Ok(mut screen) => {
                screen.error = screen.validate_displays().err().unwrap_or_default();
                self.settings.edges_before =
                    (screen.kind == Kind::Displays).then(|| self.settings.draft[edges()].clone());
                self.settings.section = Some(screen);
                self.settings.dropdown = None;
                self.settings.editor_epoch = self.settings.editor_epoch.wrapping_add(1);
            }
            Err(error) => {
                self.settings.message = error;
                self.settings.error = true;
            }
        }
        self.schedule_render();
    }

    /// Brings the open and parked screens up to date after config.toml
    /// changed on disk. Returns the screens whose edits were kept over it.
    pub(super) fn sections_refreshed(&mut self) -> Vec<&'static str> {
        let Ok(source) = self.settings_document() else { return Vec::new() };
        let mut screens: Vec<_> = self.settings.section.take().into_iter().collect();
        let open = !screens.is_empty();
        screens.append(&mut self.settings.parked_sections);
        let mut kept = Vec::new();
        for screen in &mut screens {
            match screen.refreshed(&source) {
                Ok(model::Refresh::Same) => {}
                Ok(model::Refresh::Kept) => kept.push(FIELDS[screen.field].label),
                Ok(model::Refresh::New(mut fresh)) => {
                    self.section_detected_displays(&mut fresh);
                    fresh.keep_view(screen);
                    *screen = *fresh;
                }
                // Its edits stay; staging reports what is wrong with them.
                Err(error) => tracing::warn!("could not refresh a Settings screen: {error}"),
            }
        }
        let mut screens = screens.into_iter();
        if open {
            self.settings.section = screens.next();
        }
        self.settings.parked_sections = screens.collect();
        kept
    }

    fn section_back(&mut self, discard: bool) {
        self.section_cancel_recording();
        if discard && let Some(before) = self.settings.edges_before.take() {
            self.settings.draft[edges()] = before;
        }
        if !discard {
            self.settings_leave_section();
        }
        self.settings.section = None;
        self.open_settings_page_section();
        self.settings.editor_epoch = self.settings.editor_epoch.wrapping_add(1);
        self.schedule_render();
    }

    pub(super) fn section_keep_back(&mut self) {
        self.section_back(false);
    }

    /// Navigation keeps unfinished input, including invalid input, in memory.
    pub(super) fn settings_leave_section(&mut self) {
        if self.settings.section.is_none() {
            return;
        }
        self.section_cancel_recording();
        if !self.section_stage(false)
            && let Some(screen) = self.settings.section.take()
        {
            self.settings.parked_sections.push(screen);
            self.settings.message = "Unfinished draft kept. Reopen its screen to finish it before Apply.".into();
            self.settings.error = false;
        } else {
            self.settings.message = "Draft kept. Apply saves it.".into();
        }
    }

    pub(super) fn section_stage(&mut self, apply: bool) -> bool {
        let Some(mut screen) = self.settings.section.take() else { return true };
        let result = (|| {
            screen.finish_input()?;
            screen.validate_displays()?;
            if !screen.changed() {
                return Ok(());
            }
            let current = self.settings_document()?;
            let key = FIELDS[screen.field].key;
            if crate::config_edit::section_text(&current, key)? != screen.original {
                return Err("This section changed while hidden. Cancel and reopen it to load the current draft.".into());
            }
            let excerpt = screen.source()?;
            let document = crate::config_edit::splice_section(&current, key, &excerpt)?;
            let config = crate::config::Config::parse(&document)?;
            self.settings.draft = values(&config.file)?;
            self.settings.document_draft = document;
            Ok::<_, String>(())
        })();
        let success = result.is_ok();
        match result {
            Ok(()) => {
                self.settings.message.clear();
                self.settings.error = false;
                if apply {
                    self.settings_activate(Hit::Apply, None);
                    self.open_settings_page_section();
                }
            }
            Err(error) => {
                screen.error = error.lines().last().unwrap_or(&error).to_string();
                self.settings.section = Some(screen);
            }
        }
        self.settings.editor_epoch = self.settings.editor_epoch.wrapping_add(1);
        self.schedule_render();
        success
    }

    fn section_activate(&mut self, action: Action) {
        // Anything else clicked in between takes back the first click on Forget.
        if !matches!(action, Action::Peer(_, PeerAction::Forget))
            && let Some(screen) = self.settings.section.as_mut()
        {
            screen.forgetting = None;
        }
        if action != Action::Record {
            self.section_cancel_recording();
        }
        if let Action::Peer(peer, wanted) = action {
            let result = self.sharing_peer_action(peer, wanted);
            if let (Err(error), Some(screen)) = (result, self.settings.section.as_mut()) {
                screen.error = error;
            }
            if let Some(screen) = self.settings.section.as_mut() {
                screen.focus = Some(action);
            }
            self.schedule_render();
            return;
        }
        let list_height = self.section_layout().list.h;
        if action == Action::Touchscreens {
            if self.section_stage(false)
                && let Some(index) = FIELDS.iter().position(|field| field.key == "touchscreens")
            {
                self.open_settings_section(index);
            }
            return;
        }
        if action == Action::Cancel || action == Action::Back {
            self.section_back(action == Action::Cancel);
            return;
        }
        if action == Action::Stage {
            self.section_stage(true);
            return;
        }
        if action == Action::Edges {
            let value = self.settings.draft[edges()].as_ref().and_then(toml::Value::as_bool).unwrap_or(false);
            self.settings.draft[edges()] = Some(toml::Value::Boolean(!value));
            if let Some(screen) = &mut self.settings.section {
                screen.focus = Some(Action::Edges);
            }
            self.schedule_render();
            return;
        }
        if action == Action::Identify {
            let wait = std::time::Duration::from_secs(4);
            let deadline = std::time::Instant::now() + wait;
            self.settings.identify_until = Some(deadline);
            let _ = self.loop_handle.insert_source(
                smithay::reexports::calloop::timer::Timer::from_duration(wait),
                move |_, _, state| {
                    if state.settings.identify_until == Some(deadline) {
                        state.settings.identify_until = None;
                        state.schedule_render();
                    }
                    smithay::reexports::calloop::timer::TimeoutAction::Drop
                },
            );
            self.schedule_render();
            return;
        }
        // A press in the value being edited only places the caret there:
        // the edit goes on, with what it can undo.
        if let Action::Field(index) = action
            && let Some(screen) = self.settings.section.as_ref()
            && let Some((editing, _)) = &screen.edit
            && screen
                .fields(&self.section_outputs(), &self.touch.devices)
                .get(index)
                .is_some_and(|field| field.path == editing.path && field.label == editing.label)
        {
            self.schedule_render();
            return;
        }
        let Some(mut screen) = self.settings.section.take() else { return };
        if let Err(error) = screen.finish_input() {
            screen.error = error;
            self.settings.section = Some(screen);
            self.schedule_render();
            return;
        }
        screen.focus = Some(action);
        screen.searching = action == Action::Search;
        screen.error.clear();
        screen.notice.clear();
        match action {
            Action::Row(index) => {
                screen.selected = Some(index);
                screen.scroll = 0.;
            }
            Action::Field(index) => {
                let fields = screen.fields(&self.section_outputs(), &self.touch.devices);
                if let Some(field) = fields.get(index) {
                    match &field.form {
                        Form::Choice(options) => {
                            let current = screen.read(&field.path);
                            let selected = options.iter().position(|(_, value)| *value == current).unwrap_or(0);
                            screen.menu = Some(Menu {
                                field: index,
                                options: options.clone(),
                                selected,
                                first: 0,
                                scrolled: 0.,
                                filter: TextInput::default(),
                                picker: false,
                                icons: Default::default(),
                            });
                        }
                        Form::Toggle => {
                            let value = screen.read(&field.path) != "true";
                            screen.write(&field.path, toml::Value::Boolean(value));
                        }
                        _ => screen.edit = Some((field.clone(), TextInput::new(screen.read(&field.path)))),
                    }
                }
            }
            Action::Choose(index, position) => {
                let fields = screen.fields(&self.section_outputs(), &self.touch.devices);
                if let Some(field) = fields.get(index)
                    && let Form::Choice(options) = &field.form
                    && let Some((_, value)) = options.get(position)
                    && let Err(error) = screen.set_text(field, value)
                {
                    screen.error = error;
                }
                screen.focus = Some(Action::Field(index));
            }
            Action::Add => {
                screen.search.clear();
                screen.add();
                screen.list_scroll = (screen.rows.len() as f64 * 52. - list_height).max(0.);
            }
            Action::Remove => screen.remove(),
            Action::Up | Action::Down => screen.move_row(action == Action::Down),
            Action::AddValue => screen.add_value(),
            Action::RemoveValue(index) => screen.remove_value(index),
            Action::Record => screen.recording = true,
            Action::Pick(index) => {
                let mut options = Vec::new();
                let mut icons = std::collections::BTreeMap::new();
                if screen.kind == Kind::Rules {
                    for window in self.windows.values() {
                        let app = crate::state::app_id(window);
                        if !app.is_empty() && !options.iter().any(|(_, value)| value == &app) {
                            options.push((format!("{} ({app})", crate::state::window_title(window)), app));
                        }
                    }
                }
                let terminal = self.terminal_prefix();
                for app in &self.settings_applications() {
                    let value = match screen.kind {
                        Kind::Startup => tileception_apps::command_line(app, &terminal),
                        Kind::Shortcuts => format!("spawn {}", tileception_apps::command_line(app, &terminal)),
                        Kind::Rules => {
                            app.wm_class.clone().unwrap_or_else(|| app.desktop_id.trim_end_matches(".desktop").into())
                        }
                        _ => app.desktop_id.clone(),
                    };
                    icons.insert(value.clone(), app.desktop_id.clone());
                    options.push((app.name.clone(), value));
                }
                screen.menu = Some(Menu {
                    field: index,
                    options,
                    selected: 0,
                    first: 0,
                    scrolled: 0.,
                    filter: TextInput::default(),
                    picker: true,
                    icons,
                });
            }
            Action::Automatic => {
                screen.automatic_displays();
                screen.error = screen.validate_displays().err().unwrap_or_default();
            }
            Action::Reveal => screen.reveal = !screen.reveal,
            Action::Advanced => screen.advanced = !screen.advanced,
            Action::Search => {}
            Action::Generate => match crate::handoff::suggest_passphrase() {
                Ok(passphrase) => {
                    screen.write(&Path::Key("passphrase".into()), toml::Value::String(passphrase));
                    screen.reveal = true;
                }
                Err(error) => screen.error = error,
            },
            Action::Identify
            | Action::Edges
            | Action::Cancel
            | Action::Back
            | Action::Stage
            | Action::Touchscreens
            | Action::Peer(..) => {}
        }
        self.settings.section = Some(screen);
        self.settings.editor_epoch = self.settings.editor_epoch.wrapping_add(1);
        self.schedule_render();
    }

    /// The computers and browsers on the Sharing page: those connected,
    /// paired browsers that are away, and machines that went away with
    /// windows of this one.
    fn sharing_rows(&self) -> Vec<PeerRow> {
        let mut rows = Vec::new();
        for (&peer, entry) in &self.handoff.peers {
            let status = match &entry.link {
                Link::Linked { paused: Some(_), .. } => "Paused",
                Link::Linked { .. } if self.handoff.screens.has(peer) => "Extends this desktop",
                Link::Linked { .. } => "Connected",
                Link::Asking { .. } => "Waiting for placement",
                Link::Dismissed if entry.browser && !self.handoff.prompt.dismissed.contains(&peer) => {
                    "Waiting for you to allow mirroring"
                }
                Link::Dismissed if entry.browser => "Stopped",
                Link::Dismissed => "Declined",
                Link::Mirror => "Mirroring this screen",
            };
            let connected = self.handoff.connected(peer);
            let mut status = status.to_string();
            if !connected {
                status.push_str(", not connected");
            }
            if self.handoff.watches.watching(peer) && entry.link != Link::Mirror && !self.handoff.screens.has(peer) {
                status.push_str(", watching this screen");
            }
            let mut actions = Vec::new();
            if entry.browser {
                actions.push(match entry.link {
                    Link::Dismissed => PeerAction::Allow,
                    Link::Mirror => PeerAction::Extend,
                    _ => PeerAction::Mirror,
                });
                if entry.link == Link::Mirror || self.handoff.extends(peer) {
                    actions.push(PeerAction::Stop);
                }
                actions.push(PeerAction::Forget);
            } else if connected && entry.features.has(tileception_handoff::Features::MIRROR) {
                actions.push(if self.handoff.windows.mirror_of(peer).is_some() {
                    PeerAction::HideScreen
                } else {
                    PeerAction::ShowScreen
                });
            }
            rows.push(PeerRow { peer, name: entry.name.clone(), status, actions });
        }
        for client in self.handoff.paired_browsers() {
            if !self.handoff.peers.contains_key(&client.peer) {
                let (status, actions) = if client.stopped {
                    ("Stopped, not connected", vec![PeerAction::Allow, PeerAction::Forget])
                } else if self.handoff.extends(client.peer) {
                    // Its screen stays for a while, in case it comes back.
                    ("Extends this desktop, not connected", vec![PeerAction::Stop, PeerAction::Forget])
                } else {
                    ("Not connected", vec![PeerAction::Forget])
                };
                rows.push(PeerRow { peer: client.peer, name: client.name, status: status.into(), actions });
            }
        }
        for (peer, (machine, count)) in self.handoff.windows.waiting() {
            let there = if count == 1 { "has a window".to_string() } else { format!("has {count} windows") };
            if let Some(row) = rows.iter_mut().find(|row| row.peer == peer) {
                row.status = format!("{}, {there}", row.status);
                // Before Forget, which stays last.
                row.actions.insert(0, PeerAction::BringBack);
                row.actions
                    .retain(|action| matches!(action, PeerAction::BringBack | PeerAction::Stop | PeerAction::Forget));
            } else {
                let status = format!("Not connected, {there}");
                rows.push(PeerRow { peer, name: machine, status, actions: vec![PeerAction::BringBack] });
            }
        }
        rows
    }

    /// Draws the Sharing page again once its computers and browsers changed,
    /// so its buttons are those a click finds. That happens apart from
    /// Settings, such as when a browser loses its connection.
    pub(super) fn section_connected_peers(&self, screen: &mut Screen) {
        if screen.kind != Kind::Sharing {
            return;
        }
        let rows = self.sharing_rows();
        if screen.peers != rows {
            screen.peers = rows;
            self.invalidate_settings_client();
        }
    }

    fn sharing_peer_action(&mut self, peer: PeerId, action: PeerAction) -> Result<(), String> {
        let armed = self.settings.section.as_mut().and_then(|screen| screen.forgetting.take());
        match action {
            PeerAction::ShowScreen => return self.mirror_peer(peer),
            PeerAction::HideScreen => return self.unmirror_peer(peer),
            PeerAction::Mirror => {
                let connected = self.handoff.connected(peer);
                self.handoff.watches.allow(peer, connected);
                self.switch_browser_mirror(peer, true);
            }
            PeerAction::Extend => self.switch_browser_mirror(peer, false),
            PeerAction::Stop => return self.unwatch(Some(peer)),
            PeerAction::Allow => self.retry_peers(&[peer]),
            PeerAction::BringBack => {
                self.reclaim_windows(Some(&format!("{peer:016x}")));
            }
            PeerAction::Forget if armed == Some(peer) => return self.forget_browser(peer),
            PeerAction::Forget => {
                if let Some(screen) = self.settings.section.as_mut() {
                    screen.forgetting = Some(peer);
                }
            }
        }
        Ok(())
    }

    /// Scrolls what is under the pointer.
    pub(super) fn section_scroll(&mut self, amount: f64) {
        let point = Point::new(self.settings.pointer.0, self.settings.pointer.1);
        let in_list = self.section_layout().list.contains(point);
        self.section_scroll_pane(amount, in_list);
    }

    /// Scrolls the list at the left, or else the fields beside it.
    fn section_scroll_pane(&mut self, amount: f64, in_list: bool) {
        let layout = self.section_layout();
        let visible = ((self.section_menu_rect(&layout).h - 44.) / 32.).floor().max(1.) as usize;
        let peers = button_counts(&self.sharing_rows());
        if let Some(screen) = self.settings.section.as_mut() {
            if let Some(menu) = screen.menu.as_mut() {
                menu.scroll(amount, visible);
            } else if in_list {
                let total = if screen.kind == Kind::Sharing {
                    draw::sharing_height(&peers)
                } else {
                    screen.visible_rows().len() as f64 * 52.
                };
                screen.list_scroll = (screen.list_scroll + amount).clamp(0., (total - layout.list.h).max(0.));
            } else {
                screen.scroll = (screen.scroll + amount).clamp(0., layout.max_scroll);
            }
        }
        self.sharing_disarm_hidden();
        self.schedule_render();
    }

    /// Page Up and Page Down: the list or the fields, whichever has the
    /// keyboard, else what is under the pointer.
    fn section_page(&mut self, amount: f64) {
        match self.settings.section.as_ref().and_then(|screen| screen.focus) {
            Some(
                Action::Row(_)
                | Action::Add
                | Action::Remove
                | Action::Up
                | Action::Down
                | Action::Search
                | Action::Peer(..),
            ) => self.section_scroll_pane(amount, true),
            Some(
                Action::Field(_)
                | Action::Pick(_)
                | Action::Choose(..)
                | Action::RemoveValue(_)
                | Action::AddValue
                | Action::Advanced
                | Action::Record
                | Action::Reveal
                | Action::Generate,
            ) => self.section_scroll_pane(amount, false),
            _ => self.section_scroll(amount),
        }
    }

    /// Takes back the first click on Forget once its button is out of view.
    fn sharing_disarm_hidden(&mut self) {
        let Some(peer) = self.settings.section.as_ref().and_then(|screen| screen.forgetting) else { return };
        let armed = Action::Peer(peer, PeerAction::Forget);
        if !self.section_layout().hits.iter().any(|(_, action)| *action == armed)
            && let Some(screen) = self.settings.section.as_mut()
        {
            screen.forgetting = None;
        }
    }

    /// Scrolls the Sharing page's list to a button of a computer or browser.
    fn sharing_reveal(&mut self, peer: PeerId, action: PeerAction) {
        let rows = self.sharing_rows();
        let Some(index) = rows.iter().position(|row| row.peer == peer) else { return };
        let place = rows[index].actions.iter().position(|known| *known == action).unwrap_or_default();
        let list = self.section_layout().list;
        if let Some(screen) = self.settings.section.as_mut() {
            screen.list_scroll = draw::sharing_scroll_to(list, screen.list_scroll, index, place, &button_counts(&rows));
        }
        self.schedule_render();
    }

    fn section_choose(&mut self, offset: usize) {
        let Some(screen) = self.settings.section.as_mut() else { return };
        let Some(menu) = screen.menu.take() else { return };
        let Some((_, value)) = menu.filtered().get(menu.first + offset).copied() else {
            screen.menu = Some(menu);
            return;
        };
        self.section_choose_value(menu.field, value);
    }

    fn section_choose_value(&mut self, index: usize, value: &str) {
        let outputs = self.section_outputs();
        let Some(screen) = self.settings.section.as_mut() else { return };
        screen.menu = None;
        let fields = screen.fields(&outputs, &self.touch.devices);
        if let Some(field) = fields.get(index)
            && let Err(error) = screen.set_text(field, value)
        {
            screen.error = error;
        }
        self.settings.editor_epoch = self.settings.editor_epoch.wrapping_add(1);
    }

    pub(super) fn section_paste(&mut self, text: &str) {
        if let Some(screen) = self.settings.section.as_mut() {
            if let Some(menu) = screen.menu.as_mut().filter(|menu| menu.picker) {
                menu.filter.paste(text.trim());
                menu.first = 0;
                menu.selected = 0;
            } else if screen.searching {
                screen.search.paste(text.trim());
                screen.filter_changed();
            } else if let Some((_, input)) = screen.edit.as_mut() {
                input.paste(text);
            }
        }
        self.schedule_render();
    }

    pub(crate) fn settings_recording(&self) -> bool {
        self.settings_focused() && self.settings.section.as_ref().is_some_and(|screen| screen.recording)
    }

    pub(super) fn section_cancel_recording(&mut self) {
        if let Some(screen) = self.settings.section.as_mut() {
            screen.recording = false;
            screen.record_modifier = None;
        }
    }

    pub(crate) fn settings_record_key(&mut self, pressed: bool, sym: u32, mods: Mods) -> bool {
        if !self.settings_recording() {
            return false;
        }
        self.invalidate_settings_client();
        let list_height = self.section_layout().list.h;
        let Some(screen) = self.settings.section.as_mut() else { return false };
        self.tap_armed = None;
        self.tap_fired.clear();
        let modifier = crate::config::modifier_of(sym);
        let captured = if let Some(modifier) = modifier {
            if pressed {
                screen.record_modifier = (mods == modifier || mods == Mods::default()).then_some(modifier);
                None
            } else if screen.record_modifier == Some(modifier) {
                Some((modifier, None))
            } else {
                None
            }
        } else if pressed && sym == keysyms::KEY_Escape && mods == Mods::default() {
            screen.recording = false;
            screen.record_modifier = None;
            None
        } else if pressed {
            screen.record_modifier = None;
            Some((mods, Some(sym)))
        } else {
            None
        };
        if let Some((mods, key)) = captured {
            let mut parts = Vec::new();
            for (enabled, name) in [(mods.logo, "Super"), (mods.ctrl, "Ctrl"), (mods.alt, "Alt"), (mods.shift, "Shift")]
            {
                if enabled {
                    parts.push(name.to_string());
                }
            }
            if let Some(key) = key {
                let name = xkb::keysym_get_name(key.into());
                parts.push(if name.len() == 1 { name.to_uppercase() } else { name });
            }
            screen.write(&Path::Name, toml::Value::String(parts.join("+")));
            screen.search.clear();
            screen.list_scroll = (screen.selected.unwrap_or(0) as f64 * 52. - list_height + 52.).max(0.);
            screen.recording = false;
            screen.record_modifier = None;
        }
        self.schedule_render();
        true
    }

    pub(super) fn section_key(&mut self, sym: u32, mods: Mods) {
        let inline = self.section_is_page();
        let layout = self.section_layout();
        let peers: Vec<Action> = self
            .sharing_rows()
            .iter()
            .flat_map(|row| row.actions.iter().map(|action| Action::Peer(row.peer, *action)))
            .collect();
        let Some(screen) = self.settings.section.as_mut() else { return };
        let target = Paste::Settings(self.settings.editor_epoch);
        if let Some(menu) = screen.menu.as_mut() {
            let count = menu.filtered().len();
            match sym {
                keysyms::KEY_Escape => screen.menu = None,
                keysyms::KEY_Up | keysyms::KEY_Down | keysyms::KEY_Page_Up | keysyms::KEY_Page_Down if count > 0 => {
                    let page = ((layout.panel.h - 124.).min(count as f64 * 32.) / 32.).floor().max(1.) as usize;
                    menu.selected = match sym {
                        keysyms::KEY_Down => (menu.selected + 1) % count,
                        keysyms::KEY_Up => (menu.selected + count - 1) % count,
                        keysyms::KEY_Page_Down => (menu.selected + page).min(count - 1),
                        _ => menu.selected.saturating_sub(page),
                    };
                    let visible = ((self.section_menu_rect(&layout).h - 44.) / 32.).floor().max(1.) as usize;
                    if let Some(menu) = self.settings.section.as_mut().and_then(|screen| screen.menu.as_mut()) {
                        menu.first = menu.first.min(menu.selected).max(menu.selected.saturating_sub(visible - 1));
                    }
                }
                keysyms::KEY_Return if count > 0 => {
                    let selected = menu.selected.saturating_sub(menu.first);
                    self.section_choose(selected);
                }
                _ if menu.picker => {
                    let key = menu.filter.key(&mut self.settings.compose, sym, mods);
                    // Other values: back to the first of them.
                    if key.changed {
                        menu.first = 0;
                        menu.selected = 0;
                    }
                    self.field_clipboard(key.clipboard, target);
                }
                _ => {}
            }
        } else if mods.ctrl && matches!(sym, keysyms::KEY_f | keysyms::KEY_F) && screen.kind == Kind::Shortcuts {
            if let Err(error) = screen.finish_input() {
                screen.error = error;
                self.schedule_render();
                return;
            }
            screen.searching = true;
            screen.focus = Some(Action::Search);
        } else if mods.ctrl && matches!(sym, keysyms::KEY_Return | keysyms::KEY_s | keysyms::KEY_S) {
            self.section_stage(true);
            return;
        } else if sym == keysyms::KEY_Escape {
            if screen.searching {
                screen.search.clear();
                screen.searching = false;
                screen.list_scroll = 0.;
            } else if screen.edit.take().is_none() {
                if inline {
                    // Close as from the other pages, asking about unapplied changes.
                    self.request_close_settings();
                } else {
                    self.section_back(false);
                }
                return;
            }
        } else if matches!(sym, keysyms::KEY_Tab | keysyms::KEY_ISO_Left_Tab) {
            if let Err(error) = screen.finish_input() {
                screen.error = error;
            } else {
                let mut actions: Vec<_> = layout
                    .hits
                    .iter()
                    .map(|(_, action)| *action)
                    .filter(|action| {
                        !matches!(
                            action,
                            Action::Field(_)
                                | Action::Pick(_)
                                | Action::RemoveValue(_)
                                | Action::Reveal
                                | Action::Record
                                | Action::Cancel
                                | Action::Stage
                                | Action::Peer(..)
                        )
                    })
                    .collect();
                if screen.kind == Kind::Sharing {
                    // Those out of view as well: they are scrolled to.
                    actions.splice(0..0, peers);
                }
                for (index, (_, field)) in layout.fields.iter().enumerate() {
                    actions.push(Action::Field(index));
                    if field.pick {
                        actions.push(Action::Pick(index));
                    } else if screen.kind == Kind::Shortcuts
                        && field.path == Path::Name
                        && matches!(field.form, Form::Text)
                    {
                        actions.push(Action::Record);
                    }
                    if let Some(position) = field.removable {
                        actions.push(Action::RemoveValue(position));
                    } else if matches!(field.form, Form::Secret) {
                        actions.push(Action::Reveal);
                    }
                }
                actions.extend([Action::Cancel, Action::Stage]);
                if !actions.is_empty() {
                    let current = actions.iter().position(|action| Some(*action) == screen.focus);
                    let next = if mods.shift || sym == keysyms::KEY_ISO_Left_Tab {
                        current.map_or(actions.len() - 1, |index| (index + actions.len() - 1) % actions.len())
                    } else {
                        current.map_or(0, |index| (index + 1) % actions.len())
                    };
                    let action = actions[next];
                    screen.focus = Some(action);
                    screen.forgetting = None;
                    screen.searching = action == Action::Search;
                    if let Action::Field(index) = action {
                        let (rect, field) = &layout.fields[index];
                        let top = rect.y + screen.scroll - layout.body.y;
                        screen.scroll =
                            screen.scroll.min(top).max((top + 90. - layout.body.h).max(0.)).min(layout.max_scroll);
                        if !matches!(field.form, Form::Toggle | Form::Choice(_)) {
                            let text = screen.read(&field.path);
                            screen.edit = Some((field.clone(), TextInput::new(text)));
                        }
                    }
                    self.settings.editor_epoch = self.settings.editor_epoch.wrapping_add(1);
                    if let Action::Peer(peer, wanted) = action {
                        self.sharing_reveal(peer, wanted);
                    }
                }
            }
        } else if sym == keysyms::KEY_Page_Down || sym == keysyms::KEY_Page_Up {
            self.section_page(if sym == keysyms::KEY_Page_Down { 180. } else { -180. });
        } else if screen.searching {
            let key = screen.search.key(&mut self.settings.compose, sym, mods);
            if key.changed {
                screen.filter_changed();
            }
            self.field_clipboard(key.clipboard, target);
        } else if let Some((field, input)) = screen.edit.as_mut() {
            if sym == keysyms::KEY_Return {
                if let Err(error) = screen.finish_input() {
                    screen.error = error;
                }
            } else {
                // A secret stays on the page until it is revealed.
                input.hidden = matches!(field.form, Form::Secret) && !screen.reveal;
                let key = input.key(&mut self.settings.compose, sym, mods);
                self.field_clipboard(key.clipboard, target);
            }
        } else if matches!(sym, keysyms::KEY_Return | keysyms::KEY_space)
            && let Some(action) = screen.focus
        {
            match action {
                // Its button went away, such as after Allow again.
                Action::Peer(..) if !peers.contains(&action) => screen.focus = None,
                // Out of view, it is shown before it runs.
                Action::Peer(peer, wanted) if !layout.hits.iter().any(|(_, hit)| *hit == action) => {
                    screen.forgetting = None;
                    self.sharing_reveal(peer, wanted);
                }
                _ => self.section_activate(action),
            }
        }
        self.schedule_render();
    }
}

impl Menu {
    /// Scrolls by `amount` pixels, a row per wheel notch (15 pixels), so
    /// that `visible` rows stay filled. A touchpad's smaller steps add up.
    fn scroll(&mut self, amount: f64, visible: usize) {
        const ROW: f64 = 15.;
        let last = self.filtered().len().saturating_sub(visible) as f64 * ROW;
        // Keys and a new filter move `first` by themselves.
        let from =
            if (self.scrolled / ROW).round() as usize == self.first { self.scrolled } else { self.first as f64 * ROW };
        self.scrolled = (from + amount).clamp(0., last);
        self.first = (self.scrolled / ROW).round() as usize;
    }

    fn filtered(&self) -> Vec<(&str, &str)> {
        let query = self.filter.text.to_lowercase();
        self.options
            .iter()
            .filter(|(label, _)| label.to_lowercase().contains(&query))
            .map(|(label, value)| (label.as_str(), value.as_str()))
            .collect()
    }
}

/// The index of the full-edge crossing setting.
pub(super) fn edges() -> usize {
    FIELDS.iter().position(|field| field.key == "general.stretch_screen_edges").expect("full-edge crossing is a field")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(count: usize) -> Menu {
        Menu {
            field: 0,
            options: (0..count).map(|index| (format!("Option {index}"), index.to_string())).collect(),
            selected: 0,
            first: 0,
            scrolled: 0.,
            filter: TextInput::default(),
            picker: false,
            icons: Default::default(),
        }
    }

    #[test]
    fn a_wheel_notch_scrolls_a_row() {
        let mut menu = options(40);
        // A wheel notch is 15 pixels.
        menu.scroll(15., 10);
        assert_eq!(menu.first, 1);
        menu.scroll(-15., 10);
        assert_eq!(menu.first, 0);
        // A touchpad's small steps add up to rows.
        for _ in 0..6 {
            menu.scroll(5., 10);
        }
        assert_eq!(menu.first, 2);
    }

    #[test]
    fn scrolling_stops_with_the_last_option_in_view() {
        let mut menu = options(40);
        menu.scroll(10_000., 10);
        assert_eq!(menu.first, 30);
        // Back from the end at once, without first undoing the overshoot.
        menu.scroll(-15., 10);
        assert_eq!(menu.first, 29);
        menu.scroll(-10_000., 10);
        assert_eq!(menu.first, 0);
        let mut short = options(5);
        short.scroll(100., 10);
        assert_eq!(short.first, 0);
    }
}
