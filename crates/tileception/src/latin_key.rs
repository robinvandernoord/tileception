//! Key bindings on layouts without Latin letters, such as Russian or Greek.
//! Bindings name Latin keys (`Super+T`), which such a layout cannot type, so
//! the key in that place on a Latin layout stands in for them.

use smithay::input::keyboard::{Keycode, Keysym, KeysymHandle, Xkb, keysyms};

use crate::{config::Config, config::Keyboard, config::Mods, inject::Keys};

/// The keycodes xkb gives to an ordinary keyboard.
const KEYCODES: std::ops::RangeInclusive<u32> = 8..=255;

thread_local! {
    /// US, for keymaps without any Latin layout. Compiled on first use.
    static US_KEYS: Option<Keys> = Keys::new(&Keyboard { layout: Some("us".into()), ..Default::default() });
}

/// What a key press means to key bindings and the shortcuts of text fields:
/// `sym`, unless it is a shortcut nothing is bound to on a layout without
/// Latin letters. Typing without Ctrl, Alt or Super is left alone.
pub(crate) fn shortcut_sym(config: &Config, nested: bool, held: Mods, handle: &KeysymHandle<'_>) -> u32 {
    let sym = handle.modified_sym().raw();
    if !(held.logo || held.ctrl || held.alt) {
        return sym;
    }
    let raw = handle.raw_syms().first().map_or(sym, |keysym| keysym.raw());
    let mut bound = held;
    if nested && bound.alt && !bound.logo {
        bound.alt = false;
        bound.logo = true;
    }
    if config.lookup(bound, raw).is_some() || config.lookup(bound, sym).is_some() {
        return sym;
    }
    let Ok(xkb) = handle.xkb().lock() else { return sym };
    let base = |code, layout| base_sym(&xkb, code, layout);
    latin_sym(handle.raw_code(), xkb.active_layout().0, xkb.layouts().count() as u32, base).unwrap_or(sym)
}

fn base_sym(xkb: &Xkb, code: Keycode, layout: u32) -> Option<Keysym> {
    xkb.raw_syms_for_key_in_layout(code, smithay::input::keyboard::Layout(layout)).first().copied()
}

/// The unshifted keysym of `code` on the keymap's first Latin layout, or on US
/// when it has none. None when the `active` layout is Latin itself, and for
/// keys that type nothing, which are the same on every layout.
fn latin_sym(code: Keycode, active: u32, layouts: u32, base: impl Fn(Keycode, u32) -> Option<Keysym>) -> Option<u32> {
    if !base(code, active)?.key_char().is_some_and(|character| !character.is_control()) {
        return None;
    }
    let latin = |layout: u32| {
        KEYCODES.map(Keycode::new).any(|code| base(code, layout).is_some_and(|sym| sym.raw() == keysyms::KEY_a))
    };
    if latin(active) {
        return None;
    }
    let sym = match (0..layouts).find(|layout| latin(*layout)) {
        Some(layout) => base(code, layout),
        None => US_KEYS.with(|us_keys| us_keys.as_ref().and_then(|keys| keys.base_sym(code, 0))),
    };
    sym.map(Keysym::raw)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test setup and assertions should fail immediately on unexpected errors")]
mod tests {
    use super::*;
    use crate::{commands::Command, input::Action};

    /// Keycodes of the keys that have these letters on a US keyboard.
    const KEY_T: u32 = 28;
    const KEY_Y: u32 = 29;
    const KEY_L: u32 = 46;
    const KEY_C: u32 = 54;
    const KEY_SLASH: u32 = 61;
    const KEY_LEFT: u32 = 113;

    fn latin_of(layout: &str, active: u32, code: u32) -> Option<u32> {
        let keys = Keys::new(&Keyboard { layout: Some(layout.into()), ..Default::default() }).unwrap();
        let layouts = layout.split(',').count() as u32;
        latin_sym(Keycode::new(code), active, layouts, |code, layout| keys.base_sym(code, layout))
    }

    #[test]
    fn default_shortcuts_are_found_on_a_russian_layout() {
        let config = Config::default_config();
        let logo = Mods { logo: true, ..Mods::default() };
        for (code, action) in [(KEY_T, Action::Spawn), (KEY_C, Action::Close), (KEY_L, Action::Lock)] {
            let sym = latin_of("ru", 0, code).unwrap();
            assert_eq!(config.lookup(logo, sym), Some(&[Command::Action(action)][..]));
        }
        // Types a period there, but is still the key for Super+slash.
        assert_eq!(latin_of("ru", 0, KEY_SLASH), Some(keysyms::KEY_slash));
    }

    #[test]
    fn latin_layouts_and_keys_without_text_are_left_alone() {
        for layout in ["us", "de", "fr"] {
            assert_eq!(latin_of(layout, 0, KEY_Y), None, "{layout}");
        }
        assert_eq!(latin_of("us,ru", 0, KEY_T), None);
        assert_eq!(latin_of("ru", 0, KEY_LEFT), None);
    }

    #[test]
    fn the_latin_layout_beside_it_comes_before_us() {
        assert_eq!(latin_of("de,ru", 1, KEY_Y), Some(keysyms::KEY_z));
        assert_eq!(latin_of("ru,us", 0, KEY_Y), Some(keysyms::KEY_y));
        assert_eq!(latin_of("ru,gr", 1, KEY_Y), Some(keysyms::KEY_y));
    }
}
