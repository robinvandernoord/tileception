//! The login field: the name of someone not listed, as a [`TextInput`], and
//! the password, as a [`SecretField`]. Both edit as every other field does
//! (see the Text fields section of AGENTS.md): keys go to their `key`, a
//! paste to `paste` or `insert`, and the pointer to `press`. The greeter's
//! own keys are only Enter, Escape, Tab and its panels' lists.

use tileception_core::{Point, Rect};
use zeroize::Zeroizing;

use super::{Auth, Greeter, greetd::Prompt, settings::Panel};
use crate::{Tileception, config::Mods, launcher::Paste, text_input::Key};

/// What a masked password shows for each of its characters.
pub(super) const MASK: &str = "\u{2022}";
/// The field's text is drawn this much larger than the theme's.
pub(super) const TEXT_SCALE: f32 = 1.1;
/// A password's mask is drawn larger still, so its dots read at a glance.
const MASK_SCALE: f32 = 1.5;

/// The field's text as drawn by `text::field`: a mask of one character for
/// each of a password's, so a password never reaches the text cache.
pub(super) struct Shown {
    pub text: Zeroizing<String>,
    pub size: f32,
    /// The caret and the selection's other end, as byte offsets in `text`.
    pub cursor: usize,
    pub anchor: Option<usize>,
}

impl Greeter {
    /// Keys type the name of someone not listed, rather than a password.
    pub(super) fn naming(&self) -> bool {
        self.other() && !self.named
    }

    /// The answer PAM asked for may be shown, such as a one-time code.
    pub(super) fn shows_answer(&self) -> bool {
        matches!(self.auth, Auth::Asking { prompt: Prompt::Visible, .. })
    }

    /// Nothing is typed in the field keys go to.
    pub(super) fn typed_nothing(&self) -> bool {
        if self.naming() { self.name.text.is_empty() } else { self.field.is_empty() }
    }

    /// Gives the field keys go to a key: see `text_input`.
    pub(super) fn field_key(&mut self, sym: u32, mods: Mods) -> Key {
        if self.naming() { self.name.key(&mut self.compose, sym, mods) } else { self.field.key(sym, mods) }
    }

    /// The caret and the selection's anchor of the field keys go to.
    pub(super) fn field_position(&self) -> (usize, Option<usize>) {
        if self.naming() { (self.name.cursor, self.name.anchor) } else { self.field.caret() }
    }

    /// Where a paste for the field keys go to is wanted: a late one goes
    /// nowhere once the field has changed from name to password.
    pub(super) fn paste_target(&self) -> Paste {
        Paste::Greeter(self.naming())
    }

    /// Pasted text for the name (`name`) or the password, as one line.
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

    /// What the field shows and where its caret is, its text being drawn
    /// at `font_size` times [`TEXT_SCALE`].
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

    /// The pointer pressed `x_pos` from the left of the field's text, drawn
    /// `width` wide. `extend` is for a drag, or a press with Shift.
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
        let offset = text.field_hit(&shown.text, font, shown.size, width, shown.cursor, x_pos);
        if self.naming() {
            self.name.press(offset, extend);
        } else if self.shows_answer() {
            let character = shown.text[..offset.min(shown.text.len())].chars().count();
            self.field.press(character, extend);
        } else {
            self.field.press(offset / MASK.len(), extend);
        }
    }

    /// What is selected, to offer as the primary selection: never any of a
    /// password.
    fn field_selected_text(&self) -> Option<String> {
        self.naming().then(|| self.name.selected_text()).flatten()
    }
}

/// The login field and its button, for the pointer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Pointer {
    Field,
    Submit,
}

impl crate::ui::PointerAction for Pointer {
    fn activate(&self, state: &mut Tileception, _rect: Rect, point: Point) {
        match self {
            Pointer::Field => {
                // The press places the caret, and a drag on from it selects.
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
    /// The login field or its button under the pointer, unless the launcher
    /// is open over them.
    pub(crate) fn greeter_pointer_target(&self, point: Point) -> Option<crate::ui::PointerTarget> {
        let (field, submit) = self.greeter_field_place()?;
        if submit.contains(point) {
            return Some(crate::ui::PointerTarget::button(submit, Pointer::Submit));
        }
        field
            .contains(point)
            .then(|| crate::ui::PointerTarget::new(field, Pointer::Field, smithay::input::pointer::CursorIcon::Text))
    }

    /// Places the caret where the field was pressed; `extend` selects.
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

    /// The pointer moved with the button held since a press in the field:
    /// it selects.
    pub(super) fn greeter_drag(&mut self, point: Point) -> bool {
        if !self.greeter.as_deref().is_some_and(|greeter| greeter.selecting) {
            return false;
        }
        self.greeter_caret(point, true);
        self.schedule_render();
        true
    }

    /// The main button came up: a button pressed before activates, and a
    /// selection made in the field becomes the primary selection.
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

    /// The middle button went down: in the field, it pastes the primary
    /// selection at the pointer.
    pub fn greeter_middle_click(&mut self) {
        let point = Point::new(self.pointer.x, self.pointer.y);
        if self.greeter_pointer_target(point).is_some_and(|target| target.middle_click(self, point)) {
            self.schedule_render();
        }
    }

    /// Text pasted into the name (`name`) or the password.
    pub(crate) fn greeter_insert_paste(&mut self, name: bool, text: &str) {
        if let Some(greeter) = self.greeter.as_deref_mut() {
            greeter.field_paste(name, text);
        }
    }

    /// Gives the login field a key and does what it asks of the clipboard.
    /// Returns what the key did.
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
