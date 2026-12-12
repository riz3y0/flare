//! Annotations: drawing, hit-testing, bounds, handles and in-place editing.

use crate::editor::R;
use crate::gfx::{self, circle, fill, poly, rrect, stroke, Rgba, Text};
use tiny_skia::{FillRule, PathBuilder, PixmapMut, Rect, Transform};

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
    Line { a: P, b: P, c: Rgba, w: f32, kind: LineKind },
    Rect { a: P, b: P, c: Rgba, w: f32, fill: bool },
    Ellipse { a: P, b: P, c: Rgba, w: f32, fill: bool },
    Highlight { a: P, b: P, c: Rgba },
    /// p is the top-left of the text block; tail makes it a callout.
    Text { p: P, s: String, c: Rgba, size: f32, style: TextStyle, tail: Option<P> },
    Counter { p: P, n: u32, c: Rgba, r: f32 },
    Pixel { a: P, b: P, block: f32 },
    Blur { a: P, b: P, radius: f32 },
    Spotlight { a: P, b: P },
}

pub const PLACEHOLDER: &str = "Type…";

/// Text block size: (width, height, line height).
pub fn text_block(t: &mut Text, s: &str, size: f32) -> (f32, f32, f32) {
    let lh = size * 1.25;
    let shown = if s.is_empty() { PLACEHOLDER } else { s };
    let lines = shown.split('\n').count() as f32;
    let w = shown.split('\n').map(|l| t.width(l, size)).fold(0.0, f32::max);
    (w, lh * (lines - 1.0) + size * 1.2, lh)
}

fn label_pad(size: f32) -> (f32, f32) {
    (size * 0.5, size * 0.3)
}

