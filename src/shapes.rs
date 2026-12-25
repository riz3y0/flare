//! Annotations: drawing, hit-testing, bounds, handles and in-place editing.

use crate::editor::R;
use crate::gfx::{self, circle, fill, poly, rrect, stroke, stroke_shadow, Rgba, Text};
use crate::picture::Picture;
use tiny_skia::{FillRule, Path, PathBuilder, PixmapMut, Rect, Transform};

pub type P = (f32, f32);

pub fn dist(a: P, b: P) -> f32 {
    ((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)).sqrt()
}

fn seg_dist(p: P, a: P, b: P) -> f32 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let l2 = dx * dx + dy * dy;
    if l2 < 1e-6 {
        return dist(p, a);
    }
    let t = (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / l2).clamp(0.0, 1.0);
    dist(p, (a.0 + t * dx, a.1 + t * dy))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TextStyle {
    Plain,
    Outline,
    Label,
}

impl TextStyle {
    pub fn next(self) -> TextStyle {
        match self {
            TextStyle::Plain => TextStyle::Outline,
            TextStyle::Outline => TextStyle::Label,
            TextStyle::Label => TextStyle::Plain,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            TextStyle::Plain => "Plain",
            TextStyle::Outline => "Outline",
            TextStyle::Label => "Label",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LineKind {
    Line,
    Arrow,
    Double,
    Ruler,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Shape {
    Pen { pts: Vec<P>, c: Rgba, w: f32, marker: bool },
    /// bend is how far the middle bows sideways, as a fraction of the length (0 = straight).
    Line { a: P, b: P, c: Rgba, w: f32, kind: LineKind, bend: f32 },
    Rect { a: P, b: P, c: Rgba, w: f32, fill: bool },
    Ellipse { a: P, b: P, c: Rgba, w: f32, fill: bool },
    Highlight { a: P, b: P, c: Rgba },
    /// p is the top-left of the text block; tail makes it a callout.
    /// font indexes `gfx::FONTS`.
    Text { p: P, s: String, c: Rgba, size: f32, font: u8, style: TextStyle, tail: Option<P> },
    Counter { p: P, n: u32, c: Rgba, r: f32 },
    Pixel { a: P, b: P, block: f32 },
    Blur { a: P, b: P, radius: f32 },
    Spotlight { a: P, b: P },
    Image { a: P, b: P, img: Picture },
}

pub const PLACEHOLDER: &str = "Type…";

/// Text block size: (width, height, line height).
pub fn text_block(t: &mut Text, s: &str, font: u8, size: f32) -> (f32, f32, f32) {
    let lh = size * 1.25;
    let shown = if s.is_empty() { PLACEHOLDER } else { s };
    let lines = shown.split('\n').count() as f32;
    let w = shown.split('\n').map(|l| t.width_in(font, l, size)).fold(0.0, f32::max);
    (w, lh * (lines - 1.0) + size * 1.2, lh)
}

fn label_pad(size: f32) -> (f32, f32) {
    (size * 0.5, size * 0.3)
}

/// Every line of a text block with the baseline position it is drawn at.
fn baselines<'a>(t: &Text, s: &'a str, p: P, size: f32) -> Vec<(&'a str, P)> {
    let (lh, asc) = (size * 1.25, t.ascent(size));
    s.split('\n').enumerate().map(|(i, l)| (l, (p.0, p.1 + i as f32 * lh + asc))).collect()
}

/// Straight lines are their two ends; bent ones are sampled along the curve.
fn line_points(a: P, b: P, bend: f32) -> Vec<P> {
    if bend == 0.0 {
        return vec![a, b];
    }
    const N: usize = 32;
    let q = bend_point(a, b, bend * 2.0);
    (0..=N)
        .map(|i| {
            let t = i as f32 / N as f32;
            let (u, v, w) = ((1.0 - t) * (1.0 - t), 2.0 * t * (1.0 - t), t * t);
            (u * a.0 + v * q.0 + w * b.0, u * a.1 + v * q.1 + w * b.1)
        })
        .collect()
}

/// The midpoint of a-b pushed sideways by `bend` times its length.
fn bend_point(a: P, b: P, bend: f32) -> P {
    ((a.0 + b.0) / 2.0 - (b.1 - a.1) * bend, (a.1 + b.1) / 2.0 + (b.0 - a.0) * bend)
}

fn points_rect(pts: &[P]) -> R {
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for p in pts {
        (x0, y0, x1, y1) = (x0.min(p.0), y0.min(p.1), x1.max(p.0), y1.max(p.1));
    }
    R::pts((x0, y0), (x1, y1))
}

impl Shape {
    pub fn color(&self) -> Option<Rgba> {
        match self {
            Shape::Pen { c, .. }
            | Shape::Line { c, .. }
            | Shape::Rect { c, .. }
            | Shape::Ellipse { c, .. }
            | Shape::Highlight { c, .. }
            | Shape::Text { c, .. }
            | Shape::Counter { c, .. } => Some(*c),
            _ => None,
        }
    }

    pub fn set_color(&mut self, col: Rgba) {
        match self {
            Shape::Pen { c, .. }
            | Shape::Line { c, .. }
            | Shape::Rect { c, .. }
            | Shape::Ellipse { c, .. }
            | Shape::Highlight { c, .. }
            | Shape::Text { c, .. }
            | Shape::Counter { c, .. } => *c = col,
            _ => {}
        }
    }

    fn ab(&mut self) -> Option<(&mut P, &mut P)> {
        match self {
            Shape::Line { a, b, .. }
            | Shape::Rect { a, b, .. }
            | Shape::Ellipse { a, b, .. }
            | Shape::Highlight { a, b, .. }
            | Shape::Pixel { a, b, .. }
            | Shape::Blur { a, b, .. }
            | Shape::Spotlight { a, b }
            | Shape::Image { a, b, .. } => Some((a, b)),
            _ => None,
        }
    }

    pub fn translate(&mut self, dx: f32, dy: f32) {
        let mv = |p: &mut P| *p = (p.0 + dx, p.1 + dy);
        match self {
            Shape::Pen { pts, .. } => pts.iter_mut().for_each(mv),
            Shape::Text { p, tail, .. } => {
                mv(p);
                if let Some(t) = tail {
                    mv(t);
                }
            }
            Shape::Counter { p, .. } => mv(p),
            s => {
                if let Some((a, b)) = s.ab() {
                    mv(a);
                    mv(b);
                }
            }
        }
    }

    pub fn bounds(&self, t: Option<&mut Text>) -> R {
        match self {
            Shape::Pen { pts, w, .. } => points_rect(pts).grow(w / 2.0),
            Shape::Line { a, b, w, bend, .. } => points_rect(&line_points(*a, *b, *bend)).grow((w * 2.0).max(6.0)),
            Shape::Rect { a, b, w, .. } | Shape::Ellipse { a, b, w, .. } => R::pts(*a, *b).grow(w / 2.0),
            Shape::Highlight { a, b, .. } | Shape::Pixel { a, b, .. } | Shape::Blur { a, b, .. } | Shape::Spotlight { a, b } | Shape::Image { a, b, .. } => {
                R::pts(*a, *b)
            }
            Shape::Text { p, s, size, font, style, tail, .. } => {
                let (w, h, _) = match t {
                    Some(t) => text_block(t, s, *font, *size),
                    None => (s.chars().count().max(4) as f32 * size * 0.55, size * 1.2, size * 1.25),
                };
                let (px, py) = if *style == TextStyle::Label { label_pad(*size) } else { (size * 0.1, size * 0.1) };
                let r = R { x: p.0 - px, y: p.1 - py, w: w + 2.0 * px, h: h + 2.0 * py };
                match tail {
                    Some(t) => r.union(R { x: t.0, y: t.1, w: 0.0, h: 0.0 }),
                    None => r,
                }
            }
            Shape::Counter { p, r, .. } => R { x: p.0 - r, y: p.1 - r, w: 2.0 * r, h: 2.0 * r },
        }
    }

    pub fn hit(&self, p: P, tol: f32, t: Option<&mut Text>) -> bool {
        let edge = |r: R, w: f32| r.grow(w / 2.0 + tol).contains(p) && !r.grow(-(w / 2.0 + tol)).contains(p);
        match self {
            Shape::Pen { pts, w, .. } => {
                pts.windows(2).any(|s| seg_dist(p, s[0], s[1]) < w / 2.0 + tol)
                    || pts.first().is_some_and(|q| dist(p, *q) < w / 2.0 + tol)
            }
            Shape::Line { a, b, w, bend, .. } => {
                line_points(*a, *b, *bend).windows(2).any(|s| seg_dist(p, s[0], s[1]) < w / 2.0 + tol)
            }
            Shape::Rect { a, b, w, fill, .. } => {
                let r = R::pts(*a, *b);
                if *fill { r.grow(tol).contains(p) } else { edge(r, *w) }
            }
            Shape::Ellipse { a, b, w, fill, .. } => {
                let r = R::pts(*a, *b);
                let (rx, ry) = ((r.w / 2.0).max(1.0), (r.h / 2.0).max(1.0));
                let d = (((p.0 - r.x - rx) / rx).powi(2) + ((p.1 - r.y - ry) / ry).powi(2)).sqrt();
                let m = rx.min(ry);
                if *fill { d <= 1.0 + tol / m } else { (d - 1.0).abs() * m < w / 2.0 + tol }
            }
            Shape::Highlight { a, b, .. } | Shape::Pixel { a, b, .. } | Shape::Blur { a, b, .. } | Shape::Image { a, b, .. } => {
                R::pts(*a, *b).grow(tol).contains(p)
            }
            Shape::Spotlight { a, b } => edge(R::pts(*a, *b), 2.0),
            Shape::Text { .. } | Shape::Counter { .. } => self.bounds(t).grow(tol).contains(p),
        }
    }

    /// Draggable points of a selected shape; the index is the handle id.
    pub fn handles(&self) -> Vec<P> {
        match self {
            // the third handle bends the line; short lines have no room for it
            Shape::Line { a, b, kind, bend, .. } if *kind != LineKind::Ruler && dist(*a, *b) >= 40.0 => {
                vec![*a, *b, bend_point(*a, *b, *bend)]
            }
            Shape::Line { a, b, .. } => vec![*a, *b],
            Shape::Text { tail: Some(t), .. } => vec![*t],
            Shape::Rect { a, b, .. }
            | Shape::Ellipse { a, b, .. }
            | Shape::Highlight { a, b, .. }
            | Shape::Pixel { a, b, .. }
            | Shape::Blur { a, b, .. }
            | Shape::Spotlight { a, b }
            | Shape::Image { a, b, .. } => {
                let r = R::pts(*a, *b);
                vec![(r.x, r.y), (r.r(), r.y), (r.x, r.b()), (r.r(), r.b())]
            }
            _ => vec![],
        }
    }

    /// Move handle `id` of `orig` to p, writing the result into self.
    pub fn drag_handle(&mut self, orig: &Shape, id: usize, p: P) {
        *self = orig.clone();
        if let Shape::Line { a, b, bend, .. } = self {
            match id {
                0 => *a = p,
                1 => *b = p,
                _ => {
                    let len = dist(*a, *b).max(1.0);
                    let m = bend_point(*a, *b, 0.0);
                    let off = ((p.1 - m.1) * (b.0 - a.0) - (p.0 - m.0) * (b.1 - a.1)) / len;
                    // snaps back to straight near the middle
                    *bend = if off.abs() < 5.0 { 0.0 } else { (off / len).clamp(-0.9, 0.9) };
                }
            }
            return;
        }
        if let Shape::Text { tail: Some(t), .. } = self {
            *t = p;
            return;
        }
        let corners = orig.handles();
        if let (Some((a, b)), Some(opp)) = (self.ab(), corners.get(3 - id.min(3))) {
            *a = *opp;
            *b = p;
            if let Shape::Image { a, b, .. } = self {
                // keep the proportions: follow whichever axis was pulled further
                let r = R::pts(corners[0], corners[3]);
                let k = ((p.0 - a.0).abs() / r.w).max((p.1 - a.1).abs() / r.h).max(12.0 / r.w.min(r.h));
                *b = (a.0 + (r.w * k).copysign(p.0 - a.0), a.1 + (r.h * k).copysign(p.1 - a.1));
            }
        }
    }

    pub fn fillable(&self) -> bool {
        matches!(self, Shape::Rect { .. } | Shape::Ellipse { .. })
    }

    pub fn toggle_fill(&mut self) {
        if let Shape::Rect { fill, .. } | Shape::Ellipse { fill, .. } = self {
            *fill = !*fill;
        }
    }

    /// Grow or shrink stroke / text / effect size by one step (k = output scale).
    pub fn resize_by(&mut self, step: f32, k: f32) {
        match self {
            Shape::Pen { w, marker, .. } => *w = (*w + step * k * if *marker { 3.0 } else { 1.0 }).max(k),
            Shape::Line { w, .. } | Shape::Rect { w, .. } | Shape::Ellipse { w, .. } => *w = (*w + step * k).clamp(k, 40.0 * k),
            Shape::Text { size, .. } => *size = (*size + step * 2.5 * k).max(8.0 * k),
            Shape::Counter { r, .. } => *r = (*r + step * 1.5 * k).max(6.0 * k),
            Shape::Pixel { block, .. } => *block = (*block + step * 2.5 * k).max(3.0 * k),
            Shape::Blur { radius, .. } => *radius = (*radius + step * 2.0 * k).max(2.0 * k),
            Shape::Image { a, b, .. } => {
                let r = R::pts(*a, *b);
                let f = (1.0 + step * 0.05).max(12.0 * k / r.w.min(r.h));
                let (cx, cy) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
                *a = (cx - r.w / 2.0 * f, cy - r.h / 2.0 * f);
                *b = (cx + r.w / 2.0 * f, cy + r.h / 2.0 * f);
            }
            _ => {}
        }
    }

    /// Apply a toolbar thickness preset (1..40) the way a new shape of this kind would get it.
    pub fn set_thickness(&mut self, th: f32, k: f32) {
        match self {
            Shape::Pen { w, marker, .. } => *w = k * if *marker { th * 3.0 + 8.0 } else { th },
            Shape::Line { w, .. } | Shape::Rect { w, .. } | Shape::Ellipse { w, .. } => *w = th * k,
            Shape::Text { size, .. } => *size = (14.0 + th * 2.5) * k,
            Shape::Counter { r, .. } => *r = (9.0 + th * 1.5) * k,
            Shape::Pixel { block, .. } => *block = (th * 2.5).max(5.0) * k,
            Shape::Blur { radius, .. } => *radius = (th * 1.5).max(3.0) * k,
            _ => {}
        }
    }

    pub fn degenerate(&self) -> bool {
        match self {
            Shape::Line { a, b, .. } => dist(*a, *b) < 2.0,
            Shape::Rect { a, b, .. }
            | Shape::Ellipse { a, b, .. }
            | Shape::Highlight { a, b, .. }
            | Shape::Pixel { a, b, .. }
            | Shape::Blur { a, b, .. }
            | Shape::Spotlight { a, b }
            | Shape::Image { a, b, .. } => (a.0 - b.0).abs() < 2.0 || (a.1 - b.1).abs() < 2.0,
            Shape::Text { s, .. } => s.trim().is_empty(),
            _ => false,
        }
    }

    pub fn draw(&self, pm: &mut PixmapMut, text: Option<&mut Text>) {
        match self {
            Shape::Pen { pts, c, w, marker } => {
                let c = if *marker { c.a(0.42) } else { *c };
                if pts.len() == 1 {
                    if let Some(p) = circle(pts[0].0, pts[0].1, w / 2.0) {
                        fill(pm, &p, c);
                    }
                    return;
                }
                let pts = smooth(pts, (w / 2.0).max(1.5));
                let mut pb = PathBuilder::new();
                pb.move_to(pts[0].0, pts[0].1);
                for i in 1..pts.len() - 1 {
                    let m = ((pts[i].0 + pts[i + 1].0) / 2.0, (pts[i].1 + pts[i + 1].1) / 2.0);
                    pb.quad_to(pts[i].0, pts[i].1, m.0, m.1);
                }
                let l = pts[pts.len() - 1];
                pb.line_to(l.0, l.1);
                if let Some(p) = pb.finish() {
                    if !*marker {
                        stroke_shadow(pm, &p, *w);
                    }
                    stroke(pm, &p, c, *w);
                }
            }
            Shape::Line { a, b, c, w, kind, bend } => draw_line(pm, *a, *b, *c, *w, *kind, *bend, text),
            Shape::Rect { a, b, c, w, fill: f } => {
                let r = R::pts(*a, *b);
                if let Some(p) = rrect(r.x, r.y, r.w, r.h, w * 1.2 + 3.0) {
                    stroke_shadow(pm, &p, if *f { 2.0 } else { *w });
                    if *f { fill(pm, &p, *c) } else { stroke(pm, &p, *c, *w) }
                }
            }
            Shape::Ellipse { a, b, c, w, fill: f } => {
                let r = R::pts(*a, *b);
                if let Some(p) = Rect::from_xywh(r.x, r.y, r.w.max(1.0), r.h.max(1.0)).and_then(PathBuilder::from_oval) {
                    stroke_shadow(pm, &p, if *f { 2.0 } else { *w });
                    if *f { fill(pm, &p, *c) } else { stroke(pm, &p, *c, *w) }
                }
            }
            Shape::Highlight { a, b, c } => {
                let r = R::pts(*a, *b);
                if let Some(p) = rrect(r.x, r.y, r.w, r.h, 3.0) {
                    fill(pm, &p, c.a(0.35));
                }
            }
            Shape::Text { p, s, c, size, font, style, tail } => {
                let Some(t) = text else { return };
                draw_text(pm, t, *p, s, *c, *size, *font, *style, *tail);
            }
            Shape::Counter { p, n, c, r } => {
                // a contrasting ring keeps the badge readable on a background of its own colour
                let ring = (r * 0.14).max(1.5);
                if let Some(cp) = circle(p.0, p.1, r - ring / 2.0) {
                    stroke_shadow(pm, &cp, ring);
                    fill(pm, &cp, *c);
                    stroke(pm, &cp, c.contrast(), ring);
                }
                if let Some(t) = text {
                    let s = n.to_string();
                    let size = r * if *n > 99 { 0.75 } else { 1.05 };
                    let tw = t.width(&s, size);
                    t.draw(pm, &s, p.0 - tw / 2.0, p.1 + size * 0.364, size, c.contrast());
                }
            }
            Shape::Pixel { a, b, block } => {
                let r = R::pts(*a, *b);
                let (w, h) = (pm.width() as usize, pm.height() as usize);
                let rect = (r.x as i32, r.y as i32, r.r().ceil() as i32, r.b().ceil() as i32);
                gfx::pixelate(pm.data_mut(), w, h, rect, *block as usize);
            }
            Shape::Blur { a, b, radius } => {
                let r = R::pts(*a, *b);
                let (w, h) = (pm.width() as usize, pm.height() as usize);
                let rect = (r.x as i32, r.y as i32, r.r().ceil() as i32, r.b().ceil() as i32);
                gfx::blur(pm.data_mut(), w, h, rect, *radius as usize);
            }
            Shape::Image { a, b, img } => img.draw(pm, R::pts(*a, *b)),
            Shape::Spotlight { a, b } => {
                let r = R::pts(*a, *b);
                let (w, h) = (pm.width() as f32, pm.height() as f32);
                let mut pb = PathBuilder::new();
                if let Some(full) = Rect::from_xywh(0.0, 0.0, w, h) {
                    pb.push_rect(full);
                }
                let hole = rrect(r.x, r.y, r.w, r.h, 6.0);
                if let Some(hole) = &hole {
                    pb.push_path(hole);
                }
                if let Some(p) = pb.finish() {
                    let paint = gfx::paint(Rgba(0, 0, 0, 255).a(0.55));
                    pm.fill_path(&p, &paint, FillRule::EvenOdd, Transform::identity(), None);
                }
                if let Some(hole) = &hole {
                    stroke(pm, hole, Rgba(255, 255, 255, 255).a(0.35), 1.5);
                }
            }
        }
    }
}

/// Iron the hand jitter out of a freehand stroke without moving any point more than `max`.
fn smooth(pts: &[P], max: f32) -> Vec<P> {
    let mut out = pts.to_vec();
    for _ in 0..2 {
        let prev = out.clone();
        for i in 1..prev.len() - 1 {
            let avg = |a: f32, b: f32, c: f32| (a + 2.0 * b + c) / 4.0;
            out[i] = (avg(prev[i - 1].0, prev[i].0, prev[i + 1].0), avg(prev[i - 1].1, prev[i].1, prev[i + 1].1));
        }
    }
    for (o, p) in out.iter_mut().zip(pts) {
        let d = dist(*o, *p);
        if d > max {
            *o = (p.0 + (o.0 - p.0) * max / d, p.1 + (o.1 - p.1) * max / d);
        }
    }
    out
}

/// One closed outline for shaft and heads, so there are no seams. The shaft of a
/// single-headed arrow swells from tail to head. Drawn filled plus a `round`-wide stroke.
fn arrow_path(pts: &[P], w: f32, round: f32, double: bool) -> Option<Path> {
    let total: f32 = pts.windows(2).map(|s| dist(s[0], s[1])).sum();
    let head = (w * 3.4 + 8.0).min(total * if double { 0.42 } else { 0.65 });
    let half = (head * 0.42).max(w * 0.75);
    // point at distance d along the line
    let at = |d: f32| {
        let mut left = d;
        for s in pts.windows(2) {
            let l = dist(s[0], s[1]);
            if left <= l && l > 0.0 {
                let t = left / l;
                return (s[0].0 + (s[1].0 - s[0].0) * t, s[0].1 + (s[1].1 - s[0].1) * t);
            }
            left -= l;
        }
        pts[pts.len() - 1]
    };
    let dir = |a: P, b: P| {
        let l = dist(a, b).max(0.001);
        ((b.0 - a.0) / l, (b.1 - a.1) / l)
    };
    // offset p by `f` forward and `s` to the side of direction u
    let off = |p: P, u: P, f: f32, s: f32| (p.0 + u.0 * f - u.1 * s, p.1 + u.1 * f + u.0 * s);
    // barbs sweep back past the point where the shaft meets the head
    let neck = head * 0.8;
    let (from, to) = (if double { neck } else { round / 2.0 }, total - neck);
    let steps = if pts.len() > 2 { 24 } else { 1 };
    let (mut left, mut right) = (vec![], vec![]);
    if double {
        let (tip, u) = (at(0.0), dir(at(head), at(0.0)));
        left.extend([off(tip, u, -round / 2.0, 0.0), off(tip, u, -head, -half)]);
        right.push(off(tip, u, -head, half));
    }
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        let d = from + (to - from) * t;
        let u = dir(at((d - 1.0).max(0.0)), at((d + 1.0).min(total)));
        let thick = if double { w } else { w * (0.5 + 0.65 * t) };
        let hw = ((thick - round) / 2.0).max(0.0);
        left.push(off(at(d), u, 0.0, hw));
        right.push(off(at(d), u, 0.0, -hw));
    }
    let (tip, u) = (at(total), dir(at(total - head), at(total)));
    left.extend([off(tip, u, -head, half), off(tip, u, -round / 2.0, 0.0), off(tip, u, -head, -half)]);
    left.extend(right.into_iter().rev());
    poly(0.0, 0.0, 1.0, &left, true)
}

#[allow(clippy::too_many_arguments)]
fn draw_line(pm: &mut PixmapMut, a: P, b: P, c: Rgba, w: f32, kind: LineKind, bend: f32, text: Option<&mut Text>) {
    let len = dist(a, b).max(0.001);
    let (ux, uy) = ((b.0 - a.0) / len, (b.1 - a.1) / len);
    let pts = line_points(a, b, bend);
    if matches!(kind, LineKind::Arrow | LineKind::Double) {
        let round = (w * 0.5).max(1.0);
        if let Some(p) = arrow_path(&pts, w, round, kind == LineKind::Double) {
            stroke_shadow(pm, &p, round);
            fill(pm, &p, c);
            stroke(pm, &p, c, round);
        }
        return;
    }
    if let Some(p) = poly(0.0, 0.0, 1.0, &pts, false) {
        stroke_shadow(pm, &p, w);
        stroke(pm, &p, c, w);
    }
    if kind == LineKind::Ruler {
        let tick = w * 2.5 + 6.0;
        let (nx, ny) = (-uy * tick / 2.0, ux * tick / 2.0);
        for q in [a, b] {
            if let Some(p) = poly(0.0, 0.0, 1.0, &[(q.0 + nx, q.1 + ny), (q.0 - nx, q.1 - ny)], false) {
                stroke(pm, &p, c, w);
            }
        }
        if let Some(t) = text {
            let label = format!("{:.0} px", len);
            let size = (w * 1.5 + 11.0).min(28.0);
            let tw = t.width(&label, size);
            let (pw, ph) = (tw + size * 1.2, size * 1.8);
            let (mx, my) = ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0);
            if let Some(p) = rrect(mx - pw / 2.0, my - ph / 2.0, pw, ph, ph / 2.0) {
                fill(pm, &p, c);
            }
            t.draw(pm, &label, mx - tw / 2.0, my + size * 0.364, size, c.contrast());
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_text(
    pm: &mut PixmapMut,
    t: &mut Text,
    p: P,
    s: &str,
    c: Rgba,
    size: f32,
    font: u8,
    style: TextStyle,
    tail: Option<P>,
) {
    let (shown, alpha) = if s.is_empty() { (PLACEHOLDER, 0.55) } else { (s, 1.0) };
    let (w, h, _) = text_block(t, s, font, size);
    let (px, py) = label_pad(size);
    let label = (style == TextStyle::Label)
        .then(|| rrect(p.0 - px, p.1 - py, w + 2.0 * px, h + 2.0 * py, (size * 0.45).min(h / 2.0 + py)))
        .flatten();
    // callout tail: a wedge from the block centre to the tip, covered by the box
    let wedge = tail.and_then(|tip| {
        let (cx, cy) = (p.0 + w / 2.0, p.1 + h / 2.0);
        let d = dist((cx, cy), tip).max(1.0);
        let bw = (size * 0.45).min(h / 2.0);
        let (nx, ny) = (-(tip.1 - cy) / d * bw, (tip.0 - cx) / d * bw);
        poly(0.0, 0.0, 1.0, &[(cx + nx, cy + ny), tip, (cx - nx, cy - ny)], true)
    });
    // both shadows first, so neither part darkens the other
    for part in [&wedge, &label].into_iter().flatten() {
        stroke_shadow(pm, part, size * 0.12);
    }
    if let Some(path) = &wedge {
        fill(pm, path, c);
        stroke(pm, path, c, size * 0.08);
    }
    if let Some(path) = &label {
        fill(pm, path, c);
    }
    let lines = baselines(t, shown, p, size);
    let ink = match style {
        TextStyle::Label => c.contrast(),
        TextStyle::Outline => {
            for (l, at) in &lines {
                if let Some(path) = t.path_in(font, l, at.0, at.1, size) {
                    let ow = (size * 0.17).max(2.5);
                    stroke_shadow(pm, &path, ow);
                    stroke(pm, &path, c.contrast().a(alpha), ow);
                }
            }
            c
        }
        TextStyle::Plain => {
            for (l, at) in &lines {
                if let Some(path) = t.path_in(font, l, at.0, at.1, size) {
                    for (k, a) in [(0.24, 0.10), (0.15, 0.16), (0.07, 0.26)] {
                        stroke(pm, &path, c.halo().a(a * alpha), (size * k).max(1.0));
                    }
                }
            }
            c
        }
    };
    for (l, at) in lines {
        t.draw_in(font, pm, l, at.0, at.1, size, ink.a(alpha));
    }
}

/// Caret position (x, top y) after `caret` chars of `s` in a text block at p.
pub fn caret_pos(t: &mut Text, s: &str, caret: usize, p: P, font: u8, size: f32) -> P {
    let before: String = s.chars().take(caret).collect();
    let line = before.split('\n').count() - 1;
    let last = before.rsplit('\n').next().unwrap_or("");
    (p.0 + t.width_in(font, last, size), p.1 + line as f32 * size * 1.25)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::encode;
    use tiny_skia::Pixmap;

    /// 50x30 test picture, round-tripped through a real PNG: red left half, blue right half.
    fn picture() -> Picture {
        let img = image::RgbImage::from_fn(50, 30, |x, _| image::Rgb(if x < 25 { [250, 20, 10] } else { [10, 20, 250] }));
        let mut png = std::io::Cursor::new(vec![]);
        img.write_to(&mut png, image::ImageFormat::Png).unwrap();
        Picture::decode(png.get_ref()).unwrap()
    }

    /// Every shape draws something, hit-tests itself, and moves with translate.
    #[test]
    fn shapes_render_hit_and_move() {
        let mut pm = Pixmap::new(760, 300).unwrap();
        pm.fill(tiny_skia::Color::from_rgba8(52, 44, 40, 255));
        for y in 160..300 {
            for x in 0..760 {
                let v = ((x / 10 + y / 10) % 2 * 160 + 40) as u8;
                pm.pixels_mut()[y * 760 + x] = tiny_skia::ColorU8::from_rgba(v, 200 - v / 2, 120, 255).premultiply();
            }
        }
        let mut text = Text::load();
        let red = Rgba::hex("#ff5c6c").unwrap();
        let shapes = vec![
            Shape::Pen { pts: vec![(20.0, 40.0), (40.0, 20.0), (60.0, 50.0), (80.0, 25.0)], c: red, w: 4.0, marker: false },
            Shape::Pen { pts: vec![(20.0, 80.0), (100.0, 80.0)], c: Rgba(255, 212, 59, 255), w: 20.0, marker: true },
            Shape::Line { a: (120.0, 20.0), b: (200.0, 80.0), c: red, w: 4.0, kind: LineKind::Arrow, bend: 0.0 },
            Shape::Line { a: (220.0, 20.0), b: (300.0, 80.0), c: red, w: 3.0, kind: LineKind::Double, bend: 0.0 },
            Shape::Line { a: (320.0, 60.0), b: (470.0, 60.0), c: red, w: 3.0, kind: LineKind::Ruler, bend: 0.0 },
            Shape::Rect { a: (490.0, 20.0), b: (570.0, 80.0), c: red, w: 4.0, fill: false },
            Shape::Ellipse { a: (590.0, 20.0), b: (670.0, 80.0), c: red, w: 4.0, fill: true },
            Shape::Counter { p: (710.0, 50.0), n: 3, c: red, r: 15.0 },
            Shape::Text { p: (20.0, 110.0), s: "Plain text".into(), c: Rgba(255, 255, 255, 255), size: 24.0, font: 0, style: TextStyle::Plain, tail: None },
            Shape::Text { p: (180.0, 110.0), s: "Outlined".into(), c: red, size: 24.0, font: 0, style: TextStyle::Outline, tail: None },
            Shape::Text { p: (360.0, 110.0), s: "Callout\ntwo lines".into(), c: red, size: 20.0, font: 0, style: TextStyle::Label, tail: Some((560.0, 160.0)) },
            Shape::Highlight { a: (20.0, 170.0), b: (180.0, 200.0), c: Rgba(255, 212, 59, 255) },
            Shape::Pixel { a: (200.0, 170.0), b: (330.0, 290.0), block: 12.0 },
            Shape::Blur { a: (350.0, 200.0), b: (480.0, 290.0), radius: 6.0 },
            Shape::Line { a: (590.0, 150.0), b: (740.0, 110.0), c: red, w: 5.0, kind: LineKind::Arrow, bend: 0.3 },
            Shape::Spotlight { a: (520.0, 200.0), b: (740.0, 280.0) },
            Shape::Image { a: (540.0, 210.0), b: (640.0, 270.0), img: picture() },
        ];
        for s in &shapes {
            let before = pm.data().to_vec();
            s.draw(&mut pm.as_mut(), text.as_mut());
            if text.is_some() || !matches!(s, Shape::Text { .. }) {
                assert_ne!(before, pm.data(), "{s:?} drew nothing");
            }
            let b = s.bounds(text.as_mut());
            assert!(b.w > 0.0 && b.h > 0.0, "{s:?} has empty bounds");
            let mut moved = s.clone();
            moved.translate(5.0, 7.0);
            let mb = moved.bounds(text.as_mut());
            assert!((mb.x - b.x - 5.0).abs() < 0.01 && (mb.y - b.y - 7.0).abs() < 0.01);
        }
        // hits: on the arrow shaft, not in empty space
        assert!(shapes[2].hit((160.0, 50.0), 4.0, None));
        assert!(!shapes[2].hit((160.0, 10.0), 4.0, None));
        // outline rect hits its edge but not its middle; filled ellipse hits its middle
        assert!(shapes[5].hit((490.0, 50.0), 4.0, None) && !shapes[5].hit((530.0, 50.0), 4.0, None));
        assert!(shapes[6].hit((630.0, 50.0), 4.0, None));
        // dragging a rect corner keeps the opposite corner fixed
        let mut r = shapes[5].clone();
        r.drag_handle(&shapes[5], 3, (600.0, 100.0));
        assert_eq!(r.bounds(None), R::pts((490.0, 20.0), (600.0, 100.0)).grow(2.0));
        let png = encode(&pm, R { x: 0.0, y: 0.0, w: 760.0, h: 300.0 });
        std::fs::write(concat!(env!("CARGO_MANIFEST_DIR"), "/target/shapes.png"), png).unwrap();
    }
    #[test]
    fn images_keep_pixels_and_proportions() {
        let img = picture();
        assert_eq!(img.size(), (50.0, 30.0));
        let mut pm = Pixmap::new(200, 200).unwrap();
        let orig = Shape::Image { a: (10.0, 10.0), b: (60.0, 40.0), img };
        orig.draw(&mut pm.as_mut(), None);
        // the canvas is BGRA
        assert_eq!(&pm.data()[(25 * 200 + 20) * 4..][..4], &[10, 20, 250, 255]);
        assert_eq!(&pm.data()[(25 * 200 + 50) * 4..][..4], &[250, 20, 10, 255]);
        let mut s = orig.clone();
        s.drag_handle(&orig, 3, (110.0, 45.0));
        assert_eq!(s.bounds(None), R::pts((10.0, 10.0), (110.0, 70.0)));
        s.drag_handle(&orig, 0, (10.0, -20.0));
        assert_eq!(s.bounds(None), R::pts((-40.0, -20.0), (60.0, 40.0)));
        assert!(Picture::decode(b"not an image").is_err());
    }

    #[test]
    fn bent_lines_follow_their_handle() {
        let red = Rgba(255, 0, 0, 255);
        let orig = Shape::Line { a: (0.0, 0.0), b: (100.0, 0.0), c: red, w: 4.0, kind: LineKind::Arrow, bend: 0.0 };
        let mut s = orig.clone();
        s.drag_handle(&orig, 2, (50.0, 30.0));
        let mid = s.handles()[2];
        assert!((mid.0 - 50.0).abs() < 0.01 && (mid.1 - 30.0).abs() < 0.01, "{mid:?}");
        assert!(s.hit((50.0, 30.0), 2.0, None) && !s.hit((50.0, 0.0), 2.0, None));
        s.drag_handle(&orig, 2, (50.0, 3.0));
        assert_eq!(s, orig);
    }

    /// Every bundled font loads, draws in its own face and falls back for glyphs it lacks.
    /// Renders target/fonts.png for a look.
    #[test]
    fn fonts_render() {
        let mut t = Text::load().unwrap();
        let mut pm = Pixmap::new(900, 40 * gfx::FONTS.len() as u32 + 20).unwrap();
        pm.fill(tiny_skia::Color::from_rgba8(110, 90, 70, 255));
        let mut widths = vec![];
        for (i, (name, _)) in gfx::FONTS.iter().enumerate() {
            let y = 12.0 + i as f32 * 40.0;
            for (x, c, style) in [
                (16.0, Rgba(255, 255, 255, 255), TextStyle::Plain),
                (320.0, Rgba(255, 92, 108, 255), TextStyle::Outline),
                (630.0, Rgba(255, 212, 59, 255), TextStyle::Label),
            ] {
                let s = Shape::Text { p: (x, y), s: name.to_string(), c, size: 24.0, font: i as u8, style, tail: None };
                s.draw(&mut pm.as_mut(), Some(&mut t));
            }
            widths.push(t.width_in(i as u8, "Handgloves 123", 24.0));
            assert!((t.width_in(i as u8, "Ж", 24.0) - t.width("Ж", 24.0)).abs() < 0.01, "{name}");
        }
        assert!(widths[2..].windows(2).all(|w| w[0] != w[1]), "{widths:?}");
        let png = encode(&pm, R { x: 0.0, y: 0.0, w: pm.width() as f32, h: pm.height() as f32 });
        std::fs::write(concat!(env!("CARGO_MANIFEST_DIR"), "/target/fonts.png"), png).unwrap();
    }
}
