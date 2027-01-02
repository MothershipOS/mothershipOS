//! What of the topmost page rests while something on it moves: a few numbers on a full page, a pill that fills up. That part
//! becomes a picture, and a frame is only the picture and what moves. Nothing in the scene has to say so.

use skia_safe::Image;

use super::{Placed, bounds};
use crate::geom::{Color, Rect, Vec2, rect};
use crate::scene::Item;
use crate::theme::Theme;

/// A picture is made when it saves drawing so many items in each frame.
const WORTH: usize = 4;

#[derive(Default)]
pub struct Top {
    around: Option<Around>,
    was: Vec<Was>,
    /// what isn't on the picture, or wouldn't be: whatever moves, and what lies over it
    pub live: Vec<bool>,
    pub picture: Option<Image>,
}

/// What everything on the page depends on.
#[derive(Debug, Clone, PartialEq)]
pub struct Around {
    pub theme: Theme,
    pub px: (u32, u32),
    pub size: Vec2,
    pub parallax: f32,
    pub tilt: Vec2,
    /// how many pages lie below, and how the last one is seen
    pub below: usize,
    pub blur: f32,
    pub dim: Color,
}

/// An item as it was drawn in the last frame.
struct Was {
    item: Item,
    place: (f32, Vec2, f32, Rect, [f32; 3], Color, f32),
    /// it looks different in the next frame, although it is the same item
    unsettled: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Plan {
    /// draw everything
    All,
    /// make the picture of what isn't `live`, then as `Use`
    Make,
    /// draw the picture, and over it what is `live`
    Use,
}

fn place(p: &Placed) -> (f32, Vec2, f32, Rect, [f32; 3], Color, f32) {
    (p.scale, p.offset, p.opacity, p.clip, p.fade, p.under, p.frost)
}

impl Was {
    fn new(p: &Placed) -> Was {
        Was { item: p.item.clone(), place: place(p), unsettled: false }
    }

    /// It is `p` now. Whether that is something else.
    fn becomes(&mut self, p: &Placed) -> bool {
        let (item, place) = (self.item == *p.item, place(p));
        if !item {
            self.item = p.item.clone();
        }
        !item | (std::mem::replace(&mut self.place, place) != place)
    }
}

/// `live`, and everything that lies over something live.
fn with_what_is_over(mut live: Vec<bool>, boxes: &[Rect]) -> Vec<bool> {
    for i in 0..live.len() {
        live[i] = live[i] || (0..i).any(|j| live[j] && boxes[j].overlaps(boxes[i]));
    }
    live
}

impl Top {
    /// `items`: the page's; `moves`: what the renderer itself moves; `same_below`: the pages below are those of the last frame.
    pub fn plan(&mut self, around: Around, same_below: bool, items: &[&Placed], moves: impl Fn(&Placed) -> bool) -> Plan {
        if !same_below || self.around.as_ref() != Some(&around) || self.was.len() != items.len() {
            *self = Top { around: Some(around), was: items.iter().map(|p| Was::new(p)).collect(), ..Default::default() };
            return Plan::All;
        }
        let changed: Vec<bool> = self.was.iter_mut().zip(items).map(|(w, p)| w.becomes(p) | moves(p) | w.unsettled).collect();
        let n = changed.iter().filter(|c| **c).count();
        if n == 0 {
            return if self.picture.is_some() { Plan::Use } else { Plan::All };
        }
        if n + WORTH > items.len() {
            (self.picture, self.live) = (None, changed);
            return Plan::All;
        }
        let boxes: Vec<Rect> = items.iter().map(|p| bounds(p).map_or(rect(0.0, 0.0, 0.0, 0.0), |b| cut(b, p.clip))).collect();
        let known = self.live.len() == items.len() && changed.iter().zip(&self.live).all(|(c, l)| *l || !c);
        let had = self.picture.is_some();
        if had && known && with_what_is_over(self.live.clone(), &boxes) == self.live {
            return Plan::Use;
        }
        self.picture = None;
        // what moved before will move again
        let live = if had || known { changed.iter().zip(&self.live).map(|(c, l)| *c || *l).collect() } else { changed };
        self.live = with_what_is_over(live, &boxes);
        // something that changes only once isn't worth it: the second frame in which the same moves makes the picture
        let rests = self.live.iter().filter(|l| !**l).count();
        if known && !had && rests >= WORTH { Plan::Make } else { Plan::All }
    }

    /// Item `i` will look different in the next frame.
    pub fn unsettled(&mut self, i: usize, yes: bool) {
        self.was[i].unsettled = yes;
    }
}

fn cut(r: Rect, by: Rect) -> Rect {
    let (x, y) = (r.x.max(by.x), r.y.max(by.y));
    rect(x, y, (r.right().min(by.right()) - x).max(0.0), (r.bottom().min(by.bottom()) - y).max(0.0))
}
