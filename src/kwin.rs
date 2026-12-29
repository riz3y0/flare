//! KDE Plasma: where the windows are. KWin has no call that lists them, but it runs
//! scripts, so load a small one that sends the list back over D-Bus.

use crate::{editor::R, upload::TempFile};
use std::{
    sync::mpsc::{channel, Sender},
    time::Duration,
};
use zbus::blocking::{connection, Connection, Proxy};

const PATH: &str = "/io/github/riz3y0/flare";
const INTERFACE: &str = "io.github.riz3y0.flare";

/// Receives the script's answer.
struct Inbox(Sender<String>);

#[zbus::interface(name = "io.github.riz3y0.flare")]
impl Inbox {
    fn windows(&self, json: String) {
        let _ = self.0.send(json);
    }
}

/// Visible windows in `output`'s logical coordinates, topmost first. Empty outside Plasma.
pub fn windows(output: &str) -> Vec<R> {
    if !std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|d| d.split(':').any(|d| d == "KDE")) {
        return vec![];
    }
    ask(output).unwrap_or_else(|e| {
        eprintln!("flare: no window list from KWin: {e}");
        vec![]
    })
}

fn ask(output: &str) -> Result<Vec<R>, Box<dyn std::error::Error>> {
    let (tx, rx) = channel();
    let conn: Connection = connection::Builder::session()?.serve_at(PATH, Inbox(tx))?.build()?;
    let me = conn.unique_name().ok_or("no D-Bus name")?.to_string();
    let file = TempFile::new(script(output, &me).as_bytes(), "js")?;

    let scripting = Proxy::new(&conn, "org.kde.KWin", "/Scripting", "org.kde.kwin.Scripting")?;
    let plugin = format!("flare{}", std::process::id());
    let _: i32 = scripting.call("loadScript", &(file.0.to_str().ok_or("bad path")?, &plugin))?;
    // start() rather than the script's own run(): KWin reuses script ids, so the object
    // path made from the id can belong to another script
    let started = scripting.call::<_, _, ()>("start", &());
    let reply = rx.recv_timeout(Duration::from_secs(3));
    let _ = scripting.call::<_, _, bool>("unloadScript", &(&plugin,));
    started?;
    Ok(parse(&reply?)?)
}

fn script(output: &str, service: &str) -> String {
    let quote = |s: &str| serde_json::Value::from(s).to_string();
    format!(
        r#"const screen = workspace.screens.find(s => s.name === {output}) || workspace.activeScreen;
const desktop = workspace.currentDesktopForScreen ? workspace.currentDesktopForScreen(screen) : workspace.currentDesktop;
const origin = screen.geometry;
const rects = workspace.stackingOrder.filter(w =>
    (w.normalWindow || w.dialog || w.utility) && !w.minimized && !w.hidden && !w.deleted
    && (w.onAllDesktops || w.desktops.includes(desktop))
    && (w.activities.length === 0 || w.activities.includes(workspace.currentActivity))
).reverse().map(w => {{
    const g = w.frameGeometry;
    return [g.x - origin.x, g.y - origin.y, g.width, g.height];
}});
callDBus({service}, "{PATH}", "{INTERFACE}", "Windows", JSON.stringify(rects));
"#,
        output = quote(output),
        service = quote(service),
    )
}

fn parse(json: &str) -> serde_json::Result<Vec<R>> {
    let rects: Vec<[f32; 4]> = serde_json::from_str(json)?;
    Ok(rects.into_iter().map(|[x, y, w, h]| R { x, y, w, h }).collect())
}
