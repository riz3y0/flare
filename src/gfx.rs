//! Drawing helpers. Canvas bytes are BGRA (wl_shm XRGB8888, little-endian) while
//! tiny-skia believes they are RGBA, so every colour swaps R and B on the way in.

use ab_glyph::{Font, FontVec, PxScale, ScaleFont};
use std::collections::HashMap;
use tiny_skia::{
    Color, FillRule, LineCap, LineJoin, Paint, Path, PathBuilder, PixmapMut, Stroke, Transform,
};

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Rgba(pub u8, pub u8, pub u8, pub u8);

impl Rgba {
    pub fn hex(s: &str) -> Option<Rgba> {
        let s = s.trim().trim_start_matches('#');
        if s.len() != 6 {
            return None;
        }
        let v = u32::from_str_radix(s, 16).ok()?;
        Some(Rgba((v >> 16) as u8, (v >> 8) as u8, v as u8, 255))
    }
    pub fn a(self, a: f32) -> Rgba {
        Rgba(self.0, self.1, self.2, (self.3 as f32 * a.clamp(0.0, 1.0)).round() as u8)
    }
    pub fn sk(self) -> Color {
        Color::from_rgba8(self.2, self.1, self.0, self.3)
    }
    pub fn lum(self) -> f32 {
        (0.2126 * self.0 as f32 + 0.7152 * self.1 as f32 + 0.0722 * self.2 as f32) / 255.0
    }
    /// black or white, whichever reads on top of self
    pub fn contrast(self) -> Rgba {
        if self.lum() > 0.6 { Rgba(20, 20, 24, 255) } else { Rgba(255, 255, 255, 255) }
    }
}

pub fn paint(c: Rgba) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color(c.sk());
    p.anti_alias = true;
    p
}

pub fn fill(pm: &mut PixmapMut, path: &Path, c: Rgba) {
    pm.fill_path(path, &paint(c), FillRule::Winding, Transform::identity(), None);
}

pub fn stroke(pm: &mut PixmapMut, path: &Path, c: Rgba, w: f32) {
    let s = Stroke { width: w, line_cap: LineCap::Round, line_join: LineJoin::Round, ..Default::default() };
    pm.stroke_path(path, &paint(c), &s, Transform::identity(), None);
}

pub fn rrect(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<Path> {
    let r = r.min(w / 2.0).min(h / 2.0).max(0.0);
    let k = 0.5523 * r;
    let mut pb = PathBuilder::new();
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    pb.cubic_to(x + w - r + k, y, x + w, y + r - k, x + w, y + r);
    pb.line_to(x + w, y + h - r);
    pb.cubic_to(x + w, y + h - r + k, x + w - r + k, y + h, x + w - r, y + h);
    pb.line_to(x + r, y + h);
    pb.cubic_to(x + r - k, y + h, x, y + h - r + k, x, y + h - r);
    pb.line_to(x, y + r);
    pb.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
    pb.close();
    pb.finish()
}

pub fn circle(x: f32, y: f32, r: f32) -> Option<Path> {
    PathBuilder::from_circle(x, y, r.max(0.1))
}

/// Polyline helper for icons: points in a 20-unit grid around (cx, cy), scaled by s.
pub fn poly(cx: f32, cy: f32, s: f32, pts: &[(f32, f32)], close: bool) -> Option<Path> {
    let mut pb = PathBuilder::new();
    for (i, &(x, y)) in pts.iter().enumerate() {
        if i == 0 { pb.move_to(cx + x * s, cy + y * s) } else { pb.line_to(cx + x * s, cy + y * s) }
    }
    if close {
        pb.close();
    }
    pb.finish()
}

/// Soft drop shadow made of stacked translucent rounded rects.
pub fn shadow(pm: &mut PixmapMut, x: f32, y: f32, w: f32, h: f32, r: f32, k: f32, a: f32) {
    for i in 1..=5 {
        let d = i as f32 * 2.0 * k;
        if let Some(p) = rrect(x - d / 2.0, y - d / 2.0 + 3.0 * k, w + d, h + d, r + d / 2.0) {
            fill(pm, &p, Rgba(0, 0, 0, 255).a(0.07 * a));
        }
    }
}

/// dst = src darkened by `a` (0 = untouched, 1 = black). Alpha stays opaque.
pub fn darken(src: &[u8], dst: &mut [u8], a: f32) {
    let f = ((1.0 - a.clamp(0.0, 1.0)) * 256.0) as u32;
    if f >= 256 {
        dst.copy_from_slice(src);
        return;
    }
    for (d, s) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
        d[0] = ((s[0] as u32 * f) >> 8) as u8;
        d[1] = ((s[1] as u32 * f) >> 8) as u8;
        d[2] = ((s[2] as u32 * f) >> 8) as u8;
        d[3] = 255;
    }
}

