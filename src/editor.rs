//! Editor: capture selection, tools, toolbar, context menu, element editing, input.

use crate::gfx::{self, circle, fill, poly, rrect, shadow, stroke, Rgba, Text, FONTS};
use crate::shapes::{caret_pos, dist, LineKind, Shape, TextStyle, P};
use crate::picture::{Incoming, Picture};
use crate::setup;
use crate::upload::{config_path, Uploader};
use crate::App;
use smithay_client_toolkit::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay_client_toolkit::seat::{
    keyboard::{KeyEvent, Keysym},
    pointer::CursorIcon,
};
use std::{
    f32::consts::PI,
    io::Write,
    path::PathBuf,
    process::{Command, Stdio},
    time::{Duration, Instant},
};
use tiny_skia::{Path, PathBuilder, Pixmap, PixmapMut, Rect, Stroke, StrokeDash, Transform};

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
    pub(crate) fn pts(a: P, b: P) -> R {
        R { x: a.0.min(b.0), y: a.1.min(b.1), w: (a.0 - b.0).abs(), h: (a.1 - b.1).abs() }
    }
    pub(crate) fn contains(&self, p: P) -> bool {
        p.0 >= self.x && p.0 < self.x + self.w && p.1 >= self.y && p.1 < self.y + self.h
    }
    pub(crate) fn r(&self) -> f32 {
        self.x + self.w
    }
    pub(crate) fn b(&self) -> f32 {
        self.y + self.h
    }
    pub(crate) fn grow(&self, d: f32) -> R {
        R { x: self.x - d, y: self.y - d, w: self.w + 2.0 * d, h: self.h + 2.0 * d }
    }
    pub(crate) fn union(&self, o: R) -> R {
        R::pts((self.x.min(o.x), self.y.min(o.y)), (self.r().max(o.r()), self.b().max(o.b())))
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

fn dashed(pm: &mut PixmapMut, path: &Path, c: Rgba, w: f32, k: f32) {
    let s = Stroke { width: w, dash: StrokeDash::new(vec![5.0 * k, 4.0 * k], 0.0), ..Default::default() };
    pm.stroke_path(path, &gfx::paint(c), &s, Transform::identity(), None);
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tool {
    Select,
    Pen,
    Marker,
    Line,
    Arrow,
    Ruler,
    Rect,
    Ellipse,
    Highlight,
    Text,
    Callout,
    Counter,
    Pixel,
    Blur,
    Spotlight,
}

const TOOLS: [(Tool, &str, char); 15] = [
    (Tool::Select, "Select & move", 'V'),
    (Tool::Pen, "Pencil", 'P'),
    (Tool::Marker, "Marker", 'M'),
    (Tool::Line, "Line", 'L'),
    (Tool::Arrow, "Arrow", 'A'),
    (Tool::Ruler, "Measure", 'U'),
    (Tool::Rect, "Rectangle", 'R'),
    (Tool::Ellipse, "Ellipse", 'E'),
    (Tool::Highlight, "Highlight box", 'H'),
    (Tool::Text, "Text", 'T'),
    (Tool::Callout, "Callout", 'C'),
    (Tool::Counter, "Counter", 'N'),
    (Tool::Pixel, "Pixelate", 'B'),
    (Tool::Blur, "Blur", 'G'),
    (Tool::Spotlight, "Spotlight", 'S'),
];

#[derive(Clone, Copy, PartialEq, Debug)]
enum Item {
    Tool(Tool),
    Image,
    Font,
    Color(usize),
    Undo,
    Copy,
    Save,
    Upload,
    Close,
    Sep,
}

#[derive(Clone, Copy, Debug)]
pub enum Drag {
    None,
    Pending { start: P },
    NewSel { start: P },
    Move { grab: P, orig: R },
    Resize { edges: u8, orig: R },
    Draw,
    /// moving the selected shape (lifted out of the baked image once it moves)
    Shape { grab: P, moved: bool },
    Handle { id: usize, moved: bool },
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Act {
    EditText,
    Font,
    Style,
    Image,
    Fill,
    Heads,
    Duplicate,
    Front,
    Back,
    Delete,
    Undo,
    Redo,
    SelectAll,
    Clear,
    CopySave,
    Copy,
    Save,
    Upload,
    Close,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Row {
    Colors,
    Sizes,
    Sep,
    Font(u8),
    Act(Act),
}

/// Right-click menu.
pub struct Menu {
    pos: P,
    press: P,
    rows: Vec<Row>,
}

const SIZES: [f32; 4] = [2.0, 4.0, 8.0, 14.0];

/// Text being typed: a Text shape plus caret; `index` is set when editing an existing one.
pub struct Edit {
    shape: Shape,
    caret: usize,
    index: Option<usize>,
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
    /// ~/.config/flare/colors.json, else Vesper's live palette, else built-in defaults.
    pub fn load() -> Theme {
        let home = std::env::var("HOME").unwrap_or_default();
        let config = std::env::var("XDG_CONFIG_HOME").unwrap_or(format!("{home}/.config"));
        let v: serde_json::Value = [format!("{config}/flare/colors.json"), format!("{home}/.local/state/vesper/colors.json")]
            .iter()
            .find_map(|p| std::fs::read_to_string(p).ok())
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

/// Save to ~/Pictures/Screenshots.
fn save_png(png: &[u8]) -> Option<PathBuf> {
    let dir = PathBuf::from(std::env::var("HOME").unwrap_or_default()).join("Pictures/Screenshots");
    let _ = std::fs::create_dir_all(&dir);
    let stamp = chrono::Local::now().format("Screenshot from %Y-%m-%d %H-%M-%S").to_string();
    // two shots in the same second must not overwrite each other
    let mut p = dir.join(format!("{stamp}.png"));
    for n in 2.. {
        if !p.exists() {
            break;
        }
        p = dir.join(format!("{stamp} ({n}).png"));
    }
    match std::fs::write(&p, png) {
        Ok(()) => Some(p),
        Err(e) => {
            eprintln!("flare: save failed: {e}");
            None
        }
    }
}

/// Put data on the clipboard via wl-copy.
fn copy_data(mime: &str, data: &[u8]) -> bool {
    let Ok(mut c) = Command::new("wl-copy").args(["-t", mime]).stdin(Stdio::piped()).spawn() else { return false };
    let sent = c.stdin.take().is_some_and(|mut si| si.write_all(data).is_ok());
    c.wait().is_ok_and(|s| s.success()) && sent
}

/// Upload, copy the link and notify. A failed upload saves the image instead, so it isn't lost.
fn share(png: &[u8], host: &Uploader) {
    let notify = |args: &[&str]| Command::new("notify-send").args(["-a", "flare"]).args(args).output().ok();
    // the id lets the result replace this notification
    let id = notify(&["-p", "Uploading screenshot…"])
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let name = chrono::Local::now().format("screenshot-%Y-%m-%d-%H-%M-%S.png").to_string();
    let (title, body) = match host.upload(png, &name) {
        Ok(url) => {
            println!("{url}");
            let copied = copy_data("text/plain", url.as_bytes());
            (if copied { "Uploaded, link copied" } else { "Uploaded, but copying the link failed" }, url)
        }
        Err(e) => {
            eprintln!("flare: upload failed: {e}");
            let e = if e.starts_with("HTTP 401") { format!("{e}\nRun \"flare setup\" to connect again") } else { e };
            (if save_png(png).is_some() { "Upload failed, screenshot saved instead" } else { "Upload failed" }, e)
        }
    };
    let mut args = vec!["-t", "6000"];
    if let Some(id) = &id {
        args.extend(["-r", id]);
    }
    args.extend(["--", title, &body]);
    notify(&args);
}

/// Save to ~/Pictures/Screenshots and/or copy via wl-copy, then notify.
pub fn output(png: Vec<u8>, copy: bool, save: bool) {
    let path = if save { save_png(&png) } else { None };
    let copied = copy && copy_data("image/png", &png);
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
        Item::Image => "Insert image   I".into(),
        Item::Font => "Font   Ctrl+F".into(),
        Item::Undo => "Undo   Ctrl+Z".into(),
        Item::Copy => "Copy   Ctrl+C".into(),
        Item::Save => "Save   Ctrl+S".into(),
        Item::Upload => "Upload & copy link   Ctrl+U".into(),
        Item::Close => "Close   Esc".into(),
        _ => return None,
    })
}

/// The font after (or before) `f` in the list, wrapping around.
fn cycle_font(f: u8, back: bool) -> u8 {
    let n = FONTS.len() as u8;
    (f + if back { n - 1 } else { 1 }) % n
}

fn clipboard_text() -> Option<String> {
    let out = Command::new("wl-paste").args(["-n", "-t", "text"]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8(out.stdout).ok().map(|s| s.replace('\r', ""))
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
    let rr = |x: f32, y: f32, w: f32, h: f32, r: f32| rrect(cx + x * s, cy + y * s, w * s, h * s, r * s);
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
        Item::Tool(Tool::Marker) => {
            if let Some(p) = poly(cx, cy, s, &[(-6.0, 3.5), (6.0, -3.5)], false) {
                stroke(pm, &p, c.a(0.55), 6.0 * s);
            }
        }
        Item::Tool(Tool::Line) => st(pm, &[(-6.0, 6.0), (6.0, -6.0)], false),
        Item::Tool(Tool::Arrow) => {
            st(pm, &[(-6.0, 6.0), (5.0, -5.0)], false);
            st(pm, &[(-1.0, -5.0), (5.0, -5.0), (5.0, 1.0)], false);
        }
        Item::Tool(Tool::Ruler) => {
            if let Some(p) = rr(-8.0, -3.5, 16.0, 7.0, 1.5) {
                stroke(pm, &p, c, lw * 0.85);
            }
            for x in [-4.0, 0.0, 4.0] {
                st(pm, &[(x, -3.5), (x, if x == 0.0 { 0.5 } else { -0.8 })], false);
            }
        }
        Item::Tool(Tool::Rect) => {
            if let Some(p) = rr(-7.0, -5.0, 14.0, 10.0, 1.5) {
                if filled { fill(pm, &p, c) } else { stroke(pm, &p, c, lw) }
            }
        }
        Item::Tool(Tool::Ellipse) => {
            if let Some(p) = Rect::from_xywh(cx - 7.0 * s, cy - 5.5 * s, 14.0 * s, 11.0 * s).and_then(PathBuilder::from_oval) {
                if filled { fill(pm, &p, c) } else { stroke(pm, &p, c, lw) }
            }
        }
        Item::Tool(Tool::Highlight) => {
            if let Some(p) = rr(-8.0, -5.0, 16.0, 10.0, 2.0) {
                fill(pm, &p, c.a(0.4));
            }
            st(pm, &[(-4.5, 0.0), (4.5, 0.0)], false);
        }
        Item::Tool(Tool::Text) => {
            st(pm, &[(-6.0, -6.0), (6.0, -6.0)], false);
            st(pm, &[(0.0, -6.0), (0.0, 7.0)], false);
        }
        Item::Tool(Tool::Callout) => {
            if let Some(p) = rr(-7.5, -7.0, 15.0, 10.5, 3.0) {
                stroke(pm, &p, c, lw);
            }
            st(pm, &[(-3.5, 3.5), (-5.5, 7.5), (0.5, 3.5)], false);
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
                    if let Some(p) = rr(-6.0 + i as f32 * 4.2, -6.0 + j as f32 * 4.2, 3.6, 3.6, 0.8) {
                        fill(pm, &p, c.a(a));
                    }
                }
            }
        }
        Item::Tool(Tool::Blur) => {
            for (r, a) in [(7.5, 0.25), (5.0, 0.5), (2.5, 1.0)] {
                if let Some(p) = circle(cx, cy, r * s) {
                    fill(pm, &p, c.a(a));
                }
            }
        }
        Item::Tool(Tool::Spotlight) => {
            if let Some(p) = rr(-8.0, -6.0, 16.0, 12.0, 2.0) {
                fill(pm, &p, c.a(0.3));
            }
            if let Some(p) = rr(-3.5, -2.5, 7.0, 5.0, 1.2) {
                fill(pm, &p, c);
            }
        }
        Item::Image => {
            if let Some(p) = rr(-8.0, -6.5, 16.0, 13.0, 2.5) {
                stroke(pm, &p, c, lw);
            }
            if let Some(p) = circle(cx - 3.6 * s, cy - 2.4 * s, 1.5 * s) {
                fill(pm, &p, c);
            }
            st(pm, &[(-6.5, 5.0), (-2.6, 1.0), (-0.4, 3.0), (3.2, -1.4), (7.2, 3.0)], false);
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
                if let Some(p) = rr(x, y, 9.0, 10.5, 2.0) {
                    stroke(pm, &p, c, lw);
                }
            }
        }
        Item::Save => {
            st(pm, &[(0.0, -7.0), (0.0, 3.0)], false);
            st(pm, &[(-4.0, -1.0), (0.0, 3.0), (4.0, -1.0)], false);
            st(pm, &[(-7.0, 3.0), (-7.0, 7.0), (7.0, 7.0), (7.0, 3.0)], false);
        }
        Item::Upload => {
            let mut pb = PathBuilder::new();
            pb.move_to(cx - 3.5 * s, cy + 5.0 * s);
            pb.line_to(cx - 4.5 * s, cy + 5.0 * s);
            pb.cubic_to(cx - 9.5 * s, cy + 5.0 * s, cx - 9.5 * s, cy - 2.0 * s, cx - 5.0 * s, cy - 2.0 * s);
            pb.cubic_to(cx - 4.5 * s, cy - 8.5 * s, cx + 4.5 * s, cy - 8.5 * s, cx + 5.0 * s, cy - 2.0 * s);
            pb.cubic_to(cx + 9.5 * s, cy - 2.0 * s, cx + 9.5 * s, cy + 5.0 * s, cx + 4.5 * s, cy + 5.0 * s);
            pb.line_to(cx + 3.5 * s, cy + 5.0 * s);
            if let Some(p) = pb.finish() {
                stroke(pm, &p, c, lw);
            }
            st(pm, &[(0.0, 8.0), (0.0, 0.0)], false);
            st(pm, &[(-2.8, 2.6), (0.0, -0.2), (2.8, 2.6)], false);
        }
        Item::Close => {
            st(pm, &[(-5.0, -5.0), (5.0, 5.0)], false);
            st(pm, &[(5.0, -5.0), (-5.0, 5.0)], false);
        }
        // drawn by paint_bar: the font button shows the font itself
        Item::Font | Item::Color(_) | Item::Sep => {}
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
        self.u(14.0 + self.thick * 2.5)
    }
    fn counter_r(&self) -> f32 {
        self.u(9.0 + self.thick * 1.5)
    }
    fn toast(&mut self, s: &str) {
        self.toast = Some((s.into(), Instant::now()));
    }
    /// Pick up results of the startup threads (font, windows).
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
    fn items(&self) -> Vec<Item> {
        let mut v: Vec<Item> = TOOLS.iter().map(|t| Item::Tool(t.0)).collect();
        v.extend([Item::Image, Item::Font, Item::Sep]);
        v.extend((0..self.palette.len()).map(Item::Color));
        v.push(Item::Sep);
        v.extend([Item::Undo, Item::Copy, Item::Save, Item::Upload, Item::Close]);
        v
    }
    fn bar_layout(&self, o: P) -> (R, Vec<(Item, R)>) {
        let (pad, bh) = (self.u(6.0), self.u(36.0));
        let mut x = o.0 + pad;
        let mut v = vec![];
        let items = self.items();
        let units = |it: &Item| match it {
            Item::Color(_) => 27.0,
            Item::Sep => 13.0,
            _ => 36.0,
        };
        // squeeze the buttons together where the bar would not fit the screen
        let total = self.u(items.iter().map(units).sum());
        let squeeze = ((self.w as f32 - 2.0 * (pad + self.u(12.0))) / total).clamp(0.4, 1.0);
        for it in items {
            let w = self.u(units(&it)) * squeeze;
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

        let bar_on = self.sel.is_some() && matches!(self.drag, Drag::None | Drag::Draw | Drag::Shape { .. } | Drag::Handle { .. });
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

        if self.menu.is_some() {
            anim |= approach(&mut self.menu_t, 1.0, 22.0, dt, 0.01);
        } else {
            self.menu_t = 0.0;
        }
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

        // the shape being moved is not baked into `art`; draw it live
        if let Some(i) = self.lifted.filter(|_| self.editing.is_none()) {
            if let Some(s) = self.shapes.get(i) {
                s.draw(pm, self.text.as_mut());
            }
        }
        if let Some(s) = &self.cur {
            s.draw(pm, self.text.as_mut());
        }
        self.paint_editing(pm);
        if self.tool == Tool::Counter && matches!(self.drag, Drag::None) && self.hot_item.is_none() && self.menu.is_none() {
            let n = self.next_counter();
            let ghost = Shape::Counter { p: self.mouse, n, c: self.palette[self.color].a(0.55), r: self.counter_r() };
            ghost.draw(pm, self.text.as_mut());
        }

        self.paint_selection(pm);
        self.paint_shape_chrome(pm);
        if self.bar_t > 0.01 {
            self.paint_bar(pm);
        }
        self.paint_menu(pm);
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

    fn paint_editing(&mut self, pm: &mut PixmapMut) {
        let (k, acc, caret_on) = (self.k, self.theme.accent, self.caret_on);
        let (Some(e), Some(t)) = (&self.editing, self.text.as_mut()) else { return };
        e.shape.draw(pm, Some(&mut *t));
        let Shape::Text { p, s, size, font, c, style, .. } = &e.shape else { return };
        let b = e.shape.bounds(Some(&mut *t)).grow(4.0 * k);
        if let Some(path) = rrect(b.x, b.y, b.w, b.h, 6.0 * k) {
            dashed(pm, &path, acc.a(0.8), 1.3 * k, k);
        }
        if caret_on {
            let (x, y) = caret_pos(t, s, e.caret, *p, *font, *size);
            let cc = if *style == TextStyle::Label { c.contrast() } else { *c };
            if let Some(path) = poly(0.0, 0.0, 1.0, &[(x + k, y), (x + k, y + size * 1.2)], false) {
                stroke(pm, &path, cc, (size * 0.08).max(1.5 * k));
            }
        }
    }

    fn paint_shape_chrome(&mut self, pm: &mut PixmapMut) {
        let (k, acc) = (self.k, self.theme.accent);
        if let Some(i) = self.hover_shape.filter(|h| Some(*h) != self.selected) {
            if let Some(s) = self.shapes.get(i) {
                let b = s.bounds(self.text.as_mut()).grow(4.0 * k);
                if let Some(p) = rrect(b.x, b.y, b.w, b.h, 6.0 * k) {
                    stroke(pm, &p, acc.a(0.5), 1.2 * k);
                }
            }
        }
        let Some(s) = self.selected.and_then(|i| self.shapes.get(i)) else { return };
        let b = s.bounds(self.text.as_mut()).grow(5.0 * k);
        if let Some(p) = rrect(b.x, b.y, b.w, b.h, 6.0 * k) {
            dashed(pm, &p, acc, 1.4 * k, k);
        }
        for h in s.handles() {
            if let Some(p) = circle(h.0, h.1, 5.0 * k) {
                fill(pm, &p, Rgba(255, 255, 255, 255));
                stroke(pm, &p, acc, 1.8 * k);
            }
        }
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
        let (bw, bh) = (lay[0].1.w, self.u(36.0));
        let font = self.current_font();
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
                    let s = 0.95 * k * (bw / self.u(30.0)).min(1.0);
                    if let (Item::Font, Some(t)) = (it, self.text.as_mut()) {
                        let size = 16.0 * s;
                        let w = t.width_in(font, "Aa", size);
                        t.draw_in(font, pm, "Aa", cx - w / 2.0, cy + size * 0.35, size, c);
                    }
                    icon(pm, *it, cx, cy, s, c, filled);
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

    // ── context menu ─────────────────────────────────────────────────────

    fn menu_layout(&self, pos: P) -> (R, Vec<(Row, R)>) {
        let Some(m) = &self.menu else { return (R::default(), vec![]) };
        let (pad, w) = (self.u(6.0), self.u(244.0));
        let mut y = pos.1 + pad;
        let mut v = vec![];
        for row in &m.rows {
            let h = self.u(match row {
                Row::Colors => 38.0,
                Row::Sizes => 34.0,
                Row::Sep => 9.0,
                // the whole list has to fit on short screens
                Row::Font(_) => ((self.h as f32 / self.k - 28.0) / FONTS.len() as f32).min(28.0),
                Row::Act(_) => 30.0,
            });
            v.push((*row, R { x: pos.0 + pad, y, w: w - 2.0 * pad, h }));
            y += h;
        }
        (R { x: pos.0, y: pos.1, w, h: y - pos.1 + pad }, v)
    }

    /// (row, slot) under p; slot picks the swatch or size in those rows.
    fn menu_hit(&self, p: P) -> Option<(usize, usize)> {
        let m = self.menu.as_ref()?;
        let (_, rows) = self.menu_layout(m.pos);
        let (i, (row, r)) = rows.iter().enumerate().find(|(_, (_, r))| r.contains(p))?;
        let slots = match row {
            Row::Colors => self.palette.len(),
            Row::Sizes => SIZES.len(),
            Row::Act(_) | Row::Font(_) => 1,
            Row::Sep => return None,
        };
        Some((i, (((p.0 - r.x) / (r.w / slots as f32)) as usize).min(slots - 1)))
    }

    fn open_menu(&mut self, p: P) {
        self.commit_text();
        if self.menu.take().is_some() {
            self.update_cursor();
            return;
        }
        if let Some(i) = self.hit_shape(p) {
            self.selected = Some(i);
        }
        let mut rows = vec![Row::Colors, Row::Sizes, Row::Sep];
        if let Some(s) = self.selected.and_then(|i| self.shapes.get(i)) {
            if matches!(s, Shape::Text { .. }) {
                rows.extend([Act::EditText, Act::Font, Act::Style].map(Row::Act));
            }
            if s.fillable() {
                rows.push(Row::Act(Act::Fill));
            }
            if matches!(s, Shape::Line { kind: LineKind::Arrow | LineKind::Double, .. }) {
                rows.push(Row::Act(Act::Heads));
            }
            rows.extend([Act::Duplicate, Act::Front, Act::Back, Act::Delete].map(Row::Act));
            rows.push(Row::Sep);
        } else if matches!(self.tool, Tool::Text | Tool::Callout) {
            rows.push(Row::Act(Act::Font));
        }
        rows.extend([Act::Image, Act::Undo, Act::Redo, Act::SelectAll, Act::Clear].map(Row::Act));
        rows.push(Row::Sep);
        rows.extend([Act::CopySave, Act::Copy, Act::Save, Act::Upload, Act::Close].map(Row::Act));
        self.menu = Some(Menu { pos: p, press: p, rows });
        let (panel, _) = self.menu_layout(p);
        let m = self.u(8.0);
        let (sw, sh) = (self.w as f32, self.h as f32);
        let x = if p.0 + panel.w > sw - m { p.0 - panel.w } else { p.0 };
        let y = if p.1 + panel.h > sh - m { p.1 - panel.h } else { p.1 };
        if let Some(menu) = &mut self.menu {
            menu.pos = (x.clamp(m, (sw - panel.w - m).max(m)), y.clamp(m, (sh - panel.h - m).max(m)));
        }
        self.menu_hot = self.menu_hit(p);
        self.update_cursor();
    }

    /// The font list, each name in its own face. Text being typed stays open.
    fn open_font_menu(&mut self, at: P) {
        let rows = (0..FONTS.len() as u8).map(Row::Font).collect();
        self.menu = Some(Menu { pos: at, press: self.mouse, rows });
        self.menu_t = 0.0;
        let (panel, _) = self.menu_layout(at);
        let m = self.u(8.0);
        let (sw, sh) = (self.w as f32, self.h as f32);
        if let Some(menu) = &mut self.menu {
            menu.pos = (at.0.clamp(m, (sw - panel.w - m).max(m)), at.1.clamp(m, (sh - panel.h - m).max(m)));
        }
        self.menu_hot = self.menu_hit(self.mouse);
        self.update_cursor();
    }

    /// Open the font list next to its toolbar button, above the bar when there is no room below.
    fn open_font_menu_at_bar(&mut self) {
        let (panel, lay) = self.bar_layout(self.bar_pos);
        let x = lay.iter().find(|(it, _)| *it == Item::Font).map_or(panel.x, |(_, r)| r.x);
        let (h, gap) = (self.u(28.0 * FONTS.len() as f32 + 12.0), self.u(8.0));
        let below = panel.b() + gap;
        self.open_font_menu((x, if below + h > self.h as f32 { panel.y - gap - h } else { below }));
    }

    /// Font of the text being typed or selected, else the one new text gets.
    fn current_font(&self) -> u8 {
        let selected = self.selected.and_then(|i| self.shapes.get(i));
        match self.editing.as_ref().map(|e| &e.shape).or(selected) {
            Some(Shape::Text { font, .. }) => *font,
            _ => self.text_font,
        }
    }

    fn set_font(&mut self, f: u8) {
        let old = self.current_font();
        self.text_font = f;
        if let Some(Edit { shape: Shape::Text { font, .. }, .. }) = &mut self.editing {
            *font = f;
        } else if old != f && matches!(self.selected.and_then(|i| self.shapes.get(i)), Some(Shape::Text { .. })) {
            self.mutate(|s| {
                if let Shape::Text { font, .. } = s {
                    *font = f;
                }
            });
        }
    }

    fn menu_activate(&mut self, (ri, slot): (usize, usize)) {
        let Some(row) = self.menu.as_ref().and_then(|m| m.rows.get(ri).copied()) else { return };
        match row {
            Row::Colors => self.set_color(slot),
            Row::Sizes => self.set_size(SIZES[slot]),
            Row::Font(f) => {
                self.menu = None;
                self.set_font(f);
            }
            Row::Act(a) => {
                self.menu = None;
                self.act(a);
            }
            Row::Sep => {}
        }
        self.update_cursor();
    }

    fn act_label(&self, a: Act) -> (String, &'static str) {
        let target = self.selected.and_then(|i| self.shapes.get(i));
        let (label, key): (&str, &str) = match a {
            Act::EditText => ("Edit text", "Dbl-click"),
            Act::Font => return (format!("Font: {}", FONTS[self.current_font() as usize].0), "Ctrl+F"),
            Act::Image => ("Insert image…", "I"),
            Act::Style => {
                let name = match target {
                    Some(Shape::Text { style, .. }) => style.next().name(),
                    _ => "",
                };
                return (format!("Style → {name}"), "Tab");
            }
            Act::Fill => match target {
                Some(Shape::Rect { fill: true, .. } | Shape::Ellipse { fill: true, .. }) => ("Outline only", "F"),
                _ => ("Fill shape", "F"),
            },
            Act::Heads => match target {
                Some(Shape::Line { kind: LineKind::Double, .. }) => ("One arrowhead", ""),
                _ => ("Two arrowheads", ""),
            },
            Act::Duplicate => ("Duplicate", "Ctrl+D"),
            Act::Front => ("Bring to front", "PgUp"),
            Act::Back => ("Send to back", "PgDn"),
            Act::Delete => ("Delete", "Del"),
            Act::Undo => ("Undo", "Ctrl+Z"),
            Act::Redo => ("Redo", "Ctrl+Y"),
            Act::SelectAll => ("Select whole screen", "Ctrl+A"),
            Act::Clear => ("Clear all drawings", ""),
            Act::CopySave => ("Copy & save", "Space"),
            Act::Copy => ("Copy", "Ctrl+C"),
            Act::Save => ("Save", "Ctrl+S"),
            Act::Upload => ("Upload & copy link", "Ctrl+U"),
            Act::Close => ("Close", "Esc"),
        };
        (label.into(), key)
    }

    fn paint_menu(&mut self, pm: &mut PixmapMut) {
        let Some(pos) = self.menu.as_ref().map(|m| m.pos) else { return };
        let a = ease(self.menu_t);
        let k = self.k;
        let (panel, rows) = self.menu_layout((pos.0, pos.1 - (1.0 - a) * 6.0 * k));
        let th = &self.theme;
        let (surf, txt, acc, hi, outl) = (th.surface, th.text, th.accent, th.highest, th.outline);
        let rad = self.u(14.0);
        shadow(pm, panel.x, panel.y, panel.w, panel.h, rad, k, a);
        if let Some(p) = rrect(panel.x, panel.y, panel.w, panel.h, rad) {
            fill(pm, &p, surf.a(0.97 * a));
            stroke(pm, &p, outl.a(0.5 * a), k);
        }
        let target = self.selected.and_then(|i| self.shapes.get(i));
        let active_color = target.and_then(|s| s.color()).and_then(|c| self.palette.iter().position(|p| *p == c)).unwrap_or(self.color);
        let labels: Vec<Option<(String, &str)>> =
            rows.iter().map(|(row, _)| if let Row::Act(x) = row { Some(self.act_label(*x)) } else { None }).collect();
        let hot = self.menu_hot;
        let (cur_color, thick) = (self.palette[self.color], self.thick);
        let danger = self.palette[0];
        let font = self.current_font();
        for (i, (row, r)) in rows.iter().enumerate() {
            match row {
                Row::Colors => {
                    let slot = r.w / self.palette.len() as f32;
                    for (ci, col) in self.palette.iter().enumerate() {
                        let cx = r.x + slot * (ci as f32 + 0.5);
                        let rr = 9.0 * k * if hot == Some((i, ci)) { 1.22 } else { 1.0 };
                        if let Some(p) = circle(cx, r.y + r.h / 2.0, rr) {
                            fill(pm, &p, col.a(a));
                            stroke(pm, &p, Rgba(255, 255, 255, 255).a(0.18 * a), k);
                        }
                        if ci == active_color {
                            if let Some(p) = circle(cx, r.y + r.h / 2.0, rr + 3.5 * k) {
                                stroke(pm, &p, txt.a(a), 1.6 * k);
                            }
                        }
                    }
                }
                Row::Sizes => {
                    let slot = r.w / SIZES.len() as f32;
                    for (si, sz) in SIZES.iter().enumerate() {
                        let (cx, cy) = (r.x + slot * (si as f32 + 0.5), r.y + r.h / 2.0);
                        if hot == Some((i, si)) || *sz == thick {
                            let c = if *sz == thick { acc.a(0.25 * a) } else { hi.a(a) };
                            if let Some(p) = rrect(cx - slot / 2.0 + 3.0 * k, r.y + 2.0 * k, slot - 6.0 * k, r.h - 4.0 * k, 8.0 * k) {
                                fill(pm, &p, c);
                            }
                        }
                        if let Some(p) = circle(cx, cy, (sz * k / 2.0).clamp(2.0 * k, 9.0 * k)) {
                            fill(pm, &p, cur_color.a(a));
                        }
                    }
                }
                Row::Sep => {
                    let y = r.y + r.h / 2.0;
                    if let Some(p) = poly(0.0, 0.0, 1.0, &[(r.x + 6.0 * k, y), (r.r() - 6.0 * k, y)], false) {
                        stroke(pm, &p, outl.a(0.55 * a), k);
                    }
                }
                Row::Font(f) => {
                    let on = *f == font;
                    if on || hot == Some((i, 0)) {
                        if let Some(p) = rrect(r.x, r.y + k, r.w, r.h - 2.0 * k, 8.0 * k) {
                            fill(pm, &p, if on { acc.a(0.25 * a) } else { hi.a(a) });
                        }
                    }
                    if let Some(t) = self.text.as_mut() {
                        let size = r.h * 0.54;
                        t.draw_in(*f, pm, FONTS[*f as usize].0, r.x + 10.0 * k, r.y + r.h / 2.0 + size * 0.35, size, txt.a(a));
                    }
                }
                Row::Act(act) => {
                    if hot == Some((i, 0)) {
                        if let Some(p) = rrect(r.x, r.y + k, r.w, r.h - 2.0 * k, 8.0 * k) {
                            fill(pm, &p, hi.a(a));
                        }
                    }
                    let Some((label, key)) = &labels[i] else { continue };
                    let size = 12.5 * k;
                    let base = r.y + r.h / 2.0 + size * 0.364;
                    let col = if *act == Act::Delete { danger } else { txt };
                    if let Some(t) = self.text.as_mut() {
                        t.draw(pm, label, r.x + 10.0 * k, base, size, col.a(a));
                        if !key.is_empty() {
                            let ks = 11.0 * k;
                            let kw = t.width(key, ks);
                            t.draw(pm, key, r.r() - 10.0 * k - kw, base, ks, txt.a(0.5 * a));
                        }
                    }
                }
            }
        }
    }

    fn act(&mut self, a: Act) {
        let k = self.k;
        match a {
            Act::EditText => {
                if let Some(i) = self.selected {
                    self.edit_existing(i);
                }
            }
            Act::Font => self.open_font_menu(self.mouse),
            Act::Image => self.pick_image(),
            Act::Style => {
                let mut picked = None;
                self.mutate(|s| {
                    if let Shape::Text { style, .. } = s {
                        *style = style.next();
                        picked = Some(*style);
                    }
                });
                if let Some(st) = picked {
                    self.text_style = st;
                }
            }
            Act::Fill => self.toggle_fill(),
            Act::Heads => {
                self.mutate(|s| {
                    if let Shape::Line { kind, .. } = s {
                        *kind = if *kind == LineKind::Double { LineKind::Arrow } else { LineKind::Double };
                    }
                });
            }
            Act::Duplicate => self.duplicate(),
            Act::Front | Act::Back => self.restack(a == Act::Front),
            Act::Delete => self.delete_selected(),
            Act::Undo => self.undo(),
            Act::Redo => self.redo(),
            Act::SelectAll => self.select_all(),
            Act::Clear => {
                if !self.shapes.is_empty() {
                    self.snapshot();
                    self.shapes.clear();
                    self.selected = None;
                    self.rebuild();
                    self.toast("Cleared");
                }
            }
            Act::CopySave => {
                if self.sel.is_none() {
                    self.sel = Some(self.full());
                }
                self.finish(true, true);
            }
            Act::Copy => self.finish(true, false),
            Act::Save => self.finish(false, true),
            Act::Upload => self.upload(),
            Act::Close => {
                self.hide();
                self.exit = true;
            }
        }
        let _ = k;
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

    fn paint_hud(&mut self, pm: &mut PixmapMut) {
        let Some(t0) = self.hud else { return };
        let e = t0.elapsed().as_secs_f32();
        let a = if e < 0.5 { 1.0 } else { 1.0 - (e - 0.5) / 0.3 }.clamp(0.0, 1.0);
        let d = match self.tool {
            Tool::Marker => self.u(self.thick * 3.0 + 8.0),
            Tool::Text | Tool::Callout => self.text_size(),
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

    // ── shapes & history ─────────────────────────────────────────────────

    fn snapshot(&mut self) {
        self.history.push(self.shapes.clone());
        if self.history.len() > 200 {
            self.history.remove(0);
        }
        self.future.clear();
    }

    fn push_shape(&mut self, s: Shape) {
        self.snapshot();
        let _ = self.font(true);
        s.draw(&mut self.art.as_mut(), self.text.as_mut());
        self.shapes.push(s);
        self.dim_dirty = true;
    }

    /// Re-bake every shape except the lifted one into `art`.
    fn rebuild(&mut self) {
        let _ = self.font(true);
        self.art = self.shot.clone();
        let mut pm = self.art.as_mut();
        for (i, s) in self.shapes.iter().enumerate() {
            if Some(i) != self.lifted {
                s.draw(&mut pm, self.text.as_mut());
            }
        }
        self.dim_dirty = true;
    }

    /// Change the selected shape (undoable). False when nothing is selected.
    fn mutate(&mut self, f: impl FnOnce(&mut Shape)) -> bool {
        let Some(i) = self.selected.filter(|&i| i < self.shapes.len()) else { return false };
        self.snapshot();
        f(&mut self.shapes[i]);
        self.rebuild();
        true
    }

    fn hit_shape(&mut self, p: P) -> Option<usize> {
        let tol = self.u(5.0);
        let (shapes, text) = (&self.shapes, &mut self.text);
        (0..shapes.len()).rev().find(|&i| shapes[i].hit(p, tol, text.as_mut()))
    }

    fn handle_at(&self, p: P) -> Option<usize> {
        let s = self.shapes.get(self.selected?)?;
        s.handles().iter().position(|h| dist(*h, p) < self.u(9.0))
    }

    fn next_counter(&self) -> u32 {
        self.shapes.iter().filter_map(|s| if let Shape::Counter { n, .. } = s { Some(*n) } else { None }).max().unwrap_or(0) + 1
    }

    fn undo(&mut self) {
        if self.editing.is_some() {
            self.cancel_edit();
            return;
        }
        if let Some(prev) = self.history.pop() {
            let now = std::mem::replace(&mut self.shapes, prev);
            self.future.push(now);
            self.selected = None;
            self.lifted = None;
            self.rebuild();
        }
    }

    fn redo(&mut self) {
        if let Some(next) = self.future.pop() {
            let now = std::mem::replace(&mut self.shapes, next);
            self.history.push(now);
            self.selected = None;
            self.lifted = None;
            self.rebuild();
        }
    }

    fn set_color(&mut self, i: usize) {
        let Some(&c) = self.palette.get(i) else { return };
        self.color = i;
        if let Some(e) = &mut self.editing {
            e.shape.set_color(c);
        } else if self.selected.and_then(|i| self.shapes.get(i)).and_then(|s| s.color()).is_some_and(|old| old != c) {
            self.mutate(|s| s.set_color(c));
        }
    }

    fn set_size(&mut self, th: f32) {
        self.thick = th;
        let k = self.k;
        if let Some(e) = &mut self.editing {
            e.shape.set_thickness(th, k);
        } else if !self.mutate(|s| s.set_thickness(th, k)) {
            self.hud = Some(Instant::now());
        }
    }

    fn toggle_fill(&mut self) {
        if self.selected.and_then(|i| self.shapes.get(i)).is_some_and(|s| s.fillable()) {
            self.mutate(|s| s.toggle_fill());
        } else {
            self.fill = !self.fill;
            self.toast(if self.fill { "New shapes: filled" } else { "New shapes: outlined" });
        }
    }

    fn duplicate(&mut self) {
        let Some(mut s) = self.selected.and_then(|i| self.shapes.get(i)).cloned() else { return };
        let d = self.u(14.0);
        s.translate(d, d);
        self.push_shape(s);
        self.selected = Some(self.shapes.len() - 1);
    }

    fn restack(&mut self, front: bool) {
        let Some(i) = self.selected.filter(|&i| i < self.shapes.len()) else { return };
        self.snapshot();
        let s = self.shapes.remove(i);
        if front {
            self.shapes.push(s);
            self.selected = Some(self.shapes.len() - 1);
        } else {
            self.shapes.insert(0, s);
            self.selected = Some(0);
        }
        self.rebuild();
    }

    fn delete_selected(&mut self) {
        let Some(i) = self.selected.take().filter(|&i| i < self.shapes.len()) else { return };
        self.snapshot();
        self.shapes.remove(i);
        self.hover_shape = None;
        self.rebuild();
    }

    // ── attached images ──────────────────────────────────────────────────

    /// Choose image files. The overlay covers everything, so it steps aside for the dialog.
    fn pick_image(&mut self) {
        if self.fetching {
            return;
        }
        self.commit_text();
        self.menu = None;
        self.fetch(Incoming::from_dialog);
        self.hide();
    }

    fn paste_image(&mut self) {
        if !self.fetching {
            self.fetch(Incoming::from_clipboard);
        }
    }

    /// Run `get` off the UI thread; `receive` takes the result.
    fn fetch(&mut self, get: fn() -> Incoming) {
        self.fetching = true;
        let tx = self.incoming.clone();
        std::thread::spawn(move || tx.send(get()));
    }

    pub(crate) fn receive(&mut self, got: Incoming) {
        self.fetching = false;
        if self.exit {
            return;
        }
        if self.surf.is_none() {
            self.open_surface();
        }
        if !got.pictures.is_empty() {
            if !matches!(self.drag, Drag::None) {
                self.release(BTN_LEFT, self.mouse);
            }
            self.set_tool(Tool::Select);
            self.commit_text();
            self.menu = None;
        }
        for img in got.pictures {
            self.place_image(img);
        }
        if let Some(e) = got.error {
            self.toast(&e);
        }
        self.redraw();
    }

    /// Centre a picture in the capture area, shrunk to fit but never enlarged.
    fn place_image(&mut self, img: Picture) {
        if self.sel.is_none() {
            self.select_all();
        }
        let area = self.sel.unwrap_or(self.full());
        let (w, h) = img.size();
        let s = (area.w * 0.6 / w).min(area.h * 0.6 / h).min(1.0);
        let (w, h) = (w * s, h * s);
        let earlier = self.shapes.iter().filter(|s| matches!(s, Shape::Image { .. })).count();
        let step = self.u(18.0) * (earlier % 6) as f32;
        let a = (area.x + (area.w - w) / 2.0 + step, area.y + (area.h - h) / 2.0 + step);
        self.push_shape(Shape::Image { a, b: (a.0 + w, a.1 + h), img });
        self.selected = Some(self.shapes.len() - 1);
    }

    // ── text editing ─────────────────────────────────────────────────────

    fn start_caret_timer(&mut self) {
        self.caret_on = true;
        if self.caret_timer {
            return;
        }
        self.caret_timer = true;
        let blink = Duration::from_millis(530);
        let _ = self.loop_handle.insert_source(Timer::from_duration(blink), move |_, _, app| {
            if app.editing.is_some() {
                app.caret_on = !app.caret_on;
                app.redraw();
            }
            TimeoutAction::ToDuration(blink)
        });
    }

    fn new_edit(&mut self, shape: Shape) {
        self.commit_text();
        self.editing = Some(Edit { shape, caret: 0, index: None });
        self.selected = None;
        self.start_caret_timer();
    }

    fn edit_existing(&mut self, i: usize) {
        self.commit_text();
        let caret = match self.shapes.get(i) {
            Some(Shape::Text { s, .. }) => s.chars().count(),
            _ => return,
        };
        self.editing = Some(Edit { shape: self.shapes[i].clone(), caret, index: Some(i) });
        self.lifted = Some(i);
        self.selected = None;
        self.rebuild();
        self.start_caret_timer();
    }

    fn commit_text(&mut self) {
        let Some(e) = self.editing.take() else { return };
        let empty = e.shape.degenerate();
        match e.index.filter(|&i| i < self.shapes.len()) {
            Some(i) => {
                self.lifted = None;
                if empty || self.shapes[i] != e.shape {
                    self.snapshot();
                    if empty {
                        self.shapes.remove(i);
                    } else {
                        self.shapes[i] = e.shape;
                    }
                }
                self.rebuild();
            }
            None if !empty => self.push_shape(e.shape),
            None => {}
        }
    }

    fn cancel_edit(&mut self) {
        if self.editing.take().is_some() && self.lifted.take().is_some() {
            self.rebuild();
        }
    }

    /// Keys while typing. Returns false when the key should fall through to shortcuts.
    fn edit_key(&mut self, ev: &KeyEvent) -> bool {
        let Some(mut e) = self.editing.take() else { return false };
        let (ctrl, shift) = (self.mods.ctrl, self.mods.shift);
        enum After {
            Keep,
            Commit,
            Cancel,
            Pass,
        }
        let mut after = After::Keep;
        if let Shape::Text { s, style, font, .. } = &mut e.shape {
            let byte = |s: &str, ci: usize| s.char_indices().nth(ci).map_or(s.len(), |(b, _)| b);
            let chars: Vec<char> = s.chars().collect();
            let n = chars.len();
            match ev.keysym {
                Keysym::Escape => after = After::Cancel,
                Keysym::Return | Keysym::KP_Enter if shift => {
                    let at = byte(s, e.caret);
                    s.insert(at, '\n');
                    e.caret += 1;
                }
                Keysym::Return | Keysym::KP_Enter => after = After::Commit,
                Keysym::Tab | Keysym::ISO_Left_Tab => {
                    *style = style.next();
                    self.text_style = *style;
                }
                Keysym::BackSpace if e.caret > 0 => {
                    let mut from = e.caret - 1;
                    if ctrl {
                        while from > 0 && chars[from - 1].is_whitespace() {
                            from -= 1;
                        }
                        while from > 0 && !chars[from - 1].is_whitespace() {
                            from -= 1;
                        }
                    }
                    let (a, b) = (byte(s, from), byte(s, e.caret));
                    s.replace_range(a..b, "");
                    e.caret = from;
                }
                Keysym::Delete if e.caret < n => {
                    let (a, b) = (byte(s, e.caret), byte(s, e.caret + 1));
                    s.replace_range(a..b, "");
                }
                Keysym::Left => e.caret = e.caret.saturating_sub(1),
                Keysym::Right => e.caret = (e.caret + 1).min(n),
                Keysym::Home => {
                    while e.caret > 0 && chars[e.caret - 1] != '\n' {
                        e.caret -= 1;
                    }
                }
                Keysym::End => {
                    while e.caret < n && chars[e.caret] != '\n' {
                        e.caret += 1;
                    }
                }
                Keysym::Up | Keysym::Down | Keysym::BackSpace | Keysym::Delete => {}
                _ if ctrl => match ev.keysym.key_char().map(|c| c.to_ascii_lowercase()) {
                    Some('v') => {
                        if let Some(clip) = clipboard_text() {
                            let at = byte(s, e.caret);
                            s.insert_str(at, &clip);
                            e.caret += clip.chars().count();
                        } else {
                            after = After::Pass; // maybe an image
                        }
                    }
                    Some('f') => {
                        *font = cycle_font(*font, shift);
                        self.text_font = *font;
                        self.toast(FONTS[*font as usize].0);
                    }
                    _ => after = After::Pass,
                },
                _ => {
                    if let Some(u) = ev.utf8.as_deref().filter(|u| !u.chars().any(char::is_control)) {
                        let at = byte(s, e.caret);
                        s.insert_str(at, u);
                        e.caret += u.chars().count();
                    }
                }
            }
        }
        self.caret_on = true;
        self.editing = Some(e);
        match after {
            After::Keep => true,
            After::Commit => {
                self.commit_text();
                true
            }
            After::Cancel => {
                self.cancel_edit();
                true
            }
            After::Pass => {
                self.commit_text();
                false
            }
        }
    }

    // ── tools & capture area ─────────────────────────────────────────────

    fn set_tool(&mut self, t: Tool) {
        if t != Tool::Text {
            self.commit_text();
        }
        if t != Tool::Select {
            self.selected = None;
            self.hover_shape = None;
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
        if let Some(png) = self.take_png() {
            output(png, copy, save);
            self.exit = true;
        }
    }

    fn upload(&mut self) {
        let path = config_path();
        let host = match path.exists().then(|| Uploader::load_from(&path)).transpose() {
            Ok(host) => host,
            Err(e) => return self.toast(&e),
        };
        let Some(png) = self.take_png() else { return };
        // the first upload starts with connecting a host
        match host.map_or_else(|| setup::run(true), Ok) {
            Ok(host) => share(&png, &host),
            Err(e) => {
                eprintln!("flare: {e}");
                let title = if save_png(&png).is_some() { "Not uploaded, screenshot saved instead" } else { "Not uploaded" };
                let _ = Command::new("notify-send").args(["-a", "flare", "-t", "6000", "--", title, &e]).status();
            }
        }
        self.exit = true;
    }

    /// Close the overlay and encode the capture area; None (and still open) without one.
    fn take_png(&mut self) -> Option<Vec<u8>> {
        self.commit_text();
        if let Some(s) = self.cur.take() {
            self.push_shape(s);
        }
        if self.lifted.take().is_some() {
            self.rebuild();
        }
        let Some(s) = self.sel else {
            self.toast("Select an area first");
            return None;
        };
        let r = s.clamp(self.w as f32, self.h as f32);
        if r.w < 1.0 || r.h < 1.0 {
            return None;
        }
        self.hide();
        Some(encode(&self.art, r))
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
        let icon = if self.menu.is_some() || self.hot_item.is_some() || self.over_bar(p) {
            CursorIcon::Default
        } else {
            match self.drag {
                Drag::Move { .. } | Drag::Shape { moved: true, .. } | Drag::Handle { .. } => CursorIcon::Grabbing,
                Drag::Resize { edges, .. } => edge_icon(edges),
                _ => match (self.tool, self.sel) {
                    (Tool::Select, Some(s)) => {
                        let e = self.edges_at(s, p);
                        if self.handle_at(p).is_some() {
                            CursorIcon::Grab
                        } else if self.hover_shape.is_some() {
                            CursorIcon::Move
                        } else if e != 0 {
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
            Shape::Rect { a, b, .. } | Shape::Ellipse { a, b, .. } | Shape::Highlight { a, b, .. } => {
                *b = if shift {
                    let d = (p.0 - a.0).abs().max((p.1 - a.1).abs());
                    (a.0 + d * (p.0 - a.0).signum(), a.1 + d * (p.1 - a.1).signum())
                } else {
                    p
                };
            }
            Shape::Pixel { b, .. } | Shape::Blur { b, .. } | Shape::Spotlight { b, .. } => *b = p,
            // callout: the tail stays where the drag began, the box follows the pointer
            Shape::Text { p: bp, .. } => *bp = p,
            Shape::Counter { .. } | Shape::Image { .. } => {}
        }
    }

    // ── input ────────────────────────────────────────────────────────────

    pub(crate) fn motion(&mut self, p: P) {
        self.mouse = p;
        self.poll_bg();
        if self.menu.is_some() {
            self.menu_hot = self.menu_hit(p);
            self.update_cursor();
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
                if edges & 1 != 0 {
                    x0 = q.0
                }
                if edges & 2 != 0 {
                    x1 = q.0
                }
                if edges & 4 != 0 {
                    y0 = q.1
                }
                if edges & 8 != 0 {
                    y1 = q.1
                }
                self.sel = Some(R::pts((x0, y0), (x1, y1)));
                self.sel_anim = false;
            }
            Drag::Draw => self.update_cur(p),
            Drag::Shape { grab, moved } => self.drag_shape(p, |s, orig| {
                *s = orig.clone();
                s.translate(p.0 - grab.0, p.1 - grab.1);
            }, (grab, moved)),
            Drag::Handle { id, moved } => {
                let grab = self.selected.and_then(|i| self.shapes.get(i)).and_then(|s| s.handles().get(id).copied()).unwrap_or(p);
                self.drag_shape(p, |s, orig| s.drag_handle(orig, id, p), (grab, moved));
            }
            Drag::None => {}
        }
        if self.sel.is_none() {
            self.hover = self.windows.iter().find(|r| r.contains(p)).copied();
        }
        let hovering = self.tool == Tool::Select && matches!(self.drag, Drag::None) && self.sel.is_some();
        self.hover_shape = if hovering && !self.over_bar(p) { self.hit_shape(p) } else { None };
        self.hot_item = if matches!(self.drag, Drag::None) { self.bar_hit(p) } else { None };
        self.update_cursor();
        self.redraw();
    }

    /// Shared by moving and handle-dragging: lift the shape on the first real move, then
    /// rebuild it from the original each motion.
    fn drag_shape(&mut self, p: P, apply: impl FnOnce(&mut Shape, &Shape), (grab, moved): (P, bool)) {
        let (Some(i), Some(orig)) = (self.selected.filter(|&i| i < self.shapes.len()), self.drag_orig.clone()) else { return };
        if !moved {
            if dist(grab, p) < self.u(3.0) {
                return;
            }
            self.snapshot();
            self.lifted = Some(i);
            self.rebuild();
            self.drag = match self.drag {
                Drag::Shape { grab, .. } => Drag::Shape { grab, moved: true },
                Drag::Handle { id, .. } => Drag::Handle { id, moved: true },
                d => d,
            };
        }
        apply(&mut self.shapes[i], &orig);
    }

    pub(crate) fn press(&mut self, button: u32, p: P) {
        if button == BTN_RIGHT {
            if matches!(self.drag, Drag::None) {
                self.open_menu(p);
                self.redraw();
            }
            return;
        }
        if button != BTN_LEFT {
            return;
        }
        if let Some(m) = &self.menu {
            let (panel, _) = self.menu_layout(m.pos);
            if panel.contains(p) {
                if let Some(hit) = self.menu_hit(p) {
                    self.menu_activate(hit);
                }
            } else {
                self.menu = None;
                self.update_cursor();
            }
            self.redraw();
            return;
        }
        if self.over_bar(p) {
            if let Some(i) = self.bar_hit(p) {
                self.click_item(self.items()[i]);
            }
            self.redraw();
            return;
        }
        if let Some(e) = &self.editing {
            // clicks inside the text being typed keep editing; outside finish it
            if e.shape.bounds(self.text.as_mut()).grow(self.u(6.0)).contains(p) {
                return;
            }
            self.commit_text();
            self.redraw();
            return;
        }
        let dbl = self.last_click.is_some_and(|t| t.elapsed().as_millis() < 350);
        self.last_click = Some(Instant::now());
        let (c, w) = (self.palette[self.color], self.stroke_w());
        match (self.tool, self.sel) {
            (_, None) => self.drag = Drag::Pending { start: p },
            (Tool::Select, Some(s)) => {
                if let Some(id) = self.handle_at(p) {
                    self.drag_orig = self.selected.and_then(|i| self.shapes.get(i)).cloned();
                    self.drag = Drag::Handle { id, moved: false };
                } else if let Some(i) = self.hit_shape(p) {
                    if dbl && self.selected == Some(i) && matches!(self.shapes[i], Shape::Text { .. }) {
                        self.edit_existing(i);
                    } else {
                        self.selected = Some(i);
                        self.drag_orig = Some(self.shapes[i].clone());
                        self.drag = Drag::Shape { grab: p, moved: false };
                    }
                } else {
                    self.selected = None;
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
            }
            (Tool::Text, _) => {
                let existing = self.hit_shape(p).filter(|&i| matches!(self.shapes[i], Shape::Text { .. }));
                match existing {
                    Some(i) => self.edit_existing(i),
                    None => {
                        let size = self.text_size();
                        let (style, font) = (self.text_style, self.text_font);
                        self.new_edit(Shape::Text { p: (p.0, p.1 - size * 0.6), s: String::new(), c, size, font, style, tail: None });
                    }
                }
            }
            (Tool::Counter, _) => {
                let (n, r) = (self.next_counter(), self.counter_r());
                self.push_shape(Shape::Counter { p, n, c, r });
            }
            (t, _) => {
                let fill = self.fill;
                let size = self.text_size();
                self.cur = Some(match t {
                    Tool::Pen => Shape::Pen { pts: vec![p], c, w, marker: false },
                    Tool::Marker => Shape::Pen { pts: vec![p], c, w: self.u(self.thick * 3.0 + 8.0), marker: true },
                    Tool::Line => Shape::Line { a: p, b: p, c, w, kind: LineKind::Line, bend: 0.0 },
                    Tool::Arrow => Shape::Line { a: p, b: p, c, w, kind: LineKind::Arrow, bend: 0.0 },
                    Tool::Ruler => Shape::Line { a: p, b: p, c, w, kind: LineKind::Ruler, bend: 0.0 },
                    Tool::Rect => Shape::Rect { a: p, b: p, c, w, fill },
                    Tool::Ellipse => Shape::Ellipse { a: p, b: p, c, w, fill },
                    Tool::Highlight => Shape::Highlight { a: p, b: p, c },
                    Tool::Callout => Shape::Text { p, s: String::new(), c, size, font: self.text_font, style: TextStyle::Label, tail: Some(p) },
                    Tool::Blur => Shape::Blur { a: p, b: p, radius: self.u((self.thick * 1.5).max(3.0)) },
                    Tool::Spotlight => Shape::Spotlight { a: p, b: p },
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
            // press-drag-release on an entry picks it, like a marking menu
            if let Some(press) = self.menu.as_ref().map(|m| m.press) {
                if dist(press, p) > self.u(8.0) {
                    if let Some(hit) = self.menu_hit(p) {
                        self.menu_activate(hit);
                    }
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
                if let Some(mut s) = self.cur.take() {
                    if let Shape::Text { p: bp, tail: Some(tail), .. } = &mut s {
                        // callout: a plain click puts the box up and to the right of the tip
                        if dist(*bp, *tail) < self.u(12.0) {
                            *bp = (tail.0 + self.u(36.0), tail.1 - self.u(56.0));
                        }
                        self.new_edit(s);
                    } else if !s.degenerate() {
                        self.push_shape(s);
                    }
                }
            }
            Drag::Shape { moved, .. } | Drag::Handle { moved, .. } => {
                if moved {
                    self.lifted = None;
                    self.rebuild();
                }
                self.drag_orig = None;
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
        if self.scroll_acc.abs() < 12.0 {
            return;
        }
        let step = if self.scroll_acc > 0.0 { -1.0 } else { 1.0 };
        self.scroll_acc = 0.0;
        let k = self.k;
        if let Some(e) = &mut self.editing {
            e.shape.resize_by(step, k);
        } else if !self.mutate(|s| s.resize_by(step, k)) {
            self.thick = (self.thick + step).clamp(1.0, 40.0);
            self.hud = Some(Instant::now());
        }
        self.redraw();
    }

    fn click_item(&mut self, it: Item) {
        match it {
            Item::Tool(t) => self.set_tool(t),
            Item::Image => self.pick_image(),
            Item::Font => self.open_font_menu_at_bar(),
            Item::Color(i) => self.set_color(i),
            Item::Undo => self.undo(),
            Item::Copy => self.finish(true, false),
            Item::Save => self.finish(false, true),
            Item::Upload => self.upload(),
            Item::Close => {
                self.hide();
                self.exit = true;
            }
            Item::Sep => {}
        }
    }

    /// A held key: fine for typing and nudging, but must not attach images again and again.
    pub(crate) fn key_repeat(&mut self, ev: KeyEvent) {
        if self.editing.is_some() || !matches!(ev.keysym, Keysym::i | Keysym::I | Keysym::v | Keysym::V) {
            self.key(ev);
        }
    }

    pub(crate) fn key(&mut self, ev: KeyEvent) {
        if self.surf.is_none() {
            return; // the file dialog is open
        }
        if self.menu.is_some() && ev.keysym == Keysym::Escape {
            self.menu = None;
            self.update_cursor();
            self.redraw();
            return;
        }
        if self.editing.is_some() && self.edit_key(&ev) {
            self.redraw();
            return;
        }
        let ks = ev.keysym;
        let (ctrl, shift) = (self.mods.ctrl, self.mods.shift);
        let ch = ks.key_char().map(|c| c.to_ascii_lowercase());
        if ctrl {
            match ch {
                Some('c') => self.finish(true, false),
                Some('s') => self.finish(false, true),
                Some('u') => self.upload(),
                Some('z') if shift => self.redo(),
                Some('z') => self.undo(),
                Some('y') => self.redo(),
                Some('a') => self.select_all(),
                Some('d') => self.duplicate(),
                Some('v') => self.paste_image(),
                Some('f') => {
                    let font = cycle_font(self.current_font(), shift);
                    self.set_font(font);
                    self.toast(FONTS[font as usize].0);
                }
                _ => {}
            }
            self.redraw();
            return;
        }
        match ks {
            Keysym::Escape => {
                if self.selected.take().is_none() {
                    self.hide();
                    self.exit = true;
                }
            }
            Keysym::Delete | Keysym::BackSpace => self.delete_selected(),
            Keysym::Prior => self.restack(true),
            Keysym::Next => self.restack(false),
            Keysym::Return | Keysym::KP_Enter => self.finish(true, true),
            Keysym::space => {
                if self.sel.is_none() {
                    self.sel = Some(self.full());
                }
                self.finish(true, true);
            }
            Keysym::Left | Keysym::Right | Keysym::Up | Keysym::Down => {
                let d = self.u(if shift { 10.0 } else { 1.0 });
                let (dx, dy) = match ks {
                    Keysym::Left => (-d, 0.0),
                    Keysym::Right => (d, 0.0),
                    Keysym::Up => (0.0, -d),
                    _ => (0.0, d),
                };
                if !self.mutate(|s| s.translate(dx, dy)) {
                    if let Some(mut s) = self.sel {
                        s.x = (s.x + dx).clamp(0.0, (self.w as f32 - s.w).max(0.0));
                        s.y = (s.y + dy).clamp(0.0, (self.h as f32 - s.h).max(0.0));
                        self.sel = Some(s);
                    }
                }
            }
            _ => {
                if let Some(c) = ch {
                    if let Some(t) = TOOLS.iter().find(|x| x.2.to_ascii_lowercase() == c) {
                        if self.sel.is_some() {
                            self.set_tool(t.0);
                        }
                    } else {
                        let k = self.k;
                        match c {
                            'f' => self.toggle_fill(),
                            'i' => self.pick_image(),
                            '[' | '-' => {
                                if !self.mutate(|s| s.resize_by(-1.0, k)) {
                                    self.thick = (self.thick - 1.0).max(1.0);
                                    self.hud = Some(Instant::now());
                                }
                            }
                            ']' | '=' | '+' => {
                                if !self.mutate(|s| s.resize_by(1.0, k)) {
                                    self.thick = (self.thick + 1.0).min(40.0);
                                    self.hud = Some(Instant::now());
                                }
                            }
                            '1'..='9' => self.set_color(c as usize - '1' as usize),
                            _ => {}
                        }
                    }
                }
            }
        }
        self.update_cursor();
        self.redraw();
    }
}

fn mix(a: Rgba, b: Rgba, t: f32) -> Rgba {
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Rgba(l(a.0, b.0), l(a.1, b.1), l(a.2, b.2), l(a.3, b.3))
}
