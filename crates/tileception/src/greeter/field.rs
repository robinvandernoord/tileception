//! Login input field for the greeter and lock screen.
//!
//! Uses [`TextInput`] for manual username entry and [`SecretField`] for
//! passwords/PAM prompts, following the shared text-field conventions in
//! `AGENTS.md`: editing keys go through `key`, pastes through `paste`/`insert`,
//! and pointer interactions through `press`. The greeter only intercepts Enter,
//! Escape, Tab, and panel list navigation.

use tileception_core::{Point, Rect};
use zeroize::Zeroizing;

use super::{Auth, Greeter, greetd::Prompt, settings::Panel};
use crate::{Tileception, config::Mods, launcher::Paste, text_input::Key};

/// Mask character displayed for each character of a hidden password.
pub(super) const MASK: &str = "\u{2022}";
/// Font scale for visible login field text relative to the theme font size.
pub(super) const TEXT_SCALE: f32 = 1.1;
/// Font scale for password mask dots so they remain legible at a glance.
const MASK_SCALE: f32 = 1.5;

/// Rendered representation of the active login field passed to `text::field`.
/// Hidden passwords are replaced with mask characters so plaintext never enters the text cache.
pub(super) struct Shown {
    pub text: Zeroizing<String>,
    pub size: f32,
    /// Caret and selection anchor as byte offsets into `text`.
    pub cursor: usize,
    pub anchor: Option<usize>,
}

impl Greeter {
    /// Returns `true` when the active field is collecting a manual username rather than a password.
    pub(super) fn naming(&self) -> bool {
        self.other() && !self.named
    }

    /// Returns `true` when PAM requested visible input (for example, a one-time code).
    pub(super) fn shows_answer(&self) -> bool {
        matches!(self.auth, Auth::Asking { prompt: Prompt::Visible, .. })
    }

    /// Returns `true` if the active input field is empty.
    pub(super) fn typed_nothing(&self) -> bool {
        if self.naming() { self.name.text.is_empty() } else { self.field.is_empty() }
    }

    /// Forwards a key event to the active input field (see `text_input`).
    pub(super) fn field_key(&mut self, sym: u32, mods: Mods) -> Key {
        if self.naming() { self.name.key(&mut self.compose, sym, mods) } else { self.field.key(sym, mods) }
    }

    /// Returns `(cursor, anchor)` for the active input field.
    pub(super) fn field_position(&self) -> (usize, Option<usize>) {
        if self.naming() { (self.name.cursor, self.name.anchor) } else { self.field.caret() }
    }

    /// Returns the paste target for the active field, tagged with whether it is the username field
    /// so delayed clipboard pastes are ignored if the field switches from username to password.
    pub(super) fn paste_target(&self) -> Paste {
        Paste::Greeter(self.naming())
    }

    /// Inserts pasted single-line text into the username (`name == true`) or password field.
    fn field_paste(&mut self, name: bool, text: &str) {
        if self.busy() || self.naming() != name {
            return;
        }
        let pasted = if name { self.name.paste(text) } else { self.field.insert(text) };
        if pasted {
            self.focus = Panel::Login;
            self.typed_at = std::time::Instant::now();
            self.failed_at = None;
        }
    }

    /// Builds the display text, font size, and caret offsets for the active field.
    pub(super) fn shown(&self, font_size: f32) -> Shown {
        let size = font_size * TEXT_SCALE;
        if self.naming() {
            let name = &self.name;
            return Shown { text: Zeroizing::new(name.text.clone()), size, cursor: name.cursor, anchor: name.anchor };
        }
        let (cursor, anchor) = self.field.caret();
        if self.shows_answer() {
            let text = self.field.as_str();
            let offset = |character: usize| text.char_indices().nth(character).map_or(text.len(), |(offset, _)| offset);
            return Shown {
                text: Zeroizing::new(text.to_owned()),
                size,
                cursor: offset(cursor),
                anchor: anchor.map(offset),
            };
        }
        Shown {
            text: Zeroizing::new(MASK.repeat(self.field.chars())),
            size: font_size * MASK_SCALE,
            cursor: cursor * MASK.len(),
            anchor: anchor.map(|anchor| anchor * MASK.len()),
        }
    }

    /// Handles a pointer press at `x_pos` within a field of `width` pixels.
    /// Set `extend` when dragging or Shift-clicking to extend the selection.
    fn field_press(
        &mut self,
        text: &mut crate::text::Text,
        font: &str,
        font_size: f32,
        width: f32,
        x_pos: f32,
        extend: bool,
    ) {
        let shown = self.shown(font_size);
        // An answer in plain text, such as a one-time code, leaves no copy behind.
        let offset = if !self.naming() && self.shows_answer() {
            text.field_hit_once(&shown.text, font, shown.size, width, shown.cursor, x_pos)
        } else {
            text.field_hit(&shown.text, font, shown.size, width, shown.cursor, x_pos)
        };
        if self.naming() {
            self.name.press(offset, extend);
        } else if self.shows_answer() {
            let character = shown.text[..offset.min(shown.text.len())].chars().count();
            self.field.press(character, extend);
        } else {
            self.field.press(offset / MASK.len(), extend);
        }
    }

