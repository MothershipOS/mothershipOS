//! What the UI emits each frame: a flat list, drawn in order, in dp. The renderer keeps what is expensive (text fields,
//! pictures, the blurred backdrop) between frames by the identities given here, so emitting everything again is cheap and a
//! frame that equals the last one needs no frame at all.

use std::sync::Arc;

use crate::geom::{Color, Rect, Vec2};
use crate::series::Series;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Scene {
    /// the screen in dp
    pub size: Vec2,
    /// scrolls the background a little against the content (dp); the background moves with nothing else
    pub parallax: f32,
    /// moves the theme's light (x, y of `[light]` added to): (0, 0) until something like the phone's tilt drives it
    pub tilt: Vec2,
    pub items: Vec<Item>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Item {
    Glass(Glass),
    Text(Text),
    Picture(Picture),
    Solid(Solid),
    Grid(Grid),
    Graph(Graph),
    /// what follows, until [`Item::Pop`], is clipped, moved and faded as one
    Push(Layer),
    Pop,
    /// everything before this is the backdrop of what comes after it, blurred and darkened (a sheet over a page). `blur`: how
    /// much of the blurred picture lies over the sharp one, 0..1. The page below is drawn once and kept until an item on it
    /// changes: it costs next to nothing as long as it rests. It is blurred from the second frame on when `blur` begins near 0.
    /// Outside of layers
    Backdrop { blur: f32, dim: Color },
    /// everything before this rests, what comes after it moves: as [`Item::Backdrop`], but seen as it is. For a small thing that
    /// moves all the time on a full screen. Outside of layers
    Still,
}

/// One body of glass. Its shapes flow together where they come close, like drops.
#[derive(Debug, Clone, PartialEq)]
pub struct Glass {
    pub shapes: Vec<Shape>,
    /// how far apart shapes still flow together (dp); 0: not at all
    pub melt: f32,
    pub material: Material,
    /// a finger on it: where, and how much (0..1); the glass gives way and lights up there
    pub press: Option<(Vec2, f32)>,
    /// liquid standing in the first shape (a VM that starts or stops)
    pub fill: Option<Fill>,
}

/// At most this many shapes in one [`Glass`].
pub const MAX_SHAPES: usize = 8;

/// A rounded rectangle, its own tint over the material's.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Shape {
    pub rect: Rect,
    pub radius: f32,
    pub tint: Color,
}

/// How a glass looks. All of it can move between two states ([`Material::mix`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Material {
    pub tint: Color,
    /// how blurred what lies behind is, 0 (clear) .. 1 (frosted)
    pub frost: f32,
    /// how thick the glass is (dp): how deep it looks, and how far it bends what lies behind
    pub thickness: f32,
    /// the width of its curved edge (dp)
    pub bevel: f32,
    /// colours splitting at the edge, 0..1
    pub dispersion: f32,
    /// the bright edge, 0..1
    pub rim: f32,
    /// the light's highlights on the curved edge, 0..1
    pub gloss: f32,
    /// colour of what lies behind: 0 grey, 1 as it is, more: vivid
    pub saturation: f32,
    /// light around it
    pub glow: Color,
    pub glow_size: f32,
    /// the shadow below it, 0..1
    pub shadow: f32,
}

impl Material {
    pub fn mix(self, o: Material, t: f32) -> Material {
        let m = |a: f32, b: f32| a + (b - a) * t;
        Material {
            tint: self.tint.mix(o.tint, t),
            frost: m(self.frost, o.frost),
            thickness: m(self.thickness, o.thickness),
            bevel: m(self.bevel, o.bevel),
            dispersion: m(self.dispersion, o.dispersion),
            rim: m(self.rim, o.rim),
            gloss: m(self.gloss, o.gloss),
            saturation: m(self.saturation, o.saturation),
            glow: self.glow.mix(o.glow, t),
            glow_size: m(self.glow_size, o.glow_size),
            shadow: m(self.shadow, o.shadow),
        }
    }
}

/// Liquid in a glass: how high (0..1, from the left), its colour, and the phase of its surface's waves (radians; it only
/// moves when this does).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fill {
    pub level: f32,
    pub color: Color,
    pub phase: f32,
    /// the waves' height (dp)
    pub wave: f32,
}

/// Which bitmap font.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Face {
    /// 6 x 12 pixels a letter: small text
    Small,
    /// 8 x 16
    Regular,
    /// 8 x 16, strokes two pixels wide
    Bold,
}

/// A line of liquid text. The same `id` with another text: the drops flow from the old letters to the new ones.
#[derive(Debug, Clone, PartialEq)]
pub struct Text {
    pub id: u64,
    pub text: String,
    /// top left of its first cell
    pub pos: Vec2,
    pub face: Face,
    /// one font pixel (dp); the renderer rounds it to whole device pixels ([`crate::font::dot_px`])
    pub dot: f32,
    pub ink: Ink,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ink {
    pub color: Color,
    /// its light around it, 0..1
    pub glow: f32,
    /// 0: matt and flat (off), 1: wet, with highlights
    pub wet: f32,
}

/// A picture: an icon in its own colours, or a symbol (its shape only, in one colour).
#[derive(Debug, Clone, PartialEq)]
pub struct Picture {
    pub image: Image,
    pub rect: Rect,
    pub opacity: f32,
    /// 0: grey, 1: its colours
    pub saturation: f32,
    /// Some: only its shape counts, drawn in this colour
    pub tint: Option<Color>,
}

/// An SVG or PNG. Equal keys are equal pictures: the renderer keeps them by (key, size in px).
#[derive(Debug, Clone)]
pub struct Image {
    pub key: String,
    pub data: Arc<[u8]>,
}

impl PartialEq for Image {
    fn eq(&self, o: &Image) -> bool {
        self.key == o.key
    }
}

/// A plain rounded rectangle.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Solid {
    pub rect: Rect,
    pub radius: f32,
    pub color: Color,
}

