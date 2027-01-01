//! The theme: `theme.toml` (built in, and commented there), and the user's own file over it, value by value.

use crate::geom::Color;
use crate::scene::Material;

/// The built-in theme, and the documentation of every value.
pub const BUILT_IN: &str = include_str!("../theme.toml");

#[derive(Debug, Clone, PartialEq)]
pub struct Theme {
    pub layout: Layout,
    pub light: Light,
    pub background: Background,
    pub text: TextStyle,
    pub liquid: Liquid,
    pub glass: GlassStyles,
    pub icon: Icon,
    pub motion: Motion,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Layout {
    pub width_dp: f32,
    pub margin: f32,
    pub pill_height: f32,
    pub pill_radius: f32,
    pub pill_gap: f32,
    pub icon_size: f32,
    pub launch_size: f32,
    pub edit_size: f32,
    pub touch_min: f32,
    pub round_button: f32,
    pub status_height: f32,
    pub sheet_radius: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Light {
    pub x: f32,
    pub y: f32,
    pub height: f32,
    pub strength: f32,
    pub color: Color,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Background {
    pub top: Color,
    pub bottom: Color,
    pub light_a: Color,
    pub light_b: Color,
    pub light_c: Color,
    pub light_strength: f32,
    pub grain: f32,
    pub parallax: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextStyle {
    pub bright: Color,
    pub normal: Color,
    pub dim: Color,
    pub off: Color,
    pub warn: Color,
    pub error: Color,
    pub glow: f32,
    pub title_dot: f32,
    pub name_dot: f32,
    pub body_dot: f32,
    pub small_dot: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Liquid {
    pub drop: f32,
    pub melt: f32,
    pub edge: f32,
    pub highlight: f32,
    pub depth: f32,
    pub flow_time: f32,
    pub flow_bounce: f32,
    pub flow_spread: f32,
    pub flow_swell: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Icon {
    pub off_saturation: f32,
    pub off_opacity: f32,
    pub asleep_saturation: f32,
    pub asleep_opacity: f32,
    pub symbol_on: Color,
    pub symbol_off: Color,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Motion {
    pub press_scale: f32,
    pub press_time: f32,
    pub spring_time: f32,
    pub spring_damping: f32,
    pub state_time: f32,
    pub melt_distance: f32,
    pub wave_height: f32,
    pub wave_speed: f32,
    pub scroll_friction: f32,
    pub toast_time: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GlassStyles {
    pub on: Material,
    pub asleep: Material,
    pub off: Material,
    pub failed: Material,
    pub button: Material,
    pub sheet: Material,
}
