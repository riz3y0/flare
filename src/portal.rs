//! Capture through xdg-desktop-portal (GNOME, KDE and anything without wlr-screencopy).
//! Slower than screencopy (the compositor writes a PNG), but works everywhere.

use std::{collections::HashMap, io::BufReader, path::PathBuf};
use tiny_skia::Pixmap;
use zbus::{
    blocking::{Connection, Proxy},
    zvariant::{OwnedObjectPath, OwnedValue, Value},
};

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// Make a portal request and wait for its response: (code, results), where code 0 is
/// success and 1 means the user cancelled. `call` gets the portal and the handle token.
fn request(
    interface: &str,
    call: impl FnOnce(&Proxy, &str) -> zbus::Result<OwnedObjectPath>,
) -> Result<(u32, HashMap<String, OwnedValue>), String> {
    let conn = Connection::session().map_err(err)?;
    let token = format!("flare{}", std::process::id());
    // subscribe to the Request's Response before calling, so it cannot be missed
    let sender = conn.unique_name().ok_or("no D-Bus name")?.trim_start_matches(':').replace('.', "_");
    let path = format!("/org/freedesktop/portal/desktop/request/{sender}/{token}");
    let request = Proxy::new(&conn, "org.freedesktop.portal.Desktop", path.as_str(), "org.freedesktop.portal.Request")
        .map_err(err)?;
    let mut responses = request.receive_signal("Response").map_err(err)?;

    let portal = Proxy::new(&conn, "org.freedesktop.portal.Desktop", "/org/freedesktop/portal/desktop", interface)
        .map_err(err)?;
    call(&portal, &token).map_err(err)?;

    let msg = responses.next().ok_or("portal sent no response")?;
    msg.body().deserialize().map_err(err)
}

/// Ask the portal for a non-interactive screenshot of the whole desktop.
pub fn screenshot() -> Result<Pixmap, String> {
    let (code, results) = request("org.freedesktop.portal.Screenshot", |portal, token| {
        let mut opts: HashMap<&str, Value> = HashMap::new();
        opts.insert("handle_token", Value::from(token));
        opts.insert("interactive", Value::from(false));
        portal.call("Screenshot", &("", opts))
    })?;
    if code != 0 {
        return Err(format!("portal refused the screenshot (code {code}); allow screenshots for flare in your desktop's privacy settings"));
    }
    let uri: String = results
        .get("uri")
        .and_then(|v| String::try_from(v.clone()).ok())
        .ok_or("portal returned no image")?;
    let file = uri_path(&uri).ok_or("portal returned a non-file URI")?;
    if std::env::var_os("FLARE_DEBUG").is_some() {
        eprintln!("flare: portal image {}", file.display());
    }
    let img = decode(&file);
    // the portal wrote this file just for us; don't leave a stray copy behind
    let _ = std::fs::remove_file(&file);
    img
}

/// Let the user choose images in the desktop's file dialog. Empty when cancelled.
pub fn pick_images() -> Result<Vec<PathBuf>, String> {
    let (code, results) = request("org.freedesktop.portal.FileChooser", |portal, token| {
        let types = ["image/png", "image/jpeg", "image/webp", "image/gif", "image/bmp"];
        let mimes: Vec<(u32, &str)> = types.iter().map(|t| (1, *t)).collect();
        let mut opts: HashMap<&str, Value> = HashMap::new();
        opts.insert("handle_token", Value::from(token));
        opts.insert("multiple", Value::from(true));
        opts.insert("filters", Value::from(vec![("Images", mimes)]));
        portal.call("OpenFile", &("", "Insert image", opts))
    })?;
    match code {
        0 => {}
        1 => return Ok(vec![]),
        _ => return Err("the file dialog failed".into()),
    }
    let uris = results.get("uris").and_then(|v| Vec::<String>::try_from(v.clone()).ok()).ok_or("the file dialog returned no files")?;
    Ok(uris.iter().filter_map(|u| uri_path(u)).collect())
}

/// file:// URI -> path, undoing %-escapes.
pub fn uri_path(uri: &str) -> Option<PathBuf> {
    let raw = uri.strip_prefix("file://")?.as_bytes();
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'%' && i + 2 < raw.len() {
            if let Ok(b) = u8::from_str_radix(std::str::from_utf8(&raw[i + 1..i + 3]).ok()?, 16) {
                out.push(b);
                i += 3;
                continue;
            }
        }
        out.push(raw[i]);
        i += 1;
    }
    Some(PathBuf::from(String::from_utf8(out).ok()?))
}

/// PNG file -> opaque BGRA pixmap.
fn decode(path: &PathBuf) -> Result<Pixmap, String> {
    let f = std::fs::File::open(path).map_err(err)?;
    let mut dec = png::Decoder::new(BufReader::new(f));
    dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = dec.read_info().map_err(err)?;
    let mut buf = vec![0; reader.output_buffer_size().ok_or("png too large")?];
    let info = reader.next_frame(&mut buf).map_err(err)?;
    let (w, h) = (info.width, info.height);
    let ch = match info.color_type {
        png::ColorType::Grayscale => 1,
        png::ColorType::GrayscaleAlpha => 2,
        png::ColorType::Rgb => 3,
        png::ColorType::Rgba => 4,
        png::ColorType::Indexed => return Err("unexpected indexed png".into()),
    };
    let mut pm = Pixmap::new(w, h).ok_or("empty image")?;
    let dst = pm.data_mut();
    for y in 0..h as usize {
        let row = &buf[y * info.line_size..];
        for x in 0..w as usize {
            let s = &row[x * ch..];
            let (r, g, b) = if ch < 3 { (s[0], s[0], s[0]) } else { (s[0], s[1], s[2]) };
            let i = (y * w as usize + x) * 4;
            dst[i..i + 4].copy_from_slice(&[b, g, r, 255]);
        }
    }
    Ok(pm)
}

/// KDE: name of the output with the active window / pointer.
pub fn kwin_active_output() -> Option<String> {
    let conn = Connection::session().ok()?;
    let p = Proxy::new(&conn, "org.kde.KWin", "/KWin", "org.kde.KWin").ok()?;
    p.call("activeOutputName", &()).ok()
}

#[cfg(test)]
mod tests {
    #[test]
    fn uri_decoding() {
        let p = super::uri_path("file:///home/a/Screenshot%20from%202026.png").unwrap();
        assert_eq!(p.to_str().unwrap(), "/home/a/Screenshot from 2026.png");
        assert!(super::uri_path("https://x").is_none());
    }
}