/// A curve through measured values that glides to the left: the renderer moves it on with the time it is given and takes what is
/// new from the series, the scene stays the same one. It moves only on the topmost page: what lies under an [`Item::Still`] or
/// [`Item::Backdrop`] is a picture.
#[derive(Debug, Clone)]
pub struct Graph {
    pub rect: Rect,
    pub series: Arc<Series>,
    /// how much time there is between the left and the right edge (s)
    pub span: f32,
    /// how long ago the right edge is (s). With three steps of the series the curve no longer changes once it is in view
    pub delay: f32,
    /// the value at the upper edge, 0 is at the lower one. Another one is glided to
    pub top: f32,
    /// the series' newest slot when the scene was made: a graph that came to rest starts again with a scene that isn't the same
    pub seen: u32,
    pub color: Color,
    /// the line's width (dp)
    pub line: f32,
}

impl PartialEq for Graph {
    fn eq(&self, o: &Graph) -> bool {
        let all = |g: &Graph| (g.rect, g.span, g.delay, g.top, g.seen, g.color, g.line);
        all(self) == all(o) && Arc::ptr_eq(&self.series, &o.series)
    }
}

/// A terminal's cells: the bitmap font as it is, pixel by pixel, at once: nothing flows or glows. One draw, however much changes.
#[derive(Debug, Clone)]
pub struct Grid {
    /// top left of the first cell
    pub pos: Vec2,
    /// [`Face::Small`] or [`Face::Regular`]; bold is a cell's own
    pub face: Face,
    /// one font pixel (dp); the renderer rounds it to whole device pixels ([`crate::font::dot_px`])
    pub dot: f32,
    pub cells: Arc<Cells>,
    pub cursor: Option<Cursor>,
}

impl PartialEq for Grid {
    fn eq(&self, o: &Grid) -> bool {
        (self.pos, self.face, self.dot, self.cursor) == (o.pos, o.face, o.dot, o.cursor) && (Arc::ptr_eq(&self.cells, &o.cells) || self.cells == o.cells)
    }
}

/// Row after row.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Cells {
    pub cols: usize,
    pub cells: Vec<Cell>,
}

impl Cells {
    pub fn rows(&self) -> usize {
        self.cells.len().checked_div(self.cols).unwrap_or(0)
    }
}

/// Colours as 0xrrggbbaa.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cell {
    pub c: char,
    pub fg: u32,
    /// alpha 0: what is behind the grid
    pub bg: u32,
    /// of [`Cell::BOLD`] and the others
    pub flags: u8,
}

impl Cell {
    pub const BOLD: u8 = 1;
    pub const UNDERLINE: u8 = 2;
    pub const STRIKE: u8 = 4;
    /// a letter two cells wide: its left half, and the cell after it
    pub const WIDE: u8 = 8;
    pub const WIDE_END: u8 = 16;
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Cursor {
    pub col: usize,
    pub row: usize,
    /// on a letter two cells wide
    pub wide: bool,
    pub shape: CursorShape,
    pub color: Color,
    /// the letter in a [`CursorShape::Block`]
    pub ink: Color,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorShape {
    Block,
    /// only its edge: the keys go elsewhere
    Hollow,
    Beam,
    Underline,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Layer {
    /// stays where it is: `offset` and `scale` move only what is in it
    pub clip: Option<Rect>,
    /// fade the clip's top and bottom edge over this length (dp)
    pub feather: f32,
    pub offset: Vec2,
    /// around the clip's (or the screen's) centre
    pub scale: f32,
    pub opacity: f32,
}

impl Default for Layer {
    fn default() -> Layer {
        Layer { clip: None, feather: 0.0, offset: Vec2::default(), scale: 1.0, opacity: 1.0 }
    }
}

/// When the next frame is due.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Next {
    /// something moves: at the next refresh
    Now,
    /// at this time (the program's clock, seconds): the clock's next minute, a toast's end
    At(f64),
    /// only when something happens
    Idle,
}

impl Next {
    pub fn sooner(self, o: Next) -> Next {
        match (self, o) {
            (Next::Now, _) | (_, Next::Now) => Next::Now,
            (Next::At(a), Next::At(b)) => Next::At(a.min(b)),
            (Next::At(a), Next::Idle) | (Next::Idle, Next::At(a)) => Next::At(a),
            _ => Next::Idle,
        }
    }
}

/// An id for [`Text::id`] from names, the same in every frame.
pub fn id(parts: &[&str]) -> u64 {
    // FNV-1a, a separator after each part
    parts.iter().flat_map(|p| p.bytes().chain([0xff])).fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3))
}
