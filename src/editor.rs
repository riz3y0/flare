//! Editor: selection, tools, toolbar, animations, painting, input.

use crate::gfx::{self, circle, fill, poly, rrect, shadow, stroke, Rgba, Text};
use crate::App;
use smithay_client_toolkit::seat::{
    keyboard::{KeyEvent, Keysym},
    pointer::CursorIcon,
};
use std::{f32::consts::PI, io::Write, process::Command, process::Stdio, time::Instant};
use tiny_skia::{FillRule, Mask, PathBuilder, Pixmap, PixmapMut, PixmapPaint, Rect, Transform};

type P = (f32, f32);
const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct R {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl R {
    fn pts(a: P, b: P) -> R {
        R { x: a.0.min(b.0), y: a.1.min(b.1), w: (a.0 - b.0).abs(), h: (a.1 - b.1).abs() }
    }
    fn contains(&self, p: P) -> bool {
        p.0 >= self.x && p.0 < self.x + self.w && p.1 >= self.y && p.1 < self.y + self.h
    }
    fn r(&self) -> f32 {
        self.x + self.w
    }
    fn b(&self) -> f32 {
        self.y + self.h
    }
    pub fn clamp(&self, w: f32, h: f32) -> R {
        let (x0, y0) = (self.x.clamp(0.0, w), self.y.clamp(0.0, h));
        R::pts((x0, y0), (self.r().clamp(0.0, w), self.b().clamp(0.0, h)))
    }
    fn approach(&mut self, t: R, rate: f32, dt: f32) -> bool {
        let mut a = approach(&mut self.x, t.x, rate, dt, 0.3);
        a |= approach(&mut self.y, t.y, rate, dt, 0.3);
        a |= approach(&mut self.w, t.w, rate, dt, 0.3);
        a | approach(&mut self.h, t.h, rate, dt, 0.3)
    }
}

/// Exponential approach toward t; returns true while still moving.
fn approach(v: &mut f32, t: f32, rate: f32, dt: f32, eps: f32) -> bool {
    *v += (t - *v) * (1.0 - (-rate * dt).exp());
    if (*v - t).abs() <= eps {
        *v = t;
        false
    } else {
        true
    }
}

fn ease(t: f32) -> f32 {
    1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(3)
}

fn dist(a: P, b: P) -> f32 {
    ((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)).sqrt()
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tool {
    Select,
    Pen,
    Line,
    Arrow,
    Rect,
    Ellipse,
    Marker,
    Text,
    Counter,
    Pixel,
}

const TOOLS: [(Tool, &str, char); 10] = [
    (Tool::Select, "Select", 'V'),
    (Tool::Pen, "Pencil", 'P'),
    (Tool::Line, "Line", 'L'),
    (Tool::Arrow, "Arrow", 'A'),
    (Tool::Rect, "Rectangle", 'R'),
    (Tool::Ellipse, "Ellipse", 'E'),
    (Tool::Marker, "Marker", 'M'),
    (Tool::Text, "Text", 'T'),
    (Tool::Counter, "Counter", 'N'),
    (Tool::Pixel, "Pixelate", 'B'),
];

#[derive(Clone, Copy, PartialEq, Debug)]
enum Item {
    Tool(Tool),
    Color(usize),
    Undo,
    Copy,
    Save,
    Close,
    Sep,
}

#[derive(Clone, Debug)]
pub enum Shape {
    Pen { pts: Vec<P>, c: Rgba, w: f32 },
    Line { a: P, b: P, c: Rgba, w: f32, arrow: bool },
    Rect { a: P, b: P, c: Rgba, w: f32, fill: bool },
    Ellipse { a: P, b: P, c: Rgba, w: f32, fill: bool },
    Text { p: P, s: String, c: Rgba, size: f32 },
    Counter { p: P, n: u32, c: Rgba, r: f32 },
    Pixel { a: P, b: P, block: f32 },
}

#[derive(Clone, Copy, Debug)]
pub enum Drag {
    None,
    Pending { start: P },
    NewSel { start: P },
    Move { grab: P, orig: R },
    Resize { edges: u8, orig: R },
    Draw,
}

pub struct Theme {
    accent: Rgba,
    on_accent: Rgba,
    surface: Rgba,
    highest: Rgba,
    text: Rgba,
    outline: Rgba,
}

impl Theme {
    /// Vesper's live palette if present, else its defaults.
    pub fn load() -> Theme {
        let path = format!("{}/.local/state/vesper/colors.json", std::env::var("HOME").unwrap_or_default());
        let v: serde_json::Value = std::fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        let get = |k: &str, d: &str| v[k].as_str().and_then(Rgba::hex).or(Rgba::hex(d)).unwrap();
        Theme {
            accent: get("accent", "#cabeff"),
            on_accent: get("onAccent", "#32275f"),
            surface: get("surface", "#1b1a21"),
            highest: get("highest", "#3a3f48"),
            text: get("text", "#e6e1e9"),
            outline: get("outline", "#5d6168"),
        }
    }
}

pub fn palette(t: &Theme) -> Vec<Rgba> {
    let mut v: Vec<Rgba> = ["#ff5c6c", "#ffa94d", "#ffd43b", "#51cf66"].iter().filter_map(|h| Rgba::hex(h)).collect();
    v.push(t.accent);
    v.push(Rgba(248, 249, 250, 255));
    v.push(Rgba(24, 25, 29, 255));
    v
}

pub fn draw_shape(pm: &mut PixmapMut, s: &Shape, text: Option<&mut Text>) {
    match s {
        Shape::Pen { pts, c, w } => {
            if pts.len() == 1 {
                if let Some(p) = circle(pts[0].0, pts[0].1, w / 2.0) {
                    fill(pm, &p, *c);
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
                stroke(pm, &p, *c, *w);
            }
        }
        Shape::Line { a, b, c, w, arrow } => {
            let len = dist(*a, *b).max(0.001);
            let (ux, uy) = ((b.0 - a.0) / len, (b.1 - a.1) / len);
            let head = if *arrow { (w * 3.2 + 9.0).min(len) } else { 0.0 };
            let end = (b.0 - ux * head * 0.7, b.1 - uy * head * 0.7);
            if let Some(p) = poly(0.0, 0.0, 1.0, &[*a, end], false) {
                stroke(pm, &p, *c, *w);
            }
            if *arrow {
                let base = (b.0 - ux * head, b.1 - uy * head);
                let (nx, ny) = (-uy * head * 0.55, ux * head * 0.55);
                let tri = [*b, (base.0 + nx, base.1 + ny), (base.0 - nx, base.1 - ny)];
                if let Some(p) = poly(0.0, 0.0, 1.0, &tri, true) {
                    fill(pm, &p, *c);
                    stroke(pm, &p, *c, (w * 0.5).max(1.0));
                }
            }
        }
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
        Shape::Text { p, s, c, size } => {
            if let Some(t) = text {
                let base = p.1 + t.ascent(*size);
                let o = (size * 0.06).max(1.0);
                t.draw(pm, s, p.0 + o, base + o, *size, c.contrast().a(0.45));
                t.draw(pm, s, p.0, base, *size, *c);
            }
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
    }
}

fn degenerate(s: &Shape) -> bool {
    match s {
        Shape::Line { a, b, .. } => dist(*a, *b) < 2.0,
        Shape::Rect { a, b, .. } | Shape::Ellipse { a, b, .. } | Shape::Pixel { a, b, .. } => {
            (a.0 - b.0).abs() < 2.0 || (a.1 - b.1).abs() < 2.0
        }
        _ => false,
    }
}

/// Crop to r and encode as RGB PNG.
pub fn encode(img: &Pixmap, r: R) -> Vec<u8> {
    let iw = img.width() as usize;
    let (x0, y0) = (r.x.round().max(0.0) as usize, r.y.round().max(0.0) as usize);
    let x1 = (r.r().round() as usize).min(iw);
    let y1 = (r.b().round() as usize).min(img.height() as usize);
    let (w, h) = (x1.saturating_sub(x0).max(1), y1.saturating_sub(y0).max(1));
    let d = img.data();
    let mut rgb = Vec::with_capacity(w * h * 3);
    for y in y0..y0 + h {
        for x in x0..x0 + w {
            let i = (y * iw + x) * 4;
            rgb.extend_from_slice(&[d[i + 2], d[i + 1], d[i]]);
        }
    }
    let mut out = Vec::new();
    {
        let mut e = png::Encoder::new(&mut out, w as u32, h as u32);
        e.set_color(png::ColorType::Rgb);
        e.set_depth(png::BitDepth::Eight);
        e.set_compression(png::Compression::Fast);
        let mut wr = e.write_header().expect("png header");
        wr.write_image_data(&rgb).expect("png data");
    }
    out
}

/// Save to ~/Pictures/Screenshots and/or copy via wl-copy, then notify.
pub fn output(png: Vec<u8>, copy: bool, save: bool) {
    let mut path = None;
    if save {
        let dir = std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default()).join("Pictures/Screenshots");
        let _ = std::fs::create_dir_all(&dir);
        let p = dir.join(chrono::Local::now().format("Screenshot from %Y-%m-%d %H-%M-%S.png").to_string());
        match std::fs::write(&p, &png) {
            Ok(()) => path = Some(p),
            Err(e) => eprintln!("flare: save failed: {e}"),
        }
    }
    let mut copied = false;
    if copy {
        if let Ok(mut c) = Command::new("wl-copy").args(["-t", "image/png"]).stdin(Stdio::piped()).spawn() {
            if let Some(mut si) = c.stdin.take() {
                copied = si.write_all(&png).is_ok();
            }
            copied &= c.wait().is_ok_and(|s| s.success());
        }
    }
    let title = match (copied, path.is_some()) {
        (true, true) => "Screenshot copied & saved",
        (true, false) => "Screenshot copied",
        (false, true) => "Screenshot saved",
        _ => "Screenshot failed",
    };
    let mut n = Command::new("notify-send");
    n.args(["-a", "flare", "-t", "3000"]);
    if let Some(p) = &path {
        n.arg("-i").arg(p);
    }
    n.arg(title);
    if let Some(p) = &path {
        n.arg(p.file_name().unwrap_or_default());
    }
    let _ = n.spawn();
}

fn tip(it: Item) -> Option<String> {
    Some(match it {
        Item::Tool(t) => {
            let (_, name, key) = TOOLS.iter().find(|x| x.0 == t)?;
            format!("{name}   {key}")
        }
        Item::Undo => "Undo   Ctrl+Z".into(),
        Item::Copy => "Copy   Ctrl+C".into(),
        Item::Save => "Save   Ctrl+S".into(),
        Item::Close => "Close   Esc".into(),
        _ => return None,
    })
}

fn edge_icon(e: u8) -> CursorIcon {
    match e {
        5 => CursorIcon::NwResize,
        6 => CursorIcon::NeResize,
        9 => CursorIcon::SwResize,
        10 => CursorIcon::SeResize,
        1 | 2 => CursorIcon::EwResize,
        4 | 8 => CursorIcon::NsResize,
        _ => CursorIcon::Move,
    }
}

/// Toolbar icons, drawn on a 20-unit grid centred at (cx, cy), unit s.
fn icon(pm: &mut PixmapMut, it: Item, cx: f32, cy: f32, s: f32, c: Rgba, filled: bool) {
    let lw = 1.8 * s;
    let st = |pm: &mut PixmapMut, pts: &[P], close: bool| {
        if let Some(p) = poly(cx, cy, s, pts, close) {
            stroke(pm, &p, c, lw);
        }
    };
    match it {
        Item::Tool(Tool::Select) => {
            let pts = [(-4.0, -7.5), (-4.0, 6.0), (-0.6, 2.8), (1.9, 8.4), (4.2, 7.4), (1.8, 1.9), (6.4, 1.9)];
            if let Some(p) = poly(cx, cy, s, &pts, true) {
                fill(pm, &p, c);
            }
        }
        Item::Tool(Tool::Pen) => {
            let mut pb = PathBuilder::new();
            pb.move_to(cx - 7.0 * s, cy + 3.0 * s);
            pb.cubic_to(cx - 3.0 * s, cy - 9.0 * s, cx + 1.0 * s, cy + 9.0 * s, cx + 7.0 * s, cy - 4.0 * s);
            if let Some(p) = pb.finish() {
                stroke(pm, &p, c, lw);
            }
        }
        Item::Tool(Tool::Line) => st(pm, &[(-6.0, 6.0), (6.0, -6.0)], false),
        Item::Tool(Tool::Arrow) => {
            st(pm, &[(-6.0, 6.0), (5.0, -5.0)], false);
            st(pm, &[(-1.0, -5.0), (5.0, -5.0), (5.0, 1.0)], false);
        }
        Item::Tool(Tool::Rect) => {
            if let Some(p) = rrect(cx - 7.0 * s, cy - 5.0 * s, 14.0 * s, 10.0 * s, 1.5 * s) {
                if filled { fill(pm, &p, c) } else { stroke(pm, &p, c, lw) }
            }
        }
        Item::Tool(Tool::Ellipse) => {
            if let Some(p) = Rect::from_xywh(cx - 7.0 * s, cy - 5.5 * s, 14.0 * s, 11.0 * s).and_then(PathBuilder::from_oval) {
                if filled { fill(pm, &p, c) } else { stroke(pm, &p, c, lw) }
            }
        }
        Item::Tool(Tool::Marker) => {
            if let Some(p) = poly(cx, cy, s, &[(-6.0, 3.5), (6.0, -3.5)], false) {
                stroke(pm, &p, c.a(0.55), 6.0 * s);
            }
        }
        Item::Tool(Tool::Text) => {
            st(pm, &[(-6.0, -6.0), (6.0, -6.0)], false);
            st(pm, &[(0.0, -6.0), (0.0, 7.0)], false);
        }
        Item::Tool(Tool::Counter) => {
            if let Some(p) = circle(cx, cy, 7.5 * s) {
                stroke(pm, &p, c, lw);
            }
            st(pm, &[(-1.8, -2.4), (0.6, -4.0), (0.6, 4.0)], false);
        }
        Item::Tool(Tool::Pixel) => {
            for i in 0..3 {
                for j in 0..3 {
                    let a = if (i + j) % 2 == 0 { 1.0 } else { 0.35 };
                    if let Some(p) = rrect(cx + (-6.0 + i as f32 * 4.2) * s, cy + (-6.0 + j as f32 * 4.2) * s, 3.6 * s, 3.6 * s, 0.8 * s) {
                        fill(pm, &p, c.a(a));
                    }
                }
            }
        }
        Item::Undo => {
            let mut pb = PathBuilder::new();
            pb.move_to(cx + 6.0 * s, cy + 6.0 * s);
            pb.cubic_to(cx + 6.5 * s, cy - 3.0 * s, cx - 1.0 * s, cy - 4.5 * s, cx - 5.5 * s, cy - 1.0 * s);
            if let Some(p) = pb.finish() {
                stroke(pm, &p, c, lw);
            }
            st(pm, &[(-6.0, -6.0), (-5.5, -1.0), (-0.5, -1.8)], false);
        }
        Item::Copy => {
            for (x, y) in [(-6.5, -7.0), (-2.5, -3.5)] {
                if let Some(p) = rrect(cx + x * s, cy + y * s, 9.0 * s, 10.5 * s, 2.0 * s) {
                    stroke(pm, &p, c, lw);
                }
            }
        }
        Item::Save => {
            st(pm, &[(0.0, -7.0), (0.0, 3.0)], false);
            st(pm, &[(-4.0, -1.0), (0.0, 3.0), (4.0, -1.0)], false);
            st(pm, &[(-7.0, 3.0), (-7.0, 7.0), (7.0, 7.0), (7.0, 3.0)], false);
        }
        Item::Close => {
            st(pm, &[(-5.0, -5.0), (5.0, 5.0)], false);
            st(pm, &[(5.0, -5.0), (-5.0, 5.0)], false);
        }
        Item::Color(_) | Item::Sep => {}
    }
}

impl App {
    fn u(&self, v: f32) -> f32 {
        v * self.k
    }
    fn full(&self) -> R {
        R { x: 0.0, y: 0.0, w: self.w as f32, h: self.h as f32 }
    }
    fn stroke_w(&self) -> f32 {
        self.u(self.thick)
    }
    fn text_size(&self) -> f32 {
        self.u(12.0 + self.thick * 2.5)
    }
    fn counter_r(&self) -> f32 {
        self.u(9.0 + self.thick * 1.5)
    }
    fn toast(&mut self, s: &str) {
        self.toast = Some((s.into(), Instant::now()));
    }

    /// Pick up results of the startup threads (font, niri windows).
    fn poll_bg(&mut self) {
        if let Some(rx) = &self.win_rx {
            if let Ok((placed, tiles)) = rx.try_recv() {
                let (k, full) = (self.k, self.full());
                let tiled = crate::place_tiles(&tiles, &self.shot, k);
                self.windows = placed
                    .into_iter()
                    .map(|r| R { x: r.x * k, y: r.y * k, w: r.w * k, h: r.h * k })
                    .chain(tiled)
                    .map(|r| r.clamp(full.w, full.h))
                    .filter(|r| r.w > 4.0 && r.h > 4.0)
                    .collect();
                self.win_rx = None;
                if std::env::var_os("FLARE_DEBUG").is_some() {
                    eprintln!("flare: windows {:?}", self.windows);
                }
            }
        }
    }

    fn font(&mut self, block: bool) -> Option<&mut Text> {
        if self.text.is_none() {
            if let Some(rx) = &self.font_rx {
                let got = if block { rx.recv().ok() } else { rx.try_recv().ok() };
                if let Some(t) = got {
                    self.text = t;
                    self.font_rx = None;
                }
            }
        }
        self.text.as_mut()
    }

    // ── toolbar layout ───────────────────────────────────────────────────

    fn items(&self) -> Vec<Item> {
        let mut v: Vec<Item> = TOOLS.iter().map(|t| Item::Tool(t.0)).collect();
        v.push(Item::Sep);
        v.extend((0..self.palette.len()).map(Item::Color));
        v.push(Item::Sep);
        v.extend([Item::Undo, Item::Copy, Item::Save, Item::Close]);
        v
    }

    fn bar_layout(&self, o: P) -> (R, Vec<(Item, R)>) {
        let (pad, bh) = (self.u(6.0), self.u(36.0));
        let mut x = o.0 + pad;
        let mut v = vec![];
        for it in self.items() {
            let w = self.u(match it {
                Item::Color(_) => 27.0,
                Item::Sep => 13.0,
                _ => 36.0,
            });
            v.push((it, R { x, y: o.1 + pad, w, h: bh }));
            x += w;
        }
        (R { x: o.0, y: o.1, w: x - o.0 + pad, h: bh + 2.0 * pad }, v)
    }

    fn bar_target(&self, s: R) -> P {
        let (panel, _) = self.bar_layout((0.0, 0.0));
        let m = self.u(12.0);
        let (sw, sh) = (self.w as f32, self.h as f32);
        let x = (s.x + s.w / 2.0 - panel.w / 2.0).clamp(m, (sw - panel.w - m).max(m));
        let y = if s.b() + m + panel.h <= sh - m {
            s.b() + m
        } else if s.y - m - panel.h >= m {
            s.y - m - panel.h
        } else {
            (s.b() - panel.h - m).max(m)
        };
        (x, y)
    }

    fn over_bar(&self, p: P) -> bool {
        self.bar_t > 0.5 && self.bar_layout(self.bar_pos).0.contains(p)
    }

    fn bar_hit(&self, p: P) -> Option<usize> {
        if self.bar_t < 0.5 {
            return None;
        }
        self.bar_layout(self.bar_pos).1.iter().position(|(it, r)| *it != Item::Sep && r.contains(p))
    }

    // ── animation ────────────────────────────────────────────────────────

    pub(crate) fn tick(&mut self, dt: f32) -> bool {
        self.poll_bg();
        let mut anim = false;

        if self.t_open < 1.0 {
            self.t_open = (self.t_open + dt / 0.18).min(1.0);
            anim = true;
        }
        let lvl = 0.5 * ease(self.t_open);
        if self.dim_dirty || (lvl - self.dim_level).abs() > 0.002 {
            gfx::darken(self.art.data(), self.dim.data_mut(), lvl);
            self.dim_level = lvl;
            self.dim_dirty = false;
        }

        match self.sel {
            Some(t) if self.sel_anim => {
                self.sel_anim = self.selv.approach(t, 20.0, dt);
                anim |= self.sel_anim;
            }
            Some(t) => self.selv = t,
            None => {}
        }

        let show_hover = self.sel.is_none() && matches!(self.drag, Drag::None | Drag::Pending { .. }) && self.hover.is_some();
        if let Some(h) = self.hover {
            if self.hv_a < 0.02 {
                self.hv = h;
            } else {
                anim |= self.hv.approach(h, 24.0, dt);
            }
        }
        anim |= approach(&mut self.hv_a, show_hover as u8 as f32, 18.0, dt, 0.01);

        let bar_on = self.sel.is_some() && matches!(self.drag, Drag::None | Drag::Draw);
        anim |= approach(&mut self.bar_t, bar_on as u8 as f32, 16.0, dt, 0.01);
        if let Some(s) = self.sel {
            let t = self.bar_target(s);
            if self.bar_t < 0.02 {
                self.bar_pos = t;
            } else {
                anim |= approach(&mut self.bar_pos.0, t.0, 18.0, dt, 0.3);
                anim |= approach(&mut self.bar_pos.1, t.1, 18.0, dt, 0.3);
            }
        }
        let (_, lay) = self.bar_layout((0.0, 0.0));
        if let Some((_, r)) = lay.iter().find(|(it, _)| *it == Item::Tool(self.tool)) {
            anim |= approach(&mut self.pill_x, r.x, 22.0, dt, 0.3);
        }
        self.item_hover.resize(lay.len(), 0.0);
        for (i, v) in self.item_hover.iter_mut().enumerate() {
            anim |= approach(v, (self.hot_item == Some(i)) as u8 as f32, 20.0, dt, 0.01);
        }

        anim |= approach(&mut self.picker_t, self.picker.is_some() as u8 as f32, 22.0, dt, 0.01);
        if self.toast.as_ref().is_some_and(|t| t.1.elapsed().as_secs_f32() > 1.6) {
            self.toast = None;
        }
        if self.hud.is_some_and(|t| t.elapsed().as_secs_f32() > 0.8) {
            self.hud = None;
        }
        anim | self.toast.is_some() | self.hud.is_some() | self.font_rx.is_some()
    }

    // ── painting ─────────────────────────────────────────────────────────

    pub(crate) fn paint(&mut self, pm: &mut PixmapMut) {
        let _ = self.font(false);
        pm.data_mut().copy_from_slice(self.dim.data());

        if self.sel.is_some() {
            self.copy_bright(pm, self.selv, 1.0);
        } else if self.hv_a > 0.01 {
            self.copy_bright(pm, self.hv, self.hv_a);
        }

        if let Some(s) = &self.cur {
            draw_shape(pm, s, self.text.as_mut());
        }
        if let Some((p, s)) = &self.editing {
            let (size, c, k) = (self.text_size(), self.palette[self.color], self.k);
            if let Some(t) = self.text.as_mut() {
                let shape = Shape::Text { p: *p, s: s.clone(), c, size };
                let w = t.width(s, size);
                draw_shape(pm, &shape, Some(&mut *t));
                if let Some(cp) = poly(0.0, 0.0, 1.0, &[(p.0 + w + 2.0 * k, p.1), (p.0 + w + 2.0 * k, p.1 + size * 1.15)], false) {
                    stroke(pm, &cp, c, 2.0 * k);
                }
            }
        }
        if self.tool == Tool::Counter && matches!(self.drag, Drag::None) && self.hot_item.is_none() && self.picker.is_none() {
            let n = self.shapes.iter().filter(|s| matches!(s, Shape::Counter { .. })).count() as u32 + 1;
            let ghost = Shape::Counter { p: self.mouse, n, c: self.palette[self.color].a(0.55), r: self.counter_r() };
            draw_shape(pm, &ghost, self.text.as_mut());
        }

        self.paint_selection(pm);
        let selecting = self.sel.is_none() || matches!(self.drag, Drag::NewSel { .. } | Drag::Resize { .. });
        if selecting && self.mouse.0 >= 0.0 && !self.over_bar(self.mouse) {
            self.paint_loupe(pm);
        }
        if self.bar_t > 0.01 {
            self.paint_bar(pm);
        }
        self.paint_picker(pm);
        self.paint_hud(pm);
        self.paint_toast(pm);
    }

    /// Show the undimmed image inside r, blended by a.
    fn copy_bright(&self, pm: &mut PixmapMut, r: R, a: f32) {
        let w = self.w as usize;
        let r = r.clamp(self.w as f32, self.h as f32);
        let (x0, y0, x1, y1) = (r.x.round() as usize, r.y.round() as usize, r.r().round() as usize, r.b().round() as usize);
        let (src, dim) = (self.art.data(), self.dim.data());
        let dst = pm.data_mut();
        let f = (a.clamp(0.0, 1.0) * 256.0) as u32;
        for y in y0..y1 {
            let (s, e) = ((y * w + x0) * 4, (y * w + x1) * 4);
            if f >= 255 {
                dst[s..e].copy_from_slice(&src[s..e]);
            } else {
                for i in s..e {
                    dst[i] = ((src[i] as u32 * f + dim[i] as u32 * (256 - f)) >> 8) as u8;
                }
            }
        }
    }

    fn label_w(&mut self, s: &str, size: f32) -> f32 {
        self.text.as_mut().map(|t| t.width(s, size) + size * 1.5).unwrap_or(0.0)
    }

    /// Rounded pill with text, top-left at (x, y).
    fn label(&mut self, pm: &mut PixmapMut, s: &str, x: f32, y: f32, size: f32, bg: Rgba, fg: Rgba) {
        let Some(t) = self.text.as_mut() else { return };
        let (pw, ph) = (t.width(s, size) + size * 1.5, size * 2.0);
        if let Some(p) = rrect(x, y, pw, ph, ph / 2.0) {
            fill(pm, &p, bg);
        }
        t.draw(pm, s, x + size * 0.75, y + ph / 2.0 + size * 0.364, size, fg);
    }

    fn paint_selection(&mut self, pm: &mut PixmapMut) {
        let th = &self.theme;
        let (acc, surf, txt) = (th.accent, th.surface, th.text);
        if self.sel.is_none() {
            if self.hv_a > 0.01 {
                let r = self.hv;
                if let Some(p) = rrect(r.x + 1.0, r.y + 1.0, r.w - 2.0, r.h - 2.0, self.u(6.0)) {
                    stroke(pm, &p, acc.a(self.hv_a), self.u(2.0));
                }
            }
            return;
        }
        let r = self.selv;
        if let Some(p) = Rect::from_xywh(r.x - 0.5, r.y - 0.5, r.w + 1.0, r.h + 1.0).map(PathBuilder::from_rect) {
            stroke(pm, &p, Rgba(0, 0, 0, 255).a(0.35), self.u(3.5));
            stroke(pm, &p, acc, self.u(1.5));
        }
        if self.tool == Tool::Select && !matches!(self.drag, Drag::NewSel { .. }) {
            let (cx, cy) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
            for (x, y) in [(r.x, r.y), (r.r(), r.y), (r.x, r.b()), (r.r(), r.b()), (cx, r.y), (cx, r.b()), (r.x, cy), (r.r(), cy)] {
                if let Some(p) = circle(x, y, self.u(5.0)) {
                    fill(pm, &p, acc);
                    stroke(pm, &p, surf, self.u(1.5));
                }
            }
        }
        let size = self.u(11.5);
        let s = format!("{} × {}", r.w.round(), r.h.round());
        let lh = size * 2.0;
        let y = if r.y - self.u(8.0) - lh >= 0.0 { r.y - self.u(8.0) - lh } else { r.y + self.u(8.0) };
        self.label(pm, &s, r.x, y, size, surf.a(0.92), txt);
    }

    fn paint_loupe(&mut self, pm: &mut PixmapMut) {
        let (n, cell) = (15usize, (7.0 * self.k).round().max(1.0) as usize);
        let l = n * cell;
        let Some(mut lp) = Pixmap::new(l as u32, l as u32) else { return };
        let (mx, my) = (self.mouse.0.floor() as i32, self.mouse.1.floor() as i32);
        let (w, h) = (self.w as i32, self.h as i32);
        let src = self.art.data();
        let mut center = [0u8; 4];
        {
            let d = lp.data_mut();
            for cy in 0..n {
                for cx in 0..n {
                    let (sx, sy) = (mx + cx as i32 - 7, my + cy as i32 - 7);
                    let px = if sx >= 0 && sy >= 0 && sx < w && sy < h {
                        let i = ((sy * w + sx) * 4) as usize;
                        [src[i], src[i + 1], src[i + 2], 255]
                    } else {
                        [0, 0, 0, 255]
                    };
                    if cx == 7 && cy == 7 {
                        center = px;
                    }
                    for yy in 0..cell {
                        let row = ((cy * cell + yy) * l + cx * cell) * 4;
                        for xx in 0..cell {
                            d[row + xx * 4..row + xx * 4 + 4].copy_from_slice(&px);
                        }
                    }
                }
            }
        }
        let k = self.k;
        {
            let mut lpm = lp.as_mut();
            let c0 = (7 * cell) as f32;
            if let Some(p) = Rect::from_xywh(c0, c0, cell as f32, cell as f32).map(PathBuilder::from_rect) {
                let cc = Rgba(center[2], center[1], center[0], 255).contrast();
                stroke(&mut lpm, &p, cc, 1.2 * k);
            }
        }
        let lf = l as f32;
        if let (Some(mut mask), Some(cp)) = (Mask::new(l as u32, l as u32), circle(lf / 2.0, lf / 2.0, lf / 2.0)) {
            mask.fill_path(&cp, FillRule::Winding, true, Transform::identity());
            lp.apply_mask(&mask);
        }
        let off = self.u(26.0);
        let lh = self.u(22.0);
        let mut x = self.mouse.0 + off;
        let mut y = self.mouse.1 + off;
        if x + lf > self.w as f32 {
            x = self.mouse.0 - off - lf;
        }
        if y + lf + lh + self.u(8.0) > self.h as f32 {
            y = self.mouse.1 - off - lf - lh - self.u(8.0);
        }
        if let Some(p) = circle(x + lf / 2.0, y + lf / 2.0 + 2.0 * k, lf / 2.0 + 3.0 * k) {
            fill(pm, &p, Rgba(0, 0, 0, 255).a(0.3));
        }
        pm.draw_pixmap(x as i32, y as i32, lp.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
        if let Some(p) = circle(x + lf / 2.0, y + lf / 2.0, lf / 2.0) {
            stroke(pm, &p, self.theme.accent, 2.0 * k);
        }
        let s = format!("{}, {}   #{:02X}{:02X}{:02X}", mx, my, center[2], center[1], center[0]);
        let size = self.u(11.0);
        let lw = self.label_w(&s, size);
        let (bg, fg) = (self.theme.surface.a(0.92), self.theme.text);
        self.label(pm, &s, x + lf / 2.0 - lw / 2.0, y + lf + self.u(8.0), size, bg, fg);
    }

    fn paint_bar(&mut self, pm: &mut PixmapMut) {
        let a = ease(self.bar_t);
        let k = self.k;
        let origin = (self.bar_pos.0, self.bar_pos.1 + (1.0 - a) * self.u(12.0));
        let (panel, lay) = self.bar_layout(origin);
        let th = &self.theme;
        let (surf, txt, acc, on_acc, hi, outl) = (th.surface, th.text, th.accent, th.on_accent, th.highest, th.outline);
        let rad = self.u(16.0);
        shadow(pm, panel.x, panel.y, panel.w, panel.h, rad, k, a);
        if let Some(p) = rrect(panel.x, panel.y, panel.w, panel.h, rad) {
            fill(pm, &p, surf.a(0.96 * a));
            stroke(pm, &p, outl.a(0.45 * a), k);
        }
        // sliding pill behind the active tool
        let (bw, bh) = (self.u(36.0), self.u(36.0));
        if let Some(p) = rrect(panel.x + self.pill_x + 2.0 * k, panel.y + self.u(6.0) + 2.0 * k, bw - 4.0 * k, bh - 4.0 * k, self.u(11.0)) {
            fill(pm, &p, acc.a(a));
        }
        let pill_c = panel.x + self.pill_x + bw / 2.0;
        for (i, (it, r)) in lay.iter().enumerate() {
            let hv = self.item_hover.get(i).copied().unwrap_or(0.0);
            let (cx, cy) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
            match *it {
                Item::Sep => {
                    if let Some(p) = poly(0.0, 0.0, 1.0, &[(cx, r.y + 8.0 * k), (cx, r.b() - 8.0 * k)], false) {
                        stroke(pm, &p, outl.a(0.6 * a), k);
                    }
                }
                Item::Color(ci) => {
                    let rr = self.u(8.0) * (1.0 + 0.18 * hv);
                    if let Some(p) = circle(cx, cy, rr) {
                        fill(pm, &p, self.palette[ci].a(a));
                        stroke(pm, &p, Rgba(255, 255, 255, 255).a(0.18 * a), k);
                    }
                    if ci == self.color {
                        if let Some(p) = circle(cx, cy, rr + self.u(3.5)) {
                            stroke(pm, &p, txt.a(a), 1.6 * k);
                        }
                    }
                }
                _ => {
                    if hv > 0.01 && (cx - pill_c).abs() > 1.0 {
                        if let Some(p) = rrect(r.x + 2.0 * k, r.y + 2.0 * k, r.w - 4.0 * k, r.h - 4.0 * k, self.u(11.0)) {
                            fill(pm, &p, hi.a(hv * a));
                        }
                    }
                    // icon colour crossfades with the pill as it slides over
                    let over = (1.0 - ((cx - pill_c).abs() / bw)).clamp(0.0, 1.0);
                    let c = mix(txt, on_acc, if matches!(it, Item::Tool(_)) { over } else { 0.0 }).a(a);
                    let filled = self.fill && matches!(it, Item::Tool(Tool::Rect | Tool::Ellipse));
                    icon(pm, *it, cx, cy, 0.95 * k, c, filled);
                }
            }
        }
        // tooltip
        if let Some(i) = self.hot_item {
            let hv = self.item_hover.get(i).copied().unwrap_or(0.0);
            if let (Some(s), true) = (tip(lay[i].0), hv > 0.05) {
                let size = self.u(11.5);
                let lw = self.label_w(&s, size);
                let r = lay[i].1;
                let above = panel.y - self.u(8.0) - size * 2.0;
                let y = if above >= 0.0 { above + (1.0 - hv) * self.u(4.0) } else { panel.b() + self.u(8.0) };
                let x = (r.x + r.w / 2.0 - lw / 2.0).clamp(0.0, self.w as f32 - lw);
                self.label(pm, &s, x, y, size, surf.a(0.95 * hv * a), txt.a(hv * a));
            }
        }
    }

    fn paint_picker(&mut self, pm: &mut PixmapMut) {
        let t = ease(self.picker_t);
        if t < 0.01 {
            return;
        }
        let k = self.k;
        let (cx, cy) = self.picker_at;
        let n = self.palette.len();
        let ring = self.u(46.0) * (0.55 + 0.45 * t);
        if let Some(p) = circle(cx, cy, ring + self.u(22.0)) {
            fill(pm, &p, self.theme.surface.a(0.9 * t));
            stroke(pm, &p, self.theme.outline.a(0.5 * t), k);
        }
        for i in 0..n {
            let ang = -PI / 2.0 + i as f32 * 2.0 * PI / n as f32;
            let (x, y) = (cx + ang.cos() * ring, cy + ang.sin() * ring);
            let hot = self.picker_hot == Some(i);
            let r = self.u(if hot { 15.0 } else { 11.5 }) * t;
            if let Some(p) = circle(x, y, r) {
                fill(pm, &p, self.palette[i].a(t));
                if i == self.color || hot {
                    stroke(pm, &p, self.theme.text.a(t), 2.0 * k);
                }
            }
        }
        let c = self.picker_hot.map(|i| self.palette[i]).unwrap_or(self.palette[self.color]);
        if let Some(p) = circle(cx, cy, (self.stroke_w() / 2.0).max(2.0 * k) * t) {
            fill(pm, &p, c.a(t));
        }
    }

    fn paint_hud(&mut self, pm: &mut PixmapMut) {
        let Some(t0) = self.hud else { return };
        let e = t0.elapsed().as_secs_f32();
        let a = if e < 0.5 { 1.0 } else { 1.0 - (e - 0.5) / 0.3 }.clamp(0.0, 1.0);
        let d = match self.tool {
            Tool::Marker => self.u(self.thick * 3.0 + 8.0),
            Tool::Text => self.text_size(),
            Tool::Counter => self.counter_r() * 2.0,
            _ => self.stroke_w(),
        };
        let (x, y) = self.mouse;
        if let Some(p) = circle(x, y, d / 2.0) {
            fill(pm, &p, self.palette[self.color].a(0.5 * a));
            stroke(pm, &p, Rgba(255, 255, 255, 255).a(a), self.k);
        }
        let s = format!("{}", self.thick);
        let (bg, fg) = (self.theme.surface.a(0.92 * a), self.theme.text.a(a));
        self.label(pm, &s, x + d / 2.0 + self.u(8.0), y - self.u(11.0), self.u(11.0), bg, fg);
    }

    fn paint_toast(&mut self, pm: &mut PixmapMut) {
        let Some((s, t0)) = self.toast.clone() else { return };
        let e = t0.elapsed().as_secs_f32();
        let a = if e < 0.15 { ease(e / 0.15) } else if e > 1.3 { 1.0 - (e - 1.3) / 0.3 } else { 1.0 }.clamp(0.0, 1.0);
        let size = self.u(13.0);
        let lw = self.label_w(&s, size);
        let y = self.h as f32 - self.u(64.0) + (1.0 - a) * self.u(10.0);
        let (bg, fg) = (self.theme.surface.a(0.95 * a), self.theme.text.a(a));
        self.label(pm, &s, self.w as f32 / 2.0 - lw / 2.0, y, size, bg, fg);
    }

    // ── editing ──────────────────────────────────────────────────────────

    fn push_shape(&mut self, s: Shape) {
        let _ = self.font(true);
        draw_shape(&mut self.art.as_mut(), &s, self.text.as_mut());
        self.shapes.push(s);
        self.redo.clear();
        self.dim_dirty = true;
    }

    fn rebuild(&mut self) {
        let _ = self.font(true);
        self.art = self.shot.clone();
        for s in &self.shapes {
            draw_shape(&mut self.art.as_mut(), s, self.text.as_mut());
        }
        self.dim_dirty = true;
    }

    fn undo(&mut self) {
        if self.editing.take().is_some() {
            return;
        }
        if let Some(s) = self.shapes.pop() {
            self.redo.push(s);
            self.rebuild();
        }
    }

    fn redo(&mut self) {
        if let Some(s) = self.redo.pop() {
            let _ = self.font(true);
            draw_shape(&mut self.art.as_mut(), &s, self.text.as_mut());
            self.shapes.push(s);
            self.dim_dirty = true;
        }
    }

    fn commit_text(&mut self) {
        if let Some((p, s)) = self.editing.take() {
            if !s.trim().is_empty() {
                let (c, size) = (self.palette[self.color], self.text_size());
                self.push_shape(Shape::Text { p, s, c, size });
            }
        }
    }

    fn set_tool(&mut self, t: Tool) {
        if t != Tool::Text {
            self.commit_text();
        }
        self.tool = t;
        self.update_cursor();
    }

    fn select_all(&mut self) {
        if self.sel.is_none() {
            self.selv = R { x: self.mouse.0, y: self.mouse.1, w: 0.0, h: 0.0 };
        }
        self.sel = Some(self.full());
        self.sel_anim = true;
    }

    fn finish(&mut self, copy: bool, save: bool) {
        self.commit_text();
        if let Some(s) = self.cur.take() {
            self.push_shape(s);
        }
        let Some(s) = self.sel else {
            self.toast("Select an area first");
            return;
        };
        let r = s.clamp(self.w as f32, self.h as f32);
        if r.w < 1.0 || r.h < 1.0 {
            return;
        }
        self.hide();
        output(encode(&self.art, r), copy, save);
        self.exit = true;
    }

    fn edges_at(&self, s: R, p: P) -> u8 {
        let t = self.u(10.0);
        let in_y = p.1 > s.y - t && p.1 < s.b() + t;
        let in_x = p.0 > s.x - t && p.0 < s.r() + t;
        let mut e = 0;
        if in_y && (p.0 - s.x).abs() < t {
            e |= 1;
        } else if in_y && (p.0 - s.r()).abs() < t {
            e |= 2;
        }
        if in_x && (p.1 - s.y).abs() < t {
            e |= 4;
        } else if in_x && (p.1 - s.b()).abs() < t {
            e |= 8;
        }
        e
    }

    fn update_cursor(&mut self) {
        let p = self.mouse;
        let icon = if self.picker.is_some() || self.hot_item.is_some() || self.over_bar(p) {
            CursorIcon::Default
        } else {
            match self.drag {
                Drag::Move { .. } => CursorIcon::Grabbing,
                Drag::Resize { edges, .. } => edge_icon(edges),
                _ => match (self.tool, self.sel) {
                    (Tool::Select, Some(s)) => {
                        let e = self.edges_at(s, p);
                        if e != 0 {
                            edge_icon(e)
                        } else if s.contains(p) {
                            CursorIcon::Move
                        } else {
                            CursorIcon::Crosshair
                        }
                    }
                    (Tool::Text, Some(_)) => CursorIcon::Text,
                    _ => CursorIcon::Crosshair,
                },
            }
        };
        self.set_cursor(icon);
    }

    /// Update the shape being dragged out.
    fn update_cur(&mut self, p: P) {
        let shift = self.mods.shift;
        let Some(cur) = self.cur.as_mut() else { return };
        match cur {
            Shape::Pen { pts, .. } => {
                if pts.last().is_none_or(|l| dist(*l, p) > 1.5) {
                    pts.push(p);
                }
            }
            Shape::Line { a, b, .. } => {
                *b = if shift {
                    let (dx, dy) = (p.0 - a.0, p.1 - a.1);
                    let ang = (dy.atan2(dx) / (PI / 4.0)).round() * (PI / 4.0);
                    let len = (dx * dx + dy * dy).sqrt();
                    (a.0 + ang.cos() * len, a.1 + ang.sin() * len)
                } else {
                    p
                };
            }
            Shape::Rect { a, b, .. } | Shape::Ellipse { a, b, .. } => {
                *b = if shift {
                    let d = (p.0 - a.0).abs().max((p.1 - a.1).abs());
                    (a.0 + d * (p.0 - a.0).signum(), a.1 + d * (p.1 - a.1).signum())
                } else {
                    p
                };
            }
            Shape::Pixel { b, .. } => *b = p,
            _ => {}
        }
    }

    // ── input ────────────────────────────────────────────────────────────

    pub(crate) fn motion(&mut self, p: P) {
        self.mouse = p;
        self.poll_bg();
        if let Some(c) = self.picker {
            let (dx, dy) = (p.0 - c.0, p.1 - c.1);
            self.picker_hot = if (dx * dx + dy * dy).sqrt() > self.u(18.0) {
                let n = self.palette.len() as f32;
                let ang = (dy.atan2(dx) + PI / 2.0).rem_euclid(2.0 * PI);
                Some(((ang / (2.0 * PI / n)).round() as usize) % self.palette.len())
            } else {
                None
            };
            self.redraw();
            return;
        }
        let (sw, sh) = (self.w as f32, self.h as f32);
        match self.drag {
            Drag::Pending { start } => {
                if dist(start, p) > self.u(4.0) {
                    self.drag = Drag::NewSel { start };
                    self.sel = Some(R::pts(start, p));
                    self.sel_anim = false;
                }
            }
            Drag::NewSel { start } => {
                self.sel = Some(R::pts(start, (p.0.clamp(0.0, sw), p.1.clamp(0.0, sh))));
                self.sel_anim = false;
            }
            Drag::Move { grab, orig } => {
                let x = (orig.x + p.0 - grab.0).clamp(0.0, (sw - orig.w).max(0.0));
                let y = (orig.y + p.1 - grab.1).clamp(0.0, (sh - orig.h).max(0.0));
                self.sel = Some(R { x, y, ..orig });
                self.sel_anim = false;
            }
            Drag::Resize { edges, orig } => {
                let (mut x0, mut y0, mut x1, mut y1) = (orig.x, orig.y, orig.r(), orig.b());
                let q = (p.0.clamp(0.0, sw), p.1.clamp(0.0, sh));
                if edges & 1 != 0 { x0 = q.0 }
                if edges & 2 != 0 { x1 = q.0 }
                if edges & 4 != 0 { y0 = q.1 }
                if edges & 8 != 0 { y1 = q.1 }
                self.sel = Some(R::pts((x0, y0), (x1, y1)));
                self.sel_anim = false;
            }
            Drag::Draw => self.update_cur(p),
            Drag::None => {}
        }
        if self.sel.is_none() {
            self.hover = self.windows.iter().find(|r| r.contains(p)).copied();
        }
        self.hot_item = if matches!(self.drag, Drag::None) { self.bar_hit(p) } else { None };
        self.update_cursor();
        self.redraw();
    }

    pub(crate) fn press(&mut self, button: u32, p: P) {
        if button == BTN_RIGHT {
            if matches!(self.drag, Drag::None) {
                self.picker = Some(p);
                self.picker_at = p;
                self.picker_hot = None;
                self.update_cursor();
                self.redraw();
            }
            return;
        }
        if button != BTN_LEFT || self.picker.is_some() {
            return;
        }
        if self.over_bar(p) {
            if let Some(i) = self.bar_hit(p) {
                self.click_item(self.items()[i]);
            }
            self.redraw();
            return;
        }
        let dbl = self.last_click.is_some_and(|t| t.elapsed().as_millis() < 350);
        self.last_click = Some(Instant::now());
        let (c, w) = (self.palette[self.color], self.stroke_w());
        match (self.tool, self.sel) {
            (_, None) => self.drag = Drag::Pending { start: p },
            (Tool::Select, Some(s)) => {
                if dbl && s.contains(p) {
                    self.finish(true, true);
                    return;
                }
                let e = self.edges_at(s, p);
                self.drag = if e != 0 {
                    Drag::Resize { edges: e, orig: s }
                } else if s.contains(p) {
                    Drag::Move { grab: p, orig: s }
                } else {
                    Drag::Pending { start: p }
                };
            }
            (Tool::Text, _) => {
                self.commit_text();
                let off = self.text_size() * 0.6;
                self.editing = Some(((p.0, p.1 - off), String::new()));
            }
            (Tool::Counter, _) => {
                let n = self.shapes.iter().filter(|s| matches!(s, Shape::Counter { .. })).count() as u32 + 1;
                let r = self.counter_r();
                self.push_shape(Shape::Counter { p, n, c, r });
            }
            (t, _) => {
                let fill = self.fill;
                self.cur = Some(match t {
                    Tool::Pen => Shape::Pen { pts: vec![p], c, w },
                    Tool::Marker => Shape::Pen { pts: vec![p], c: c.a(0.42), w: self.u(self.thick * 3.0 + 8.0) },
                    Tool::Line => Shape::Line { a: p, b: p, c, w, arrow: false },
                    Tool::Arrow => Shape::Line { a: p, b: p, c, w, arrow: true },
                    Tool::Rect => Shape::Rect { a: p, b: p, c, w, fill },
                    Tool::Ellipse => Shape::Ellipse { a: p, b: p, c, w, fill },
                    _ => Shape::Pixel { a: p, b: p, block: self.u((self.thick * 2.5).max(5.0)) },
                });
                self.drag = Drag::Draw;
            }
        }
        self.update_cursor();
        self.redraw();
    }

    pub(crate) fn release(&mut self, button: u32, p: P) {
        if button == BTN_RIGHT {
            if self.picker.take().is_some() {
                if let Some(i) = self.picker_hot {
                    self.color = i;
                }
            }
            self.update_cursor();
            self.redraw();
            return;
        }
        if button != BTN_LEFT {
            return;
        }
        match self.drag {
            Drag::Pending { .. } => {
                // a click: snap to the window under the pointer, else the whole output
                let target = self.windows.iter().find(|r| r.contains(p)).copied().unwrap_or(self.full());
                if self.sel.is_none() {
                    self.selv = if self.hv_a > 0.01 { self.hv } else { R { x: p.0, y: p.1, w: 0.0, h: 0.0 } };
                }
                self.sel = Some(target);
                self.sel_anim = true;
                self.hover = None;
            }
            Drag::NewSel { .. } | Drag::Move { .. } | Drag::Resize { .. } => {
                if self.sel.is_some_and(|s| s.w < 2.0 || s.h < 2.0) {
                    self.sel = None;
                }
            }
            Drag::Draw => {
                if let Some(s) = self.cur.take() {
                    if !degenerate(&s) {
                        self.push_shape(s);
                    }
                }
            }
            Drag::None => {}
        }
        self.drag = Drag::None;
        self.hot_item = self.bar_hit(p);
        self.update_cursor();
        self.redraw();
    }

    pub(crate) fn scroll(&mut self, v: f64) {
        if v == 0.0 {
            return;
        }
        self.scroll_acc += v;
        if self.scroll_acc.abs() >= 12.0 {
            let d = if self.scroll_acc > 0.0 { -1.0 } else { 1.0 };
            self.thick = (self.thick + d).clamp(1.0, 40.0);
            self.scroll_acc = 0.0;
            self.hud = Some(Instant::now());
            self.redraw();
        }
    }

    fn click_item(&mut self, it: Item) {
        match it {
            Item::Tool(t) => self.set_tool(t),
            Item::Color(i) => self.color = i,
            Item::Undo => self.undo(),
            Item::Copy => self.finish(true, false),
            Item::Save => self.finish(false, true),
            Item::Close => {
                self.hide();
                self.exit = true;
            }
            Item::Sep => {}
        }
    }

    pub(crate) fn key(&mut self, ev: KeyEvent) {
        let ks = ev.keysym;
        let (ctrl, shift) = (self.mods.ctrl, self.mods.shift);
        if self.editing.is_some() && !ctrl {
            match ks {
                Keysym::Escape => self.editing = None,
                Keysym::Return | Keysym::KP_Enter => self.commit_text(),
                Keysym::BackSpace => {
                    if let Some((_, s)) = &mut self.editing {
                        s.pop();
                    }
                }
                _ => {
                    if let (Some(u), Some((_, s))) = (&ev.utf8, &mut self.editing) {
                        if !u.chars().any(char::is_control) {
                            s.push_str(u);
                        }
                    }
                }
            }
            self.redraw();
            return;
        }
        let ch = ks.key_char().map(|c| c.to_ascii_lowercase());
        if ctrl {
            match ch {
                Some('c') => self.finish(true, false),
                Some('s') => self.finish(false, true),
                Some('z') if shift => self.redo(),
                Some('z') => self.undo(),
                Some('y') => self.redo(),
                Some('a') => self.select_all(),
                _ => {}
            }
            self.redraw();
            return;
        }
        match ks {
            Keysym::Escape => {
                if self.picker.take().is_none() {
                    self.hide();
                    self.exit = true;
                }
            }
            Keysym::Return | Keysym::KP_Enter => self.finish(true, true),
            Keysym::Left | Keysym::Right | Keysym::Up | Keysym::Down => {
                if let Some(mut s) = self.sel {
                    let d = self.u(if shift { 10.0 } else { 1.0 });
                    match ks {
                        Keysym::Left => s.x -= d,
                        Keysym::Right => s.x += d,
                        Keysym::Up => s.y -= d,
                        _ => s.y += d,
                    }
                    s.x = s.x.clamp(0.0, (self.w as f32 - s.w).max(0.0));
                    s.y = s.y.clamp(0.0, (self.h as f32 - s.h).max(0.0));
                    self.sel = Some(s);
                }
            }
            _ => match ch {
                Some(c) => {
                    if let Some(t) = TOOLS.iter().find(|x| x.2.to_ascii_lowercase() == c) {
                        if self.sel.is_some() {
                            self.set_tool(t.0);
                        }
                    } else {
                        match c {
                            'f' => {
                                self.fill = !self.fill;
                                self.toast(if self.fill { "Filled shapes" } else { "Outlined shapes" });
                            }
                            '[' | '-' => {
                                self.thick = (self.thick - 1.0).max(1.0);
                                self.hud = Some(Instant::now());
                            }
                            ']' | '=' | '+' => {
                                self.thick = (self.thick + 1.0).min(40.0);
                                self.hud = Some(Instant::now());
                            }
                            '1'..='9' => {
                                let i = c as usize - '1' as usize;
                                if i < self.palette.len() {
                                    self.color = i;
                                }
                            }
                            _ => {}
                        }
                    }
                }
                None => {}
            },
        }
        self.redraw();
    }
}

fn mix(a: Rgba, b: Rgba, t: f32) -> Rgba {
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Rgba(l(a.0, b.0), l(a.1, b.1), l(a.2, b.2), l(a.3, b.3))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every shape draws something; writes target/shapes.png for a visual check.
    #[test]
    fn shapes_render() {
        let mut pm = Pixmap::new(640, 240).unwrap();
        pm.fill(tiny_skia::Color::from_rgba8(40, 44, 52, 255));
        let mut text = Text::load();
        let red = Rgba::hex("#ff5c6c").unwrap();
        let shapes = vec![
            Shape::Pen { pts: vec![(20.0, 40.0), (40.0, 20.0), (60.0, 50.0), (80.0, 25.0)], c: red, w: 4.0 },
            Shape::Pen { pts: vec![(20.0, 80.0), (100.0, 80.0)], c: Rgba(255, 212, 59, 255).a(0.42), w: 20.0 },
            Shape::Line { a: (120.0, 20.0), b: (200.0, 80.0), c: red, w: 4.0, arrow: true },
            Shape::Line { a: (220.0, 20.0), b: (300.0, 80.0), c: red, w: 3.0, arrow: false },
            Shape::Rect { a: (320.0, 20.0), b: (400.0, 80.0), c: red, w: 4.0, fill: false },
            Shape::Ellipse { a: (420.0, 20.0), b: (500.0, 80.0), c: red, w: 4.0, fill: true },
            Shape::Counter { p: (550.0, 50.0), n: 3, c: red, r: 15.0 },
            Shape::Text { p: (20.0, 120.0), s: "Hello flare".into(), c: Rgba(255, 255, 255, 255), size: 28.0 },
        ];
        for s in &shapes {
            let before = pm.data().to_vec();
            draw_shape(&mut pm.as_mut(), s, text.as_mut());
            assert_ne!(before, pm.data(), "{s:?} drew nothing");
        }
        for y in 160..230 {
            for x in 320..620 {
                let v = ((x / 6 + y / 6) % 2 * 200) as u8;
                pm.pixels_mut()[y * 640 + x] = tiny_skia::ColorU8::from_rgba(v, 255 - v, 128, 255).premultiply();
            }
        }
        let before = pm.data().to_vec();
        draw_shape(&mut pm.as_mut(), &Shape::Pixel { a: (320.0, 160.0), b: (620.0, 230.0), block: 12.0 }, None);
        assert_ne!(before, pm.data());
        let png = encode(&pm, R { x: 0.0, y: 0.0, w: 640.0, h: 240.0 });
        std::fs::write(concat!(env!("CARGO_MANIFEST_DIR"), "/target/shapes.png"), png).unwrap();
    }
}
