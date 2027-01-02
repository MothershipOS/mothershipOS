//! Keys as [`Input::Stroke`], by a keymap (xkbcommon): the compositor's in a window on a PC, our own on the phone. Repeating a held key is our work.
//! Nothing here knows Wayland.

use xkbcommon::xkb::{self, Keycode, Keysym, compose, keysyms as k};

use crate::input::{Input, Key, Mods, Stroke};

pub struct Keyboard {
    context: xkb::Context,
    state: Option<xkb::State>,
    /// dead keys; None: the locale has none (the phone's)
    compose: Option<compose::State>,
    /// repeats a second, and the wait before the first (s); 0: never
    rate: f64,
    delay: f64,
    held: Option<Held>,
}

struct Held {
    key: u32,
    input: Input,
    at: f64,
}

impl Keyboard {
    pub fn new() -> Keyboard {
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let locale = ["LC_ALL", "LC_CTYPE", "LANG"].iter().filter_map(std::env::var_os).find(|v| !v.is_empty());
        let compose = locale
            .and_then(|l| compose::Table::new_from_locale(&context, &l, compose::COMPILE_NO_FLAGS).ok())
            .map(|t| compose::State::new(&t, compose::STATE_NO_FLAGS));
        Keyboard { context, state: None, compose, rate: 25.0, delay: 0.6, held: None }
    }

    /// The layout for the keys themselves: XKB_DEFAULT_LAYOUT and its like, else a US keyboard.
    pub fn names(&mut self) {
        let map = xkb::Keymap::new_from_names(&self.context, "", "", "", "", None, xkb::KEYMAP_COMPILE_NO_FLAGS);
        self.take(map);
    }

    /// [`Keyboard::key`] where nobody else says which modifiers are down.
    pub fn press(&mut self, key: u32, down: bool, now: f64) -> Option<Input> {
        let i = self.key(key, down, now);
        if let Some(s) = &mut self.state {
            s.update_key(Keycode::new(key + 8), if down { xkb::KeyDirection::Down } else { xkb::KeyDirection::Up });
        }
        i
    }

    #[cfg(feature = "window")]
    pub fn keymap(&mut self, fd: std::os::fd::OwnedFd, size: u32) {
        // the descriptor is the compositor's keymap, `size` bytes of it: mapped privately, as the protocol says
        let map = unsafe { xkb::Keymap::new_from_fd(&self.context, fd, size as usize, xkb::KEYMAP_FORMAT_TEXT_V1, xkb::KEYMAP_COMPILE_NO_FLAGS) };
        self.take(map.ok().flatten());
    }

    fn take(&mut self, map: Option<xkb::Keymap>) {
        if map.is_none() {
            log::warn!("keyboard: a keymap that can't be read, its keys do nothing");
        }
        self.state = map.map(|m| xkb::State::new(&m));
        self.held = None;
    }

    #[cfg(any(feature = "window", test))]
    pub fn repeat(&mut self, rate: i32, delay_ms: i32) {
        (self.rate, self.delay) = (rate.max(0) as f64, delay_ms.max(0) as f64 / 1000.0);
    }

    #[cfg(any(feature = "window", test))]
    pub fn mods(&mut self, depressed: u32, latched: u32, locked: u32, group: u32) {
        if let Some(s) = &mut self.state {
            s.update_mask(depressed, latched, locked, 0, 0, group);
        }
    }