    /// Returns the currently selected text for the primary selection (never for passwords).
    fn field_selected_text(&self) -> Option<String> {
        self.naming().then(|| self.name.selected_text()).flatten()
    }
}

/// Interactive pointer targets in the login panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Pointer {
    Field,
    Submit,
}

impl crate::ui::PointerAction for Pointer {
    fn activate(&self, state: &mut Tileception, _rect: Rect, point: Point) {
        match self {
            Pointer::Field => {
                // Place the caret on press and begin drag-selection.
                let extend = state.seat.get_keyboard().is_some_and(|keyboard| keyboard.modifier_state().shift);
                if let Some(greeter) = state.greeter.as_deref_mut() {
                    greeter.focus = Panel::Login;
                    greeter.selecting = !greeter.busy();
                }
                state.greeter_caret(point, extend);
            }
            Pointer::Submit => {
                if let Some(greeter) = state.greeter.as_deref_mut() {
                    greeter.focus = Panel::Login;
                }
                state.greeter_submit();
            }
        }
    }

    fn middle_click(&self, state: &mut Tileception, _rect: Rect, point: Point) -> bool {
        let Some(greeter) = state.greeter.as_deref_mut() else { return false };
        if *self != Pointer::Field || greeter.busy() {
            return false;
        }
        greeter.focus = Panel::Login;
        let target = greeter.paste_target();
        state.greeter_caret(point, false);
        state.paste_primary(target);
        true
    }
}

impl Tileception {
    /// Returns the login field or submit button target at `point`, unless covered by the launcher.
    pub(crate) fn greeter_pointer_target(&self, point: Point) -> Option<crate::ui::PointerTarget> {
        let (field, submit) = self.greeter_field_place()?;
        if submit.contains(point) {
            return Some(crate::ui::PointerTarget::button(submit, Pointer::Submit));
        }
        field
            .contains(point)
            .then(|| crate::ui::PointerTarget::new(field, Pointer::Field, smithay::input::pointer::CursorIcon::Text))
    }

    /// Places the caret at `point` inside the login field, extending the selection when `extend` is `true`.
    fn greeter_caret(&mut self, point: Point, extend: bool) {
        let Some((field, submit)) = self.greeter_field_place() else { return };
        let text = super::draw::field_text(field, submit);
        let Some(greeter) = self.greeter.as_deref_mut() else { return };
        if greeter.busy() {
            return;
        }
        let x_pos = (point.x - text.x).max(0.0) as f32;
        greeter.field_press(
            &mut self.text.borrow_mut(),
            &self.theme.font,
            self.theme.font_size,
            text.w as f32,
            x_pos,
            extend,
        );
        greeter.typed_at = std::time::Instant::now();
    }

    /// Extends the login field selection while dragging with the primary button held.
    pub(super) fn greeter_drag(&mut self, point: Point) -> bool {
        if !self.greeter.as_deref().is_some_and(|greeter| greeter.selecting) {
            return false;
        }
        self.greeter_caret(point, true);
        self.schedule_render();
        true
    }

    /// Handles primary button release on the greeter, activating pressed buttons and
    /// publishing any field selection to the primary selection.
    pub fn greeter_release(&mut self) {
        let point = Point::new(self.pointer.x, self.pointer.y);
        let target = self.greeter_pointer_target(point);
        if let crate::ui::PointerEvent::Release(target) =
            crate::ui::PointerTarget::button_event(&mut self.ui_pressed, target, false)
        {
            target.activate(self, point);
        }
        let Some(greeter) = self.greeter.as_deref_mut() else { return };
        if std::mem::take(&mut greeter.selecting) {
            let selected = greeter.field_selected_text();
            self.offer_primary(selected);
        }
        self.schedule_render();
    }

    /// Handles middle-click on the greeter, pasting the primary selection into the login field.
    pub fn greeter_middle_click(&mut self) {
        let point = Point::new(self.pointer.x, self.pointer.y);
        if self.greeter_pointer_target(point).is_some_and(|target| target.middle_click(self, point)) {
            self.schedule_render();
        }
    }

    /// Inserts pasted clipboard text into the username (`name == true`) or password field.
    pub(crate) fn greeter_insert_paste(&mut self, name: bool, text: &str) {
        if let Some(greeter) = self.greeter.as_deref_mut() {
            greeter.field_paste(name, text);
        }
    }

