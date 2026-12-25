//! Attached pictures: decoding, and drawing them sharp at any size.

use crate::editor::R;
use crate::gfx::{rrect, shadow};
use crate::portal;
use std::{io::Cursor, path::PathBuf, process::Command, sync::Arc};
use tiny_skia::{
    FillRule, FilterQuality, Paint, Path, PathBuilder, Pattern, Pixmap, PixmapMut, Rect, SpreadMode, Transform,
};

struct Pixels {
    /// premultiplied BGRA (the canvas order), each level half the size of the one before
    levels: Vec<Pixmap>,
    opaque: bool,
}

/// A decoded image. Clones share the pixels, so undo snapshots stay cheap.
#[derive(Clone)]
pub struct Picture(Arc<Pixels>);

impl PartialEq for Picture {
    fn eq(&self, o: &Picture) -> bool {
        Arc::ptr_eq(&self.0, &o.0)
    }
}

impl std::fmt::Debug for Picture {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let (w, h) = self.size();
        write!(f, "Picture({w}x{h})")
    }
}

impl Picture {
    /// Decode PNG, JPEG, WebP, GIF (first frame) or BMP, honouring EXIF rotation.
    pub fn decode(bytes: &[u8]) -> Result<Picture, String> {
        use image::{metadata::Orientation, DynamicImage, ImageDecoder, ImageReader};
        let read = || {
            let mut dec = ImageReader::new(Cursor::new(bytes)).with_guessed_format()?.into_decoder()?;
            let turn = dec.orientation().unwrap_or(Orientation::NoTransforms);
            let mut img = DynamicImage::from_decoder(dec)?;
            img.apply_orientation(turn);
            Ok(img.into_rgba8())
        };
        let img = read().map_err(|e: image::ImageError| e.to_string())?;
        let mut pm = Pixmap::new(img.width(), img.height()).ok_or("empty image")?;
        let mut opaque = true;
        for (d, s) in pm.data_mut().chunks_exact_mut(4).zip(img.as_raw().chunks_exact(4)) {
            let a = s[3] as u32;
            opaque &= a == 255;
            let mul = |v: u8| ((v as u32 * a + 127) / 255) as u8;
            d.copy_from_slice(&[mul(s[2]), mul(s[1]), mul(s[0]), s[3]]);
        }
        let mut levels = vec![pm];
        while let Some(half) = levels.last().and_then(halve) {
            levels.push(half);
        }
        Ok(Picture(Arc::new(Pixels { levels, opaque })))
    }

    pub fn size(&self) -> (f32, f32) {
        let l = &self.0.levels[0];
        (l.width() as f32, l.height() as f32)
    }

    pub fn draw(&self, pm: &mut PixmapMut, r: R) {
        // whole-pixel origin: an image shown at 100% keeps its exact pixels
        let (x, y, w, h) = (r.x.round(), r.y.round(), r.w.max(1.0), r.h.max(1.0));
        let shape: Option<Path> = if self.0.opaque {
            let rad = (w.min(h) * 0.04).min(8.0);
            shadow(pm, x, y, w, h, rad, 1.5, 0.8);
            rrect(x, y, w, h, rad)
        } else {
            Rect::from_xywh(x, y, w, h).map(PathBuilder::from_rect)
        };
        // the smallest level that still has a source pixel for every target pixel
        let fits = |l: &&Pixmap| l.width() as f32 >= w - 0.5 && l.height() as f32 >= h - 0.5;
        let level = self.0.levels.iter().rev().find(fits).unwrap_or(&self.0.levels[0]);
        let place = Transform::from_row(w / level.width() as f32, 0.0, 0.0, h / level.height() as f32, x, y);
        let paint = Paint {
            shader: Pattern::new(level.as_ref(), SpreadMode::Pad, FilterQuality::Bilinear, 1.0, place),
            anti_alias: true,
            ..Default::default()
        };
        if let Some(p) = shape {
            pm.fill_path(&p, &paint, FillRule::Winding, Transform::identity(), None);
        }
    }
}

/// What a file dialog or paste brought in. Both empty: the user cancelled.
#[derive(Default)]
pub struct Incoming {
    pub pictures: Vec<Picture>,
    pub error: Option<String>,
}

impl Incoming {
    fn error(e: impl Into<String>) -> Incoming {
        Incoming { pictures: vec![], error: Some(e.into()) }
    }

    fn files(paths: Vec<PathBuf>) -> Incoming {
        let mut got = Incoming::default();
        for p in paths {
            let bytes = std::fs::read(&p).map_err(|e| e.to_string());
            match bytes.and_then(|b| Picture::decode(&b)) {
                Ok(pic) => got.pictures.push(pic),
                Err(e) => {
                    eprintln!("flare: {}: {e}", p.display());
                    let name = p.file_name().unwrap_or_default().to_string_lossy();
                    got.error = Some(format!("Can't open {name}"));
                }
            }
        }
        got
    }

    /// Ask for files with the desktop's dialog. Blocks until it closes.
    pub fn from_dialog() -> Incoming {
        match portal::pick_images() {
            Ok(paths) => Incoming::files(paths),
            Err(e) => {
                eprintln!("flare: file dialog: {e}");
                Incoming::error("Can't open the file dialog; paste with Ctrl+V instead")
            }
        }
    }

    /// An image on the clipboard, or image files copied in a file manager.
    pub fn from_clipboard() -> Incoming {
        let paste = |args: &[&str]| {
            let out = Command::new("wl-paste").args(args).output().ok()?;
            out.status.success().then_some(out.stdout)
        };
        let text = |args: &[&str]| paste(args).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
        let types = text(&["-l"]);
        let offered = |t: &&str| types.lines().any(|l| l == *t);
        if let Some(t) = ["image/png", "image/jpeg", "image/webp", "image/gif", "image/bmp"].iter().find(|t| offered(t)) {
            return match paste(&["-t", t]).ok_or("nothing pasted".to_string()).and_then(|b| Picture::decode(&b)) {
                Ok(p) => Incoming { pictures: vec![p], error: None },
                Err(e) => {
                    eprintln!("flare: paste: {e}");
                    Incoming::error("Can't read the image on the clipboard")
                }
            };
        }
        let list = if offered(&"text/uri-list") { text(&["-n", "-t", "text/uri-list"]) } else { text(&["-n", "-t", "text"]) };
        let path = |l: &str| portal::uri_path(l).or_else(|| l.starts_with('/').then(|| PathBuf::from(l)));
        let paths: Vec<PathBuf> = list.lines().filter_map(|l| path(l.trim())).filter(|p| p.is_file()).collect();
        if paths.is_empty() {
            return Incoming::error("No image on the clipboard");
        }
        Incoming::files(paths)
    }
}

/// Half-size copy, averaging 2x2 blocks. None once a side would drop under 16 pixels.
fn halve(src: &Pixmap) -> Option<Pixmap> {
    let (w, h) = (src.width() as usize / 2, src.height() as usize / 2);
    if w < 16 || h < 16 {
        return None;
    }
    let mut out = Pixmap::new(w as u32, h as u32)?;
    let (s, row) = (src.data(), src.width() as usize * 4);
    for (i, d) in out.data_mut().iter_mut().enumerate() {
        let (px, ch) = (i / 4, i % 4);
        let at = px / w * 2 * row + px % w * 8 + ch;
        let sum = s[at] as u32 + s[at + 4] as u32 + s[at + row] as u32 + s[at + row + 4] as u32;
        *d = ((sum + 2) / 4) as u8;
    }
    Some(out)
}