    /// `key`: the kernel's code.
    pub fn key(&mut self, key: u32, down: bool, now: f64) -> Option<Input> {
        if !down {
            self.held.take_if(|h| h.key == key);
            return None;
        }
        let code = Keycode::new(key + 8);
        let s = self.state.as_ref()?;
        let sym = s.key_get_one_sym(code);
        let on = |m: &str| s.mod_name_is_active(m, xkb::STATE_MODS_EFFECTIVE);
        let mods = Mods { ctrl: on(xkb::MOD_NAME_CTRL), alt: on(xkb::MOD_NAME_ALT), shift: on(xkb::MOD_NAME_SHIFT), logo: on(xkb::MOD_NAME_LOGO) };
        // not the key's own text: with Ctrl that is a control character
        let mut text = xkb::keysym_to_utf8(sym).trim_end_matches('\0').to_string();
        if let Some(c) = &mut self.compose
            && c.feed(sym) == compose::FeedResult::Accepted
        {
            match c.status() {
                compose::Status::Composing => return None,
                compose::Status::Composed => {
                    text = c.utf8().unwrap_or_default();
                    c.reset();
                }
                compose::Status::Cancelled => {
                    c.reset();
                    return None;
                }
                compose::Status::Nothing => {}
            }
        }
        let input = Input::Stroke(translate(sym, &text, mods)?);
        if self.rate > 0.0 && s.get_keymap().key_repeats(code) {
            self.held = Some(Held { key, input: input.clone(), at: now + self.delay });
        }
        Some(input)
    }

    /// The window lost the keyboard: what is held is let go elsewhere.
    pub fn leave(&mut self) {
        self.held = None;
        if let Some(c) = &mut self.compose {
            c.reset();
        }
    }

    /// When the held key repeats next.
    pub fn due(&self) -> Option<f64> {
        self.held.as_ref().map(|h| h.at)
    }

    pub fn repeated(&mut self, now: f64) -> Option<Input> {
        let h = self.held.as_mut().filter(|h| h.at <= now)?;
        // from now on, not from when it was due: after a pause one letter comes, not all of them
        h.at = now + 1.0 / self.rate;
        Some(h.input.clone())
    }
}