fn draw_lines(t: &mut Text, pm: &mut PixmapMut, s: &str, p: P, size: f32, c: Rgba) {
    let (lh, asc) = (size * 1.25, t.ascent(size));
    for (i, line) in s.split('\n').enumerate() {
        t.draw(pm, line, p.0, p.1 + i as f32 * lh + asc, size, c);
    }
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
            | Shape::Spotlight { a, b } => Some((a, b)),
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
            Shape::Pen { pts, w, .. } => {
                let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
                for p in pts {
                    (x0, y0, x1, y1) = (x0.min(p.0), y0.min(p.1), x1.max(p.0), y1.max(p.1));
                }
                R::pts((x0, y0), (x1, y1)).grow(w / 2.0)
            }
            Shape::Line { a, b, w, .. } => R::pts(*a, *b).grow((w * 2.0).max(6.0)),
            Shape::Rect { a, b, w, .. } | Shape::Ellipse { a, b, w, .. } => R::pts(*a, *b).grow(w / 2.0),
            Shape::Highlight { a, b, .. } | Shape::Pixel { a, b, .. } | Shape::Blur { a, b, .. } | Shape::Spotlight { a, b } => {
                R::pts(*a, *b)
            }
            Shape::Text { p, s, size, style, tail, .. } => {
                let (w, h, _) = match t {
                    Some(t) => text_block(t, s, *size),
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
            Shape::Line { a, b, w, .. } => seg_dist(p, *a, *b) < w / 2.0 + tol,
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
            Shape::Highlight { a, b, .. } | Shape::Pixel { a, b, .. } | Shape::Blur { a, b, .. } => {
                R::pts(*a, *b).grow(tol).contains(p)
            }
            Shape::Spotlight { a, b } => edge(R::pts(*a, *b), 2.0),
            Shape::Text { .. } | Shape::Counter { .. } => self.bounds(t).grow(tol).contains(p),
        }
    }

    /// Draggable points of a selected shape; the index is the handle id.
    pub fn handles(&self) -> Vec<P> {
        match self {
            Shape::Line { a, b, .. } => vec![*a, *b],
            Shape::Text { tail: Some(t), .. } => vec![*t],
            Shape::Rect { a, b, .. }
            | Shape::Ellipse { a, b, .. }
            | Shape::Highlight { a, b, .. }
            | Shape::Pixel { a, b, .. }
            | Shape::Blur { a, b, .. }
            | Shape::Spotlight { a, b } => {
                let r = R::pts(*a, *b);
                vec![(r.x, r.y), (r.r(), r.y), (r.x, r.b()), (r.r(), r.b())]
            }
            _ => vec![],
        }
    }

    /// Move handle `id` of `orig` to p, writing the result into self.
    pub fn drag_handle(&mut self, orig: &Shape, id: usize, p: P) {
        *self = orig.clone();
        if let Shape::Line { a, b, .. } = self {
            if id == 0 { *a = p } else { *b = p }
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
            | Shape::Spotlight { a, b } => (a.0 - b.0).abs() < 2.0 || (a.1 - b.1).abs() < 2.0,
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
                let mut pb = PathBuilder::new();
                pb.move_to(pts[0].0, pts[0].1);
                for i in 1..pts.len() - 1 {
                    let m = ((pts[i].0 + pts[i + 1].0) / 2.0, (pts[i].1 + pts[i + 1].1) / 2.0);
                    pb.quad_to(pts[i].0, pts[i].1, m.0, m.1);
                }
                let l = pts[pts.len() - 1];
                pb.line_to(l.0, l.1);
                if let Some(p) = pb.finish() {
                    stroke(pm, &p, c, *w);
                }
            }
            Shape::Line { a, b, c, w, kind } => draw_line(pm, *a, *b, *c, *w, *kind, text),
            Shape::Rect { a, b, c, w, fill: f } => {
                let r = R::pts(*a, *b);
                if let Some(p) = rrect(r.x, r.y, r.w, r.h, w * 0.6) {
                    if *f { fill(pm, &p, *c) } else { stroke(pm, &p, *c, *w) }
                }
            }
            Shape::Ellipse { a, b, c, w, fill: f } => {
                let r = R::pts(*a, *b);
                if let Some(p) = Rect::from_xywh(r.x, r.y, r.w.max(1.0), r.h.max(1.0)).and_then(PathBuilder::from_oval) {
                    if *f { fill(pm, &p, *c) } else { stroke(pm, &p, *c, *w) }
                }
            }
            Shape::Highlight { a, b, c } => {
                let r = R::pts(*a, *b);
                if let Some(p) = rrect(r.x, r.y, r.w, r.h, 3.0) {
                    fill(pm, &p, c.a(0.35));
                }
            }
            Shape::Text { p, s, c, size, style, tail } => {
                let Some(t) = text else { return };
                draw_text(pm, t, *p, s, *c, *size, *style, *tail);
            }
            Shape::Counter { p, n, c, r } => {
                if let Some(sh) = circle(p.0, p.1 + r * 0.08, r + 1.5) {
                    fill(pm, &sh, Rgba(0, 0, 0, 255).a(0.3));
                }
                if let Some(cp) = circle(p.0, p.1, *r) {
                    fill(pm, &cp, *c);
                }
                if let Some(t) = text {
                    let s = n.to_string();
                    let size = r * 1.05;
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

fn draw_line(pm: &mut PixmapMut, a: P, b: P, c: Rgba, w: f32, kind: LineKind, text: Option<&mut Text>) {
    let len = dist(a, b).max(0.001);
    let (ux, uy) = ((b.0 - a.0) / len, (b.1 - a.1) / len);
    let (start_head, end_head) = match kind {
        LineKind::Arrow => (false, true),
        LineKind::Double => (true, true),
        _ => (false, false),
    };
    let heads = start_head as u8 + end_head as u8;
    let head = if heads > 0 { (w * 3.2 + 9.0).min(len / heads as f32) } else { 0.0 };
    let s = if start_head { (a.0 + ux * head * 0.7, a.1 + uy * head * 0.7) } else { a };
    let e = if end_head { (b.0 - ux * head * 0.7, b.1 - uy * head * 0.7) } else { b };
    if let Some(p) = poly(0.0, 0.0, 1.0, &[s, e], false) {
        stroke(pm, &p, c, w);
    }
    let mut arrowhead = |tip: P, ux: f32, uy: f32| {
        let base = (tip.0 - ux * head, tip.1 - uy * head);
        let (nx, ny) = (-uy * head * 0.55, ux * head * 0.55);
        if let Some(p) = poly(0.0, 0.0, 1.0, &[tip, (base.0 + nx, base.1 + ny), (base.0 - nx, base.1 - ny)], true) {
            fill(pm, &p, c);
            stroke(pm, &p, c, (w * 0.5).max(1.0));
        }
    };
    if end_head {
        arrowhead(b, ux, uy);
    }
    if start_head {
        arrowhead(a, -ux, -uy);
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
fn draw_text(pm: &mut PixmapMut, t: &mut Text, p: P, s: &str, c: Rgba, size: f32, style: TextStyle, tail: Option<P>) {
    let (shown, alpha) = if s.is_empty() { (PLACEHOLDER, 0.55) } else { (s, 1.0) };
    let (w, h, _) = text_block(t, s, size);
    if let Some(tip) = tail {
        // callout tail: a wedge from the block centre to the tip, covered by the box
        let (cx, cy) = (p.0 + w / 2.0, p.1 + h / 2.0);
        let d = dist((cx, cy), tip).max(1.0);
        let bw = (size * 0.45).min(h / 2.0);
        let (nx, ny) = (-(tip.1 - cy) / d * bw, (tip.0 - cx) / d * bw);
        if let Some(path) = poly(0.0, 0.0, 1.0, &[(cx + nx, cy + ny), tip, (cx - nx, cy - ny)], true) {
            fill(pm, &path, c);
        }
    }
    match style {
        TextStyle::Label => {
            let (px, py) = label_pad(size);
            let (bx, by, bw, bh) = (p.0 - px, p.1 - py, w + 2.0 * px, h + 2.0 * py);
            let rad = (size * 0.45).min(bh / 2.0);
            if let Some(sh) = rrect(bx, by + size * 0.08, bw, bh, rad) {
                fill(pm, &sh, Rgba(0, 0, 0, 255).a(0.25));
            }
            if let Some(bg) = rrect(bx, by, bw, bh, rad) {
                fill(pm, &bg, c);
            }
            draw_lines(t, pm, shown, p, size, c.contrast().a(alpha));
        }
        TextStyle::Outline => {
            let r = (size * 0.075).max(1.2);
            let o = c.contrast().a(alpha);
            for i in 0..12 {
                let ang = i as f32 * std::f32::consts::PI / 6.0;
                draw_lines(t, pm, shown, (p.0 + ang.cos() * r, p.1 + ang.sin() * r), size, o);
            }
            draw_lines(t, pm, shown, p, size, c.a(alpha));
        }
        TextStyle::Plain => {
            let o = (size * 0.06).max(1.0);
            draw_lines(t, pm, shown, (p.0 + o, p.1 + o), size, c.contrast().a(0.45 * alpha));
            draw_lines(t, pm, shown, p, size, c.a(alpha));
        }
    }
}

/// Caret position (x, top y) after `caret` chars of `s` in a text block at p.
pub fn caret_pos(t: &mut Text, s: &str, caret: usize, p: P, size: f32) -> P {
    let before: String = s.chars().take(caret).collect();
    let line = before.split('\n').count() - 1;
    let last = before.rsplit('\n').next().unwrap_or("");
    (p.0 + t.width(last, size), p.1 + line as f32 * size * 1.25)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::encode;
    use tiny_skia::Pixmap;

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
            Shape::Line { a: (120.0, 20.0), b: (200.0, 80.0), c: red, w: 4.0, kind: LineKind::Arrow },
            Shape::Line { a: (220.0, 20.0), b: (300.0, 80.0), c: red, w: 3.0, kind: LineKind::Double },
            Shape::Line { a: (320.0, 60.0), b: (470.0, 60.0), c: red, w: 3.0, kind: LineKind::Ruler },
            Shape::Rect { a: (490.0, 20.0), b: (570.0, 80.0), c: red, w: 4.0, fill: false },
            Shape::Ellipse { a: (590.0, 20.0), b: (670.0, 80.0), c: red, w: 4.0, fill: true },
            Shape::Counter { p: (710.0, 50.0), n: 3, c: red, r: 15.0 },
            Shape::Text { p: (20.0, 110.0), s: "Plain text".into(), c: Rgba(255, 255, 255, 255), size: 24.0, style: TextStyle::Plain, tail: None },
            Shape::Text { p: (180.0, 110.0), s: "Outlined".into(), c: red, size: 24.0, style: TextStyle::Outline, tail: None },
            Shape::Text { p: (360.0, 110.0), s: "Callout\ntwo lines".into(), c: red, size: 20.0, style: TextStyle::Label, tail: Some((560.0, 160.0)) },
            Shape::Highlight { a: (20.0, 170.0), b: (180.0, 200.0), c: Rgba(255, 212, 59, 255) },
            Shape::Pixel { a: (200.0, 170.0), b: (330.0, 290.0), block: 12.0 },
            Shape::Blur { a: (350.0, 200.0), b: (480.0, 290.0), radius: 6.0 },
            Shape::Spotlight { a: (520.0, 200.0), b: (740.0, 280.0) },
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
}
