//! Key bindings on layouts without Latin letters, such as Russian or Greek.
//! Bindings name Latin keys (`Super+T`), which such a layout cannot type, so
//! the key in that place on a Latin layout stands in for them.

use smithay::input::keyboard::{Keycode, Keysym, KeysymHandle, Xkb, keysyms};

use crate::{
    config::{Config, Keyboard, Mods, lower},
    inject::Keys,
};

/// The keycodes xkb gives to an ordinary keyboard.
const KEYCODES: std::ops::RangeInclusive<u32> = 8..=255;

thread_local! {
    /// US, for keymaps without any Latin layout. Compiled on first use.
    static US_KEYS: Option<Keys> = Keys::new(&Keyboard { layout: Some("us".into()), ..Default::default() });
}

/// The keysyms a key press is looked up by in the bindings: `raw` without
/// modifiers first, so Super+Shift+1 is "1" and not "!", then `sym` with them.
/// The shortcuts of text fields go by `sym`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ShortcutKey {
    pub raw: u32,
    pub sym: u32,
}

impl ShortcutKey {
    fn bound(self, config: &Config, held: Mods) -> Option<u32> {
        [self.raw, self.sym].into_iter().find(|sym| config.lookup(held, *sym).is_some())
    }
}

/// What a key press means to key bindings and the shortcuts of text fields:
/// its own keysyms, or the key in its place on a Latin layout (`in_place`).
/// Typing without Ctrl, Alt or Super is left alone.
pub(crate) fn shortcut_key(config: &Config, nested: bool, held: Mods, handle: &KeysymHandle<'_>) -> ShortcutKey {
    let sym = handle.modified_sym().raw();
    let own = ShortcutKey { raw: handle.raw_syms().first().map_or(sym, |keysym| keysym.raw()), sym };
    if !(held.logo || held.ctrl || held.alt) {
        return own;
    }
    let mut bound = held;
    if nested && bound.alt && !bound.logo {
        bound.alt = false;
        bound.logo = true;
    }
    let Ok(xkb) = handle.xkb().lock() else { return own };
    let base = |code, layout| base_sym(&xkb, code, layout);
    in_place(config, bound, own, handle.raw_code(), xkb.active_layout().0, xkb.layouts().count() as u32, base)
}

/// Chooses between a key's `own` keysyms and the key in its place on a Latin
/// layout. A binding by place wins when the own keysym also has a place on the
/// Latin layout, and so a key that reaches it: Thai types a slash and a minus
/// where US has 2 and 3, which would otherwise have no key at all. A binding
/// that only the own layout can type, such as `Super+Cyrillic_ie`, wins over
/// the place.
fn in_place(
    config: &Config,
    held: Mods,
    own: ShortcutKey,
    code: Keycode,
    active: u32,
    layouts: u32,
    base: impl Fn(Keycode, u32) -> Option<Keysym>,
) -> ShortcutKey {
    let Some(latin) = latin_layout(code, active, layouts, &base) else { return own };
    let latin_sym = |code| match latin {
        Latin::Layout(layout) => base(code, layout),
        Latin::BuiltinUs => US_KEYS.with(|us_keys| us_keys.as_ref().and_then(|keys| keys.base_sym(code, 0))),
    };
    let Some(place) = latin_sym(code).map(Keysym::raw) else { return own };
    if let Some(bound) = own.bound(config, held) {
        let has_place =
            || KEYCODES.map(Keycode::new).any(|code| latin_sym(code).is_some_and(|sym| sym.raw() == lower(bound)));
        if config.lookup(held, place).is_none() || !has_place() {
            return own;
        }
    }
    ShortcutKey { raw: place, sym: place }
}

fn base_sym(xkb: &Xkb, code: Keycode, layout: u32) -> Option<Keysym> {
    xkb.raw_syms_for_key_in_layout(code, smithay::input::keyboard::Layout(layout)).first().copied()
}

/// The layout that gives keys their place.
enum Latin {
    Layout(u32),
    BuiltinUs,
}