/// Replace each block in [x0,x1)x[y0,y1) with its average colour, in place.
pub fn pixelate(data: &mut [u8], w: usize, h: usize, r: (i32, i32, i32, i32), block: usize) {
    let (x0, y0) = (r.0.clamp(0, w as i32) as usize, r.1.clamp(0, h as i32) as usize);
    let (x1, y1) = (r.2.clamp(0, w as i32) as usize, r.3.clamp(0, h as i32) as usize);
    let b = block.max(2);
    let mut by = y0;
    while by < y1 {
        let ey = (by + b).min(y1);
        let mut bx = x0;
        while bx < x1 {
            let ex = (bx + b).min(x1);
            let mut sum = [0u32; 3];
            for y in by..ey {
                for x in bx..ex {
                    let i = (y * w + x) * 4;
                    sum[0] += data[i] as u32;
                    sum[1] += data[i + 1] as u32;
                    sum[2] += data[i + 2] as u32;
                }
            }
            let n = ((ey - by) * (ex - bx)) as u32;
            let avg = [(sum[0] / n) as u8, (sum[1] / n) as u8, (sum[2] / n) as u8, 255];
            for y in by..ey {
                for x in bx..ex {
                    let i = (y * w + x) * 4;
                    data[i..i + 4].copy_from_slice(&avg);
                }
            }
            bx = ex;
        }
        by = ey;
    }
}

struct Glyph {
    w: usize,
    h: usize,
    left: i32,
    top: i32,
    adv: f32,
    cov: Vec<u8>,
}

pub struct Text {
    font: FontVec,
    cache: HashMap<(char, u32, u8), Glyph>,
}

impl Text {
    /// Inter SemiBold if present, else common fallbacks. Called off the main thread.
    pub fn load() -> Option<Text> {
        let mut candidates: Vec<(String, u32)> = [
            ("/usr/share/fonts/inter/Inter.ttc", 12),
            ("/usr/share/fonts/noto/NotoSans-SemiBold.ttf", 0),
            ("/usr/share/fonts/noto/NotoSans-Bold.ttf", 0),
            ("/usr/share/fonts/TTF/DejaVuSans-Bold.ttf", 0),
            ("/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf", 0),
        ]
        .iter()
        .map(|(p, i)| (p.to_string(), *i))
        .collect();
        // any other distro: ask fontconfig
        if let Ok(out) = std::process::Command::new("fc-match").args(["-f", "%{file}\n%{index}", "sans:semibold"]).output() {
            let s = String::from_utf8_lossy(&out.stdout);
            let mut lines = s.lines();
            if let (Some(f), idx) = (lines.next(), lines.next().and_then(|i| i.parse().ok()).unwrap_or(0)) {
                candidates.push((f.to_string(), idx));
            }
        }
        for (path, idx) in candidates {
            if let Ok(bytes) = std::fs::read(&path) {
                if let Ok(font) = FontVec::try_from_vec_and_index(bytes, idx) {
                    return Some(Text { font, cache: HashMap::new() });
                }
            }
        }
        None
    }

    /// Glyph rasterised at a quarter-pixel horizontal offset (subpixel positioning).
    fn glyph(&mut self, c: char, size: f32, frac: u8) -> &Glyph {
        let key = (c, (size * 4.0) as u32, frac);
        let font = &self.font;
        self.cache.entry(key).or_insert_with(|| {
            let scaled = font.as_scaled(PxScale::from(size));
            let id = font.glyph_id(c);
            let adv = scaled.h_advance(id);
            let g = id.with_scale_and_position(size, ab_glyph::point(frac as f32 / 4.0, 0.0));
            match font.outline_glyph(g) {
                Some(og) => {
                    let b = og.px_bounds();
                    let (w, h) = (b.width() as usize, b.height() as usize);
                    let mut cov = vec![0u8; w * h];
                    og.draw(|x, y, v| {
                        let i = y as usize * w + x as usize;
                        if i < cov.len() {
                            // slight gamma lift: thin strokes stay solid on busy backgrounds
                            cov[i] = (v.clamp(0.0, 1.0).powf(0.8) * 255.0) as u8;
                        }
                    });
                    Glyph { w, h, left: b.min.x as i32, top: b.min.y as i32, adv, cov }
                }
                None => Glyph { w: 0, h: 0, left: 0, top: 0, adv, cov: vec![] },
            }
        })
    }