/// What a key means. None: nothing by itself (Shift, a key for the volume).
pub fn translate(sym: Keysym, text: &str, mods: Mods) -> Option<Stroke> {
    let key = match sym.raw() {
        k::KEY_Return | k::KEY_KP_Enter | k::KEY_ISO_Enter => Key::Enter,
        k::KEY_BackSpace => Key::Backspace,
        // Shift+Tab is a key of its own
        k::KEY_Tab | k::KEY_KP_Tab | k::KEY_ISO_Left_Tab => Key::Tab,
        k::KEY_Delete | k::KEY_KP_Delete => Key::Delete,
        k::KEY_Insert | k::KEY_KP_Insert => Key::Insert,
        k::KEY_Left | k::KEY_KP_Left => Key::Left,
        k::KEY_Right | k::KEY_KP_Right => Key::Right,
        k::KEY_Up | k::KEY_KP_Up => Key::Up,
        k::KEY_Down | k::KEY_KP_Down => Key::Down,
        k::KEY_Home | k::KEY_KP_Home => Key::Home,
        k::KEY_End | k::KEY_KP_End => Key::End,
        k::KEY_Prior | k::KEY_KP_Prior => Key::PageUp,
        k::KEY_Next | k::KEY_KP_Next => Key::PageDown,
        f @ k::KEY_F1..=k::KEY_F12 => Key::F((f - k::KEY_F1 + 1) as u8),
        k::KEY_Escape => Key::Escape,
        k::KEY_XF86Back => Key::Back,
        _ => {
            let typed = !text.is_empty() && !text.chars().any(char::is_control);
            return typed.then(|| Stroke::text(text, mods));
        }
    };
    Some(Stroke::key(key, mods))
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: u32 = 30;
    const SHIFT: u32 = 42;
    const BACKSPACE: u32 = 14;
    const TAB: u32 = 15;

    fn text(s: &str) -> Option<Input> {
        Some(Input::Stroke(Stroke::text(s, Mods::default())))
    }

    fn pressed(k: Key) -> Option<Input> {
        Some(Input::Stroke(Stroke::key(k, Mods::default())))
    }

    /// None: this machine has no keyboard layouts (a build container)
    fn keyboard() -> Option<Keyboard> {
        let mut kb = Keyboard { compose: None, ..Keyboard::new() };
        let map = xkb::Keymap::new_from_names(&kb.context, "evdev", "pc105", "us", "", None, xkb::KEYMAP_COMPILE_NO_FLAGS)?;
        kb.take(Some(map));
        Some(kb)
    }

    #[test]
    fn letters_are_text_and_the_rest_are_keys() {
        let Some(mut kb) = keyboard() else { return };
        assert_eq!(kb.key(A, true, 0.0), text("a"));
        assert_eq!(kb.key(BACKSPACE, true, 0.0), pressed(Key::Backspace));
        assert_eq!(kb.key(1, true, 0.0), pressed(Key::Escape));
        assert_eq!(kb.key(SHIFT, true, 0.0), None);
        kb.mods(1, 0, 0, 0);
        let shift = Mods { shift: true, ..Mods::default() };
        assert_eq!(kb.key(A, true, 0.0), Some(Input::Stroke(Stroke::text("A", shift))));
        assert_eq!(kb.key(TAB, true, 0.0), Some(Input::Stroke(Stroke::key(Key::Tab, shift))));
        // Ctrl+A is its letter, no control character
        kb.mods(4, 0, 0, 0);
        assert_eq!(kb.key(A, true, 0.0), Some(Input::Stroke(Stroke::text("a", Mods { ctrl: true, ..Mods::default() }))));
        kb.mods(0, 0, 0, 0);
        assert_eq!((kb.key(68, true, 0.0), kb.key(103, true, 0.0)), (pressed(Key::F(10)), pressed(Key::Up)));
        // the keypad's digits are text only while Num Lock is on
        assert_eq!(kb.key(72, true, 0.0), pressed(Key::Up));
        kb.mods(0, 0, 16, 0);
        assert_eq!(kb.key(72, true, 0.0), text("8"));
    }

    #[test]
    fn a_held_key_repeats_until_it_is_let_go() {
        let Some(mut kb) = keyboard() else { return };
        kb.repeat(20, 500);
        kb.key(A, true, 1.0);
        assert_eq!(kb.due(), Some(1.5));
        assert_eq!(kb.repeated(1.4), None);
        assert_eq!(kb.repeated(1.5), text("a"));
        // a long pause: one letter, then the normal pace
        assert!(kb.repeated(9.0).is_some() && kb.repeated(9.01).is_none());
        // another key let go changes nothing, its own ends it
        kb.key(BACKSPACE, false, 9.0);
        assert!(kb.due().is_some());
        kb.key(A, false, 9.0);
        assert_eq!(kb.due(), None);
        // Shift never repeats, a rate of 0 repeats nothing
        kb.key(SHIFT, true, 9.0);
        assert_eq!(kb.due(), None);
        kb.repeat(0, 500);
        kb.key(A, true, 9.0);
        assert_eq!(kb.due(), None);
    }

    #[test]
    fn the_keys_themselves_know_their_modifiers() {
        let Some(mut kb) = keyboard() else { return };
        let mut tap = |kb: &mut Keyboard, k: u32| {
            let i = kb.press(k, true, 0.0);
            kb.press(k, false, 0.0);
            i
        };
        assert_eq!(tap(&mut kb, A), text("a"));
        kb.press(SHIFT, true, 0.0);
        assert_eq!(tap(&mut kb, A), Some(Input::Stroke(Stroke::text("A", Mods { shift: true, ..Mods::default() }))));
        kb.press(SHIFT, false, 0.0);
        // Caps Lock stays
        tap(&mut kb, 58);
        assert_eq!(tap(&mut kb, A), text("A"));
        tap(&mut kb, 58);
        assert_eq!(tap(&mut kb, A), text("a"));
    }

    #[test]
    fn a_keyboard_without_a_keymap_does_nothing() {
        let mut kb = Keyboard::new();
        assert_eq!(kb.key(A, true, 0.0), None);
        kb.mods(1, 0, 0, 0);
    }
}
