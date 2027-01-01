//! What a backend passes on: fingers and keys, in dp.

use mship_liquid::geom::Vec2;

#[derive(Debug, Clone, PartialEq)]
pub enum Input {
    /// one finger (the first; the backend ignores others)
    Down(Vec2),
    Move(Vec2),
    Up(Vec2),
    /// the system took the touch away
    Cancel,
    /// a mouse wheel on the PC: where, and dp down
    Wheel(Vec2, f32),
    /// typed text, from any keyboard
    Text(String),
    Key(Key),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Enter,
    Backspace,
    Delete,
    Left,
    Right,
    Home,
    End,
    /// Escape, or the phone's back
    Back,
}
