//! What a backend passes on: fingers and keys, in dp.

use mship_liquid::geom::Vec2;

#[derive(Debug, Clone, PartialEq)]
pub enum Input {
    /// the first finger
    Down(Vec2),
    Move(Vec2),
    Up(Vec2),
    /// every finger that comes while another is down, by its number; only the screen's keyboard cares (two thumbs)
    Extra(i32, Touch, Vec2),
    /// the system took the touch away: all fingers
    Cancel,
    /// a mouse wheel on the PC: where, and dp down
    Wheel(Vec2, f32),
    /// a key of any keyboard, a real one or the one on the screen: [`Stroke::plain`] is what it means but in a terminal
    Stroke(Stroke),
    /// typed text
    Text(String),
    Key(Key),
    /// what changes or moves in a text, beyond single keys
    Edit(Edit),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edit {
    /// the cursor; true: the selection grows with it
    Move(Step, bool),
    /// from the cursor to there; with a selection: that
    Delete(Step),
    /// the cursor (false) or the selection's moving end (true) before this character
    To(usize, bool),
    Select(usize, usize),
    All,
    Word(usize),
    Cut,
    Copy,
    Paste,
    Undo,
    Redo,
}

/// How far; minus: to the left.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Chars(i32),
    Words(i32),
    Start,
    End,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Touch {
    Down,
    Move,
    Up,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Enter,
    Backspace,
    Delete,
    Insert,
    Tab,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    PageUp,
    PageDown,
    /// F1 is 1
    F(u8),
    /// only in a [`Stroke`]: elsewhere it is [`Key::Back`]
    Escape,
    /// the phone's back
    Back,
}

/// Held, or latched on the screen's keyboard, while another key is pressed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Mods {
    pub ctrl: bool,
    pub alt: bool,
    /// already in the text of a letter; for the other keys
    pub shift: bool,
    /// the key with the logo
    pub logo: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Typed {
    /// what the key writes, without what Ctrl and Alt make of it
    Text(String),
    Key(Key),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Stroke {
    pub typed: Typed,
    pub mods: Mods,
}

impl Stroke {
    pub fn text(s: impl Into<String>, mods: Mods) -> Stroke {
        Stroke { typed: Typed::Text(s.into()), mods }
    }

    pub fn key(k: Key, mods: Mods) -> Stroke {
        Stroke { typed: Typed::Key(k), mods }
    }

    /// Text and keys as fields and pages know them. None: a shortcut, which writes nothing.
    pub fn plain(self) -> Option<Input> {
        let command = self.mods.ctrl || self.mods.alt || self.mods.logo;
        match self.typed {
            Typed::Text(_) if command => None,
            Typed::Text(t) => Some(Input::Text(t)),
            Typed::Key(Key::Escape) => Some(Input::Key(Key::Back)),
            Typed::Key(k) => Some(Input::Key(k)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shortcut_writes_nothing_and_escape_goes_back() {
        let ctrl = Mods { ctrl: true, ..Mods::default() };
        assert_eq!(Stroke::text("c", ctrl).plain(), None);
        assert_eq!(Stroke::text("C", Mods { shift: true, ..Mods::default() }).plain(), Some(Input::Text("C".into())));
        assert_eq!(Stroke::key(Key::Escape, Mods::default()).plain(), Some(Input::Key(Key::Back)));
        assert_eq!(Stroke::key(Key::Left, ctrl).plain(), Some(Input::Key(Key::Left)));
    }
}