/// The keymap's first Latin layout, or US when it has none. None when the
/// `active` layout is Latin itself, and for keys that type nothing, which are
/// the same on every layout.
fn latin_layout(
    code: Keycode,
    active: u32,
    layouts: u32,
    base: impl Fn(Keycode, u32) -> Option<Keysym>,
) -> Option<Latin> {
    if !base(code, active)?.key_char().is_some_and(|character| !character.is_control()) {
        return None;
    }
    let latin = |layout: u32| {
        KEYCODES.map(Keycode::new).any(|code| base(code, layout).is_some_and(|sym| sym.raw() == keysyms::KEY_a))
    };
    if latin(active) {
        return None;
    }
    Some((0..layouts).find(|layout| latin(*layout)).map_or(Latin::BuiltinUs, Latin::Layout))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test setup and assertions should fail immediately on unexpected errors")]
mod tests {
    use super::*;
    use crate::{commands::Command, input::Action};

    /// Keycodes of the keys that have these characters on a US keyboard.
    const KEY_1: u32 = 10;
    const KEY_2: u32 = 11;
    const KEY_3: u32 = 12;
    const KEY_T: u32 = 28;
    const KEY_Y: u32 = 29;
    const KEY_L: u32 = 46;
    const KEY_C: u32 = 54;
    const KEY_SLASH: u32 = 61;
    const KEY_LEFT: u32 = 113;

    const SUPER: Mods = Mods { logo: true, ctrl: false, alt: false, shift: false };

    /// What `code` is looked up by, pressed with `held` on the `active` layout.
    fn press(config: &Config, layout: &str, active: u32, held: Mods, code: u32) -> ShortcutKey {
        let keys = Keys::new(&Keyboard { layout: Some(layout.into()), ..Default::default() }).unwrap();
        let layouts = layout.split(',').count() as u32;
        let code = Keycode::new(code);
        let raw = keys.base_sym(code, active).unwrap().raw();
        let own = ShortcutKey { raw, sym: raw };
        in_place(config, held, own, code, active, layouts, |code, layout| keys.base_sym(code, layout))
    }

    /// The keysym of the key in the place of `code`, without any bindings.
    fn latin_of(layout: &str, active: u32, code: u32) -> u32 {
        let config = Config::parse("[general]\ndefault_binds = false\n[binds]").unwrap();
        press(&config, layout, active, SUPER, code).raw
    }

    /// The command a press runs, looked up as `handle_key` does.
    fn command(config: &Config, layout: &str, held: Mods, code: u32) -> Option<Vec<Command>> {
        let key = press(config, layout, 0, held, code);
        config.lookup(held, key.raw).or_else(|| config.lookup(held, key.sym)).map(<[Command]>::to_vec)
    }

    #[test]
    fn default_shortcuts_are_found_on_a_russian_layout() {
        let config = Config::default_config();
        for (code, action) in [(KEY_T, Action::Spawn), (KEY_C, Action::Close), (KEY_L, Action::Lock)] {
            assert_eq!(command(&config, "ru", SUPER, code), Some(vec![Command::Action(action)]));
        }
        // Types a period there, but is still the key for Super+slash.
        assert_eq!(latin_of("ru", 0, KEY_SLASH), keysyms::KEY_slash);
    }

    #[test]
    fn every_default_shortcut_keeps_its_place_on_layouts_without_latin_letters() {
        let config = Config::default_config();
        let shifted = Mods { shift: true, ..SUPER };
        for layout in ["th", "ru", "gr", "il", "ara", "ua", "ge"] {
            for held in [SUPER, shifted] {
                for code in KEY_1..=KEY_SLASH {
                    let expected = command(&config, "us", held, code);
                    if expected.is_some() {
                        assert_eq!(command(&config, layout, held, code), expected, "{layout}, {held:?}, key {code}");
                    }
                }
            }
        }
    }

    #[test]
    fn thai_punctuation_does_not_hide_the_bookmarks() {
        let config = Config::default_config();
        // These type a slash and a minus, which are bound as well.
        for (code, own, number) in [(KEY_2, keysyms::KEY_slash, "2"), (KEY_3, keysyms::KEY_minus, "3")] {
            let keys = Keys::new(&Keyboard { layout: Some("th".into()), ..Default::default() }).unwrap();
            assert_eq!(keys.base_sym(Keycode::new(code), 0).unwrap().raw(), own);
            assert!(config.lookup(SUPER, own).is_some());
            let expected = Config::parse(&format!("[binds]\n\"Super+{number}\" = \"go {number}\"")).unwrap();
            let expected = expected.lookup(SUPER, keysyms::KEY_0 + number.parse::<u32>().unwrap()).unwrap().to_vec();
            assert_eq!(command(&config, "th", SUPER, code), Some(expected));
        }
    }

    #[test]
    fn bindings_on_a_layouts_own_keys_still_work() {
        // Only the Russian layout can type this, so it wins over Super+T.
        let config = Config::parse("[binds]\n\"Super+Cyrillic_ie\" = \"close\"").unwrap();
        assert_eq!(command(&config, "ru", SUPER, KEY_T), Some(vec![Command::Action(Action::Close)]));
        // With nothing bound in its place, a key keeps its own binding.
        let config = Config::parse("[binds]\n\"Super+2\" = \"none\"").unwrap();
        assert_eq!(press(&config, "th", 0, SUPER, KEY_2).raw, keysyms::KEY_slash);
    }

    #[test]
    fn latin_layouts_and_keys_without_text_are_left_alone() {
        for (layout, sym) in [("us", keysyms::KEY_y), ("de", keysyms::KEY_z), ("fr", keysyms::KEY_y)] {
            assert_eq!(latin_of(layout, 0, KEY_Y), sym, "{layout}");
        }
        assert_eq!(latin_of("fr,us", 0, KEY_2), keysyms::KEY_eacute);
        assert_eq!(latin_of("ru", 0, KEY_LEFT), keysyms::KEY_Left);
    }

    #[test]
    fn the_latin_layout_beside_it_comes_before_us() {
        assert_eq!(latin_of("de,ru", 1, KEY_Y), keysyms::KEY_z);
        assert_eq!(latin_of("ru,us", 0, KEY_Y), keysyms::KEY_y);
        assert_eq!(latin_of("ru,gr", 1, KEY_Y), keysyms::KEY_y);
    }
}