    fn kern(&self, prev: Option<char>, c: char, size: f32) -> f32 {
        match prev {
            Some(p) => self.font.as_scaled(PxScale::from(size)).kern(self.font.glyph_id(p), self.font.glyph_id(c)),
            None => 0.0,
        }
    }

    pub fn ascent(&self, size: f32) -> f32 {
        self.font.as_scaled(PxScale::from(size)).ascent()
    }

    pub fn width(&mut self, s: &str, size: f32) -> f32 {
        let mut prev = None;
        let mut w = 0.0;
        for c in s.chars() {
            w += self.kern(prev, c, size) + self.glyph(c, size, 0).adv;
            prev = Some(c);
        }
        w
    }

    /// Draw `s` with its baseline at y.
    pub fn draw(&mut self, pm: &mut PixmapMut, s: &str, x: f32, y: f32, size: f32, c: Rgba) {
        let (pw, ph) = (pm.width() as i32, pm.height() as i32);
        let data = pm.data_mut();
        let src = [c.2 as u32, c.1 as u32, c.0 as u32];
        let mut pen = x;
        let mut prev = None;
        for ch in s.chars() {
            pen += self.kern(prev, ch, size);
            prev = Some(ch);
            let base = pen.floor();
            let mut frac = ((pen - base) * 4.0).round() as u8;
            let mut base = base as i32;
            if frac == 4 {
                frac = 0;
                base += 1;
            }
            let g = self.glyph(ch, size, frac);
            let gx = base + g.left;
            let gy = y.round() as i32 + g.top;
            for row in 0..g.h as i32 {
                let py = gy + row;
                if py < 0 || py >= ph {
                    continue;
                }
                for col in 0..g.w as i32 {
                    let px = gx + col;
                    if px < 0 || px >= pw {
                        continue;
                    }
                    let a = g.cov[(row * g.w as i32 + col) as usize] as u32 * c.3 as u32 / 255;
                    if a == 0 {
                        continue;
                    }
                    let i = ((py * pw + px) * 4) as usize;
                    for k in 0..3 {
                        data[i + k] = ((src[k] * a + data[i + k] as u32 * (255 - a)) / 255) as u8;
                    }
                    data[i + 3] = (a + data[i + 3] as u32 * (255 - a) / 255) as u8;
                }
            }
            pen += g.adv;
        }
    }
}

/// Approximate gaussian blur of [x0,x1)x[y0,y1) in place: three box-blur passes each way.
pub fn blur(data: &mut [u8], w: usize, h: usize, r: (i32, i32, i32, i32), radius: usize) {
    let (x0, y0) = (r.0.clamp(0, w as i32) as usize, r.1.clamp(0, h as i32) as usize);
    let (x1, y1) = (r.2.clamp(0, w as i32) as usize, r.3.clamp(0, h as i32) as usize);
    let (rw, rh) = (x1.saturating_sub(x0), y1.saturating_sub(y0));
    let rad = radius.max(1);
    if rw < 2 || rh < 2 {
        return;
    }
    let mut a = vec![0u8; rw * rh * 4];
    for y in 0..rh {
        let s = ((y0 + y) * w + x0) * 4;
        a[y * rw * 4..(y + 1) * rw * 4].copy_from_slice(&data[s..s + rw * 4]);
    }
    let mut b = a.clone();
    // one box pass along a line of n pixels; `at(i)` is the byte offset of pixel i
    let pass = |src: &[u8], dst: &mut [u8], n: usize, at: &dyn Fn(usize) -> usize| {
        let win = (2 * rad + 1) as u32;
        for ch in 0..3 {
            let px = |i: isize| src[at(i.clamp(0, n as isize - 1) as usize) + ch] as u32;
            let mut sum: u32 = (-(rad as isize)..=rad as isize).map(px).sum();
            for i in 0..n {
                dst[at(i) + ch] = (sum / win) as u8;
                sum += px(i as isize + rad as isize + 1);
                sum -= px(i as isize - rad as isize);
            }
        }
    };
    for _ in 0..3 {
        for y in 0..rh {
            pass(&a, &mut b, rw, &|i| (y * rw + i) * 4);
        }
        for x in 0..rw {
            pass(&b, &mut a, rh, &|i| (i * rw + x) * 4);
        }
    }
    for y in 0..rh {
        let s = ((y0 + y) * w + x0) * 4;
        data[s..s + rw * 4].copy_from_slice(&a[y * rw * 4..(y + 1) * rw * 4]);
        for px in data[s..s + rw * 4].chunks_exact_mut(4) {
            px[3] = 255;
        }
    }
}