    /// Forwards a key event to the login field and applies any resulting clipboard action.
    pub(super) fn greeter_field_key(&mut self, sym: u32, mods: Mods) -> Key {
        let Some(greeter) = self.greeter.as_deref_mut() else { return Key::default() };
        if greeter.busy() {
            return Key::default();
        }
        let mut key = greeter.field_key(sym, mods);
        if key.used {
            greeter.focus = Panel::Login;
            greeter.typed_at = std::time::Instant::now();
        }
        if key.changed {
            greeter.failed_at = None;
        }
        let target = greeter.paste_target();
        self.field_clipboard(std::mem::take(&mut key.clipboard), target);
        key
    }
}

#[cfg(test)]
mod tests {
    use smithay::input::keyboard::keysyms;

    use super::{MASK, Panel};
    use crate::{
        config::Mods,
        greeter::{
            Greeter, GreeterFile,
            accounts::Account,
            settings::{Memory, UsersAs},
        },
    };

    const PLAIN: Mods = Mods { logo: false, alt: false, ctrl: false, shift: false };
    const CTRL: Mods = Mods { ctrl: true, ..PLAIN };
    const SHIFT: Mods = Mods { shift: true, ..PLAIN };

    fn greeter(people: &[&str]) -> Greeter {
        let accounts = people
            .iter()
            .map(|login| Account { login: (*login).into(), name: (*login).into(), uid: 1000, icon: None, accent: None })
            .collect();
        let file = GreeterFile { users_as: UsersAs::Tabs, ..GreeterFile::default() };
        Greeter::with(file, accounts, Vec::new(), Memory::default(), std::path::PathBuf::new(), 0)
    }

    fn type_text(greeter: &mut Greeter, text: &str) {
        for character in text.chars() {
            let sym = smithay::input::keyboard::xkb::utf32_to_keysym(character as u32).raw();
            assert!(greeter.field_key(sym, PLAIN).changed);
        }
    }

    #[test]
    fn the_name_edits_at_its_caret_and_can_be_selected() {
        // Someone not listed: the tab after everyone listed.
        let mut greeter = greeter(&["robin"]);
        greeter.user = 1;
        assert!(greeter.naming());
        type_text(&mut greeter, "sam");
        greeter.field_key(keysyms::KEY_Home, PLAIN);
        type_text(&mut greeter, "x");
        assert_eq!(greeter.name.text, "xsam");
        assert_eq!(greeter.field_position(), (1, None));
        // Ctrl+V asks for the clipboard, which arrives as one line.
        assert!(greeter.field_key(keysyms::KEY_v, CTRL).clipboard.paste);
        greeter.field_paste(true, "ie\n");
        assert_eq!(greeter.name.text, "xiesam");
        // Shift+End selects, and what is selected may be offered.
        let key = greeter.field_key(keysyms::KEY_End, SHIFT);
        assert_eq!(key.clipboard.selected.as_deref(), Some("sam"));
        assert_eq!(greeter.field_selected_text().as_deref(), Some("sam"));
        assert_eq!(greeter.login().as_deref(), Some("xiesam"));
        // Once named, a late paste for the name goes nowhere.
        greeter.named = true;
        greeter.field_paste(true, "late");
        assert!(greeter.field.is_empty() && greeter.name.text == "xiesam");
    }

    #[test]
    fn the_password_has_a_caret_but_is_never_offered() {
        let mut greeter = greeter(&["robin"]);
        greeter.focus = Panel::Clock;
        type_text(&mut greeter, "hunter");
        greeter.field_key(keysyms::KEY_Left, PLAIN);
        greeter.field_key(keysyms::KEY_Left, PLAIN);
        type_text(&mut greeter, "2");
        assert_eq!(greeter.field.as_str(), "hunt2er");
        // Drawn as one mask character for each, the caret among them.
        let shown = greeter.shown(10.0);
        assert_eq!(*shown.text, MASK.repeat(7));
        assert_eq!((shown.cursor, shown.anchor), (5 * MASK.len(), None));
        // Selected, it is neither copied nor offered to a middle click.
        let key = greeter.field_key(keysyms::KEY_a, CTRL);
        assert!(key.used && key.clipboard.selected.is_none());
        assert_eq!(greeter.shown(10.0).anchor, Some(0));
        assert!(!greeter.field_key(keysyms::KEY_c, CTRL).used);
        assert!(greeter.field_selected_text().is_none());
        // A paste replaces the selection; one of several lines is refused.
        assert!(greeter.field_key(keysyms::KEY_v, CTRL).clipboard.paste);
        greeter.field_paste(false, "correct horse\n");
        assert_eq!(greeter.field.as_str(), "correct horse");
        greeter.field_paste(false, "two\nlines");
        assert_eq!(greeter.field.as_str(), "correct horse");
        assert_eq!(greeter.focus, Panel::Login);
    }
}
