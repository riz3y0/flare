//! flare: freeze the screen, select, annotate, copy/save. Captures with wlr-screencopy
//! (or the xdg-desktop-portal on GNOME/KDE), shows a layer-shell overlay (or a fullscreen
//! window), software rendered into shm so it is on screen within a few frames.

mod editor;
mod gfx;
mod kwin;
mod picture;
mod portal;
mod setup;
mod shapes;
mod upload;

use editor::{Drag, Edit, Menu, Theme, Tool, R};
use shapes::{Shape, TextStyle};
use gfx::Text;
use picture::Incoming;
use smithay_client_toolkit::reexports::client::Proxy;
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState},
    activation::{ActivationHandler, ActivationState, RequestData},
    delegate_activation, delegate_compositor, delegate_keyboard, delegate_layer, delegate_output,
    delegate_pointer, delegate_registry, delegate_seat, delegate_shm, delegate_xdg_shell,
    delegate_xdg_window,
    output::{OutputHandler, OutputState},
    reexports::{
        calloop::{self, EventLoop, LoopHandle},
        calloop_wayland_source::WaylandSource,
        client::{
            globals::registry_queue_init,
            protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface},
            Connection, Dispatch, QueueHandle, WEnum,
        },
        protocols::wp::viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter},
        protocols_wlr::screencopy::v1::client::{
            zwlr_screencopy_frame_v1::{self, ZwlrScreencopyFrameV1},
            zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
        },
    },
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers, RawModifiers},
        pointer::{CursorIcon, PointerEvent, PointerEventKind, PointerHandler, ThemeSpec, ThemedPointer},
        Capability, SeatHandler, SeatState,
    },
    shell::{
        wlr_layer::{
            Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
            LayerSurfaceConfigure,
        },
        xdg::{
            window::{Window, WindowConfigure, WindowDecorations, WindowHandler},
            XdgShell,
        },
        WaylandSurface,
    },
    shm::{slot::{Buffer, SlotPool}, Shm, ShmHandler},
};
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    sync::mpsc::{channel, Receiver},
    time::Instant,
};
use tiny_skia::{Pixmap, PixmapMut};

#[derive(Default)]
struct Capture {
    fmt: Option<(wl_shm::Format, u32, u32, u32)>,
    buffer: Option<Buffer>,
    y_invert: bool,
    done: bool,
    failed: bool,
}

/// The overlay: a layer-shell surface where supported, else a fullscreen window (GNOME).
enum Surf {
    Layer(LayerSurface),
    Window(Window),
}

impl Surf {
    fn wl_surface(&self) -> &wl_surface::WlSurface {
        match self {
            Surf::Layer(l) => l.wl_surface(),
            Surf::Window(w) => w.wl_surface(),
        }
    }
}

pub struct App {
    // wayland
    conn: Connection,
    qh: QueueHandle<App>,
    loop_handle: LoopHandle<'static, App>,
    registry_state: RegistryState,
    seat_state: SeatState,
    output_state: OutputState,
    compositor: CompositorState,
    layer_shell: Option<LayerShell>,
    xdg_shell: Option<XdgShell>,
    viewporter: Option<WpViewporter>,
    activation: Option<ActivationState>,
    output: Option<wl_output::WlOutput>,
    shm: Shm,
    pool: Option<SlotPool>,
    bufs: Vec<Buffer>,
    surf: Option<Surf>,
    viewport: Option<WpViewport>,
    logical: (u32, u32),
    pointer: Option<ThemedPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    cursor: CursorIcon,
    cap: Capture,
    configured: bool,
    frame_pending: bool,
    animating: bool,
    dirty: bool,
    exit: bool,
    // image (buffer pixels, BGRA)
    w: u32,
    h: u32,
    k: f32,
    shot: Pixmap,
    art: Pixmap,
    dim: Pixmap,
    dim_level: f32,
    dim_dirty: bool,
    // editor
    theme: Theme,
    text: Option<Text>,
    font_rx: Option<Receiver<Option<Text>>>,
    windows: Vec<R>,
    win_rx: Option<Receiver<(Vec<R>, Vec<Tile>)>>,
    mouse: (f32, f32),
    mods: Modifiers,
    sel: Option<R>,
    selv: R,
    sel_anim: bool,
    hover: Option<R>,
    hv: R,
    hv_a: f32,
    drag: Drag,
    tool: Tool,
    color: usize,
    palette: Vec<gfx::Rgba>,
    thick: f32,
    fill: bool,
    shapes: Vec<Shape>,
    history: Vec<Vec<Shape>>,
    future: Vec<Vec<Shape>>,
    cur: Option<Shape>,
    editing: Option<Edit>,
    selected: Option<usize>,
    lifted: Option<usize>,
    hover_shape: Option<usize>,
    drag_orig: Option<Shape>,
    menu: Option<Menu>,
    menu_t: f32,
    menu_hot: Option<(usize, usize)>,
    caret_on: bool,
    caret_timer: bool,
    text_style: TextStyle,
    text_font: u8,
    // images on their way in from the file dialog or the clipboard
    incoming: calloop::channel::Sender<Incoming>,
    fetching: bool,
    t_open: f32,
    bar_t: f32,
    bar_pos: (f32, f32),
    pill_x: f32,
    item_hover: Vec<f32>,
    hot_item: Option<usize>,
    toast: Option<(String, Instant)>,
    hud: Option<Instant>,
    scroll_acc: f64,
    last_click: Option<Instant>,
    last_tick: Instant,
    started: Instant,
    draws: u32,
}

/// One request to niri's IPC socket; returns the `Ok.<name>` payload.
fn niri(req: &str) -> Option<serde_json::Value> {
    let mut s = UnixStream::connect(std::env::var("NIRI_SOCKET").ok()?).ok()?;
    s.write_all(format!("\"{req}\"\n").as_bytes()).ok()?;
    let mut line = String::new();
    BufReader::new(s).read_line(&mut line).ok()?;
    let v: serde_json::Value = serde_json::from_str(&line).ok()?;
    v.get("Ok")?.get(req).cloned()
}

/// A tiled window as niri reports it: column/tile index and sizes, but no position.
pub struct Tile {
    col: u64,
    idx: u64,
    tw: f32,
    th: f32,
    off: (f32, f32),
    size: (f32, f32),
}

/// Windows on `output`'s active workspace, in logical output coordinates: floating
/// windows with their positions (first, so they win hit-tests), tiled ones without.
fn niri_windows(output: &str) -> (Vec<R>, Vec<Tile>) {
    let active: Vec<u64> = niri("Workspaces")
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter(|w| w["is_active"].as_bool() == Some(true) && w["output"].as_str() == Some(output))
        .filter_map(|w| w["id"].as_u64())
        .collect();
    let (mut placed, mut tiles) = (vec![], vec![]);
    let f = |v: &serde_json::Value| v.as_f64().unwrap_or(0.0) as f32;
    let pair = |v: &serde_json::Value| (f(&v[0]), f(&v[1]));
    for w in niri("Windows").and_then(|v| v.as_array().cloned()).unwrap_or_default() {
        if !w["workspace_id"].as_u64().is_some_and(|id| active.contains(&id)) {
            continue;
        }
        let l = &w["layout"];
        let (off, size) = (pair(&l["window_offset_in_tile"]), pair(&l["window_size"]));
        if let Some(tp) = l["tile_pos_in_workspace_view"].as_array() {
            let (x, y) = (f(&tp[0]) + off.0, f(&tp[1]) + off.1);
            placed.push(R { x, y, w: size.0, h: size.1 });
        } else if let Some(pos) = l["pos_in_scrolling_layout"].as_array() {
            let (tw, th) = pair(&l["tile_size"]);
            let (col, idx) = (pos[0].as_u64().unwrap_or(0), pos[1].as_u64().unwrap_or(0));
            tiles.push(Tile { col, idx, tw, th, off, size });
        }
    }
    (placed, tiles)
}

/// niri does not expose the scroll offset of tiled columns, so lay the columns out
/// for each plausible gap/offset and keep the layout whose predicted window edges
/// line up best with real edges in the frozen frame. Returns buffer-space rects.
const EDGE_NOISE: f32 = 12.0;

fn place_tiles(tiles: &[Tile], img: &Pixmap, k: f32) -> Vec<R> {
    if tiles.is_empty() {
        return vec![];
    }
    let (iw, ih) = (img.width() as i32, img.height() as i32);
    let (sw, sh) = (iw as f32 / k, ih as f32 / k);
    let d = img.data();
    let lum = |x: i32, y: i32| {
        let i = ((y * iw + x) * 4) as usize;
        (d[i] as i32 + 2 * d[i + 1] as i32 + d[i + 2] as i32) / 4
    };
    // edge strength along a vertical line at logical x over logical [y0, y1)
    let vedge = |x: f32, y0: f32, y1: f32| -> Option<f32> {
        let px = (x * k).round() as i32;
        if px < 1 || px >= iw {
            return None;
        }
        let (a, b) = (((y0 * k) as i32).max(0), ((y1 * k) as i32).min(ih));
        let (mut sum, mut n) = (0, 0);
        for y in (a..b).step_by(3) {
            sum += (lum(px, y) - lum(px - 1, y)).abs();
            n += 1;
        }
        (n > 0).then(|| sum as f32 / n as f32)
    };
    let mut cols: Vec<u64> = tiles.iter().map(|t| t.col).collect();
    cols.sort();
    cols.dedup();
    let width = |c: u64| tiles.iter().filter(|t| t.col == c).map(|t| t.tw).fold(0.0, f32::max);
    // y of each tile: column stacked bottom-up from the bottom gap
    let tile_y = |t: &Tile, g: f32| {
        let mut col: Vec<&Tile> = tiles.iter().filter(|o| o.col == t.col).collect();
        col.sort_by_key(|o| o.idx);
        let total: f32 = col.iter().map(|o| o.th).sum::<f32>() + g * (col.len() as f32 - 1.0);
        let mut y = sh - g - total;
        for o in col {
            if o.idx == t.idx {
                break;
            }
            y += o.th + g;
        }
        y
    };
    let mut best: Option<(f32, f32, f32)> = None; // score, gap, offset
    for g in [0.0, 4.0, 6.0, 8.0, 10.0, 12.0, 14.0, 16.0, 20.0, 24.0, 32.0] {
        let mut xs = vec![];
        let mut x = 0.0;
        for &c in &cols {
            xs.push(x);
            x += width(c) + g;
        }
        let mut cands = vec![];
        for (i, &c) in cols.iter().enumerate() {
            cands.push(g - xs[i]);
            cands.push(sw - g - xs[i] - width(c));
            cands.push((sw - width(c)) / 2.0 - xs[i]);
        }
        for off in cands {
            let (mut sum, mut n) = (0.0f32, 0);
            for t in tiles {
                let i = cols.iter().position(|&c| c == t.col).unwrap();
                let x0 = xs[i] + off;
                let y0 = tile_y(t, g);
                // each on-screen edge must beat text/noise contrast to count in favour
                // window content edges (inside the border) are the sharp ones; allow ±1px
                let (wx, wy) = (x0 + t.off.0, y0 + t.off.1);
                let near = |x: f32| {
                    [-1.0, 0.0, 1.0].iter().filter_map(|d| vedge(x + d, wy, wy + t.size.1)).reduce(f32::max)
                };
                for e in [near(wx), near(wx + t.size.0)].into_iter().flatten() {
                    sum += e - EDGE_NOISE;
                    n += 1;
                }
            }
            if n > 0 && best.is_none_or(|b| sum > b.0) {
                best = Some((sum, g, off));
            }
        }
    }
    let Some((score, g, off)) = best else { return vec![] };
    if std::env::var_os("FLARE_DEBUG").is_some() {
        eprintln!("flare: tiled layout gap {g} offset {off} score {score:.0}");
    }
    let mut x = 0.0;
    let mut xs = vec![];
    for &c in &cols {
        xs.push(x);
        x += width(c) + g;
    }
    tiles
        .iter()
        .map(|t| {
            let i = cols.iter().position(|&c| c == t.col).unwrap();
            let (x, y) = (xs[i] + off + t.off.0, tile_y(t, g) + t.off.1);
            R { x: x * k, y: y * k, w: t.size.0 * k, h: t.size.1 * k }
        })
        .collect()
}

fn die(msg: &str) -> ! {
    eprintln!("flare: {msg}");
    std::process::exit(1);
}

fn main() {
    let started = Instant::now();
    if std::env::args().nth(1).is_some_and(|a| a == "setup") {
        match setup::run(false) {
            Ok(host) => println!("Connected to {}. Press Ctrl+U in flare to upload.", host.name()),
            Err(e) => die(&e),
        }
        return;
    }
    let full = std::env::args().any(|a| a == "full");
    let font_rx = (!full).then(|| {
        let (tx, rx) = channel();
        std::thread::spawn(move || tx.send(Text::load()));
        rx
    });

    let conn = Connection::connect_to_env().unwrap_or_else(|_| die("not running under Wayland"));
    let (globals, mut queue) = registry_queue_init::<App>(&conn).expect("registry");
    let qh = queue.handle();
    let mut event_loop: EventLoop<'static, App> = EventLoop::try_new().expect("event loop");

    let compositor = CompositorState::bind(&globals, &qh).expect("wl_compositor");
    let env = |k: &str| std::env::var(k).unwrap_or_default();
    // FLARE_WINDOW=xdg / FLARE_BACKEND=portal force the GNOME-style paths (for testing)
    let layer_shell = LayerShell::bind(&globals, &qh).ok().filter(|_| env("FLARE_WINDOW") != "xdg");
    let xdg_shell = XdgShell::bind(&globals, &qh).ok();
    if layer_shell.is_none() && xdg_shell.is_none() {
        die("compositor has neither layer-shell nor xdg-shell");
    }
    let viewporter: Option<WpViewporter> = globals.bind(&qh, 1..=1, ()).ok();
    let activation = ActivationState::bind(&globals, &qh).ok();
    let shm = Shm::bind(&globals, &qh).expect("wl_shm");
    let screencopy: Option<ZwlrScreencopyManagerV1> =
        globals.bind(&qh, 1..=3, ()).ok().filter(|_| env("FLARE_BACKEND") != "portal");
    let pool = SlotPool::new(1920 * 1080 * 4, &shm).expect("shm pool");
    let (incoming, incoming_rx) = calloop::channel::channel();

    let mut app = App {
        conn: conn.clone(),
        qh: qh.clone(),
        loop_handle: event_loop.handle(),
        registry_state: RegistryState::new(&globals),
        seat_state: SeatState::new(&globals, &qh),
        output_state: OutputState::new(&globals, &qh),
        compositor,
        layer_shell,
        xdg_shell,
        viewporter,
        activation,
        output: None,
        shm,
        pool: Some(pool),
        bufs: vec![],
        surf: None,
        viewport: None,
        logical: (0, 0),
        pointer: None,
        keyboard: None,
        cursor: CursorIcon::Crosshair,
        cap: Capture::default(),
        configured: false,
        frame_pending: false,
        animating: false,
        dirty: false,
        exit: false,
        w: 0,
        h: 0,
        k: 1.0,
        shot: Pixmap::new(1, 1).unwrap(),
        art: Pixmap::new(1, 1).unwrap(),
        dim: Pixmap::new(1, 1).unwrap(),
        dim_level: -1.0,
        dim_dirty: true,
        theme: Theme::load(),
        text: None,
        font_rx,
        windows: vec![],
        win_rx: None,
        mouse: (-1000.0, -1000.0),
        mods: Modifiers::default(),
        sel: None,
        selv: R::default(),
        sel_anim: false,
        hover: None,
        hv: R::default(),
        hv_a: 0.0,
        drag: Drag::None,
        tool: Tool::Select,
        color: 0,
        palette: vec![],
        thick: 4.0,
        fill: false,
        shapes: vec![],
        history: vec![],
        future: vec![],
        cur: None,
        editing: None,
        selected: None,
        lifted: None,
        hover_shape: None,
        drag_orig: None,
        menu: None,
        menu_t: 0.0,
        menu_hot: None,
        caret_on: true,
        caret_timer: false,
        text_style: TextStyle::Outline,
        text_font: 0,
        incoming,
        fetching: false,
        t_open: 0.0,
        bar_t: 0.0,
        bar_pos: (0.0, 0.0),
        pill_x: 0.0,
        item_hover: vec![],
        hot_item: None,
        toast: None,
        hud: None,
        scroll_acc: 0.0,
        last_click: None,
        last_tick: Instant::now(),
        started,
        draws: 0,
    };
    app.palette = editor::palette(&app.theme);
    queue.roundtrip(&mut app).expect("roundtrip");

    // pick the output: the only one, else $FLARE_OUTPUT, niri's or KWin's focused one
    let outputs: Vec<wl_output::WlOutput> = app.output_state.outputs().collect();
    let name_of = |o: &wl_output::WlOutput| app.output_state.info(o).and_then(|i| i.name);
    let output = if outputs.len() > 1 {
        let focused = Some(env("FLARE_OUTPUT"))
            .filter(|s| !s.is_empty())
            .or_else(|| niri("FocusedOutput").and_then(|v| v["name"].as_str().map(String::from)))
            .or_else(portal::kwin_active_output);
        outputs.iter().find(|o| name_of(o) == focused).or(outputs.first()).cloned()
    } else {
        outputs.first().cloned()
    }
    .expect("flare: no outputs");
    let info = app.output_state.info(&output).expect("output info");
    let out_name = info.name.clone().unwrap_or_default();
    if !full {
        let (tx, rx) = channel();
        let name = out_name.clone();
        std::thread::spawn(move || {
            let (mut placed, tiles) = niri_windows(&name);
            placed.extend(kwin::windows(&name));
            tx.send((placed, tiles))
        });
        app.win_rx = Some(rx);
    }

    // capture the frozen frame
    if let Some(sc) = &screencopy {
        sc.capture_output(0, &output, &qh, ());
        while !app.cap.done && !app.cap.failed {
            queue.blocking_dispatch(&mut app).expect("dispatch");
        }
        if app.cap.failed || !app.take_capture() {
            die("screencopy failed");
        }
    } else {
        let desktop = portal::screenshot().unwrap_or_else(|e| die(&e));
        let img = crop_to_output(desktop, &app.output_state, &output);
        app.set_image(img);
    }
    let (lw, lh) = info.logical_size.unwrap_or((app.w as i32, app.h as i32));
    app.logical = (lw.max(1) as u32, lh.max(1) as u32);
    app.k = app.w as f32 / app.logical.0 as f32;

    if full {
        let r = R { x: 0.0, y: 0.0, w: app.w as f32, h: app.h as f32 };
        editor::output(editor::encode(&app.art, r), true, true);
        return;
    }

    app.output = Some(output);
    app.open_surface();

    event_loop
        .handle()
        .insert_source(incoming_rx, |ev, _, app| {
            if let calloop::channel::Event::Msg(got) = ev {
                app.receive(got);
            }
        })
        .expect("image channel");
    WaylandSource::new(conn, queue).insert(event_loop.handle()).expect("wayland source");
    while !app.exit {
        event_loop.dispatch(None, &mut app).expect("event loop");
    }
    if std::env::var_os("FLARE_DEBUG").is_some() {
        eprintln!("flare: {} draws, dim {:.2}, t_open {:.2}", app.draws, app.dim_level, app.t_open);
    }
}

impl App {
    /// Put the overlay on screen: at startup, and again after the file dialog.
    fn open_surface(&mut self) {
        let (qh, output) = (self.qh.clone(), self.output.as_ref());
        self.bufs.clear();
        self.frame_pending = false;
        let surface = self.compositor.create_surface(&qh);
        self.viewport = self.viewporter.as_ref().map(|vp| vp.get_viewport(&surface, &qh, ()));
        self.surf = Some(if let Some(ls) = &self.layer_shell {
            let layer = ls.create_layer_surface(&qh, surface, Layer::Overlay, Some("flare"), output);
            layer.set_anchor(Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT);
            layer.set_exclusive_zone(-1);
            layer.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
            layer.commit();
            Surf::Layer(layer)
        } else {
            let win = self.xdg_shell.as_ref().unwrap().create_window(surface, WindowDecorations::None, &qh);
            win.set_title("flare");
            win.set_app_id("flare");
            win.set_fullscreen(output);
            win.commit();
            // launched from a shortcut: hand over its activation token so we get focus
            if let (Some(a), Ok(t)) = (&self.activation, std::env::var("XDG_ACTIVATION_TOKEN")) {
                a.activate::<App>(win.wl_surface(), t);
            }
            Surf::Window(win)
        });
    }

    /// Copy the screencopy buffer into BGRA pixmaps.
    fn take_capture(&mut self) -> bool {
        let Some((fmt, w, h, stride)) = self.cap.fmt else { return false };
        let Some(buf) = self.cap.buffer.take() else { return false };
        let pool = self.pool.as_mut().unwrap();
        let Some(src) = buf.canvas(pool) else { return false };
        let swap = matches!(fmt, wl_shm::Format::Xbgr8888 | wl_shm::Format::Abgr8888);
        let mut pm = Pixmap::new(w, h).unwrap();
        let dst = pm.data_mut();
        for y in 0..h as usize {
            let sy = if self.cap.y_invert { h as usize - 1 - y } else { y };
            let s = &src[sy * stride as usize..sy * stride as usize + w as usize * 4];
            let d = &mut dst[y * w as usize * 4..(y + 1) * w as usize * 4];
            d.copy_from_slice(s);
            for px in d.chunks_exact_mut(4) {
                if swap {
                    px.swap(0, 2);
                }
                px[3] = 255;
            }
        }
        drop(buf);
        self.set_image(pm);
        true
    }

    fn set_image(&mut self, pm: Pixmap) {
        self.w = pm.width();
        self.h = pm.height();
        self.art = pm.clone();
        self.dim = pm.clone();
        self.shot = pm;
    }

    /// First and later configures: map logical size to the captured pixels.
    fn on_configure(&mut self, lw: u32, lh: u32) {
        if lw > 0 && lh > 0 {
            self.logical = (lw, lh);
        }
        let (lw, lh) = self.logical;
        self.k = self.w as f32 / lw as f32;
        let Some(surf) = self.surf.as_ref().map(Surf::wl_surface) else { return };
        if let Some(vp) = &self.viewport {
            vp.set_destination(lw as i32, lh as i32);
        } else if self.k >= 2.0 && self.k.fract() == 0.0 {
            surf.set_buffer_scale(self.k as i32);
        }
        if !self.configured {
            self.configured = true;
            self.last_tick = Instant::now();
            self.draw();
            if std::env::var_os("FLARE_DEBUG").is_some() {
                let kind = if matches!(self.surf, Some(Surf::Layer(_))) { "layer-shell" } else { "fullscreen window" };
                eprintln!(
                    "flare: {kind}, image {}x{}, logical {}x{}, viewport {}",
                    self.w, self.h, lw, lh, self.viewport.is_some()
                );
                eprintln!("flare: first frame committed {:?} after start", self.started.elapsed());
            }
        } else {
            self.redraw();
        }
    }

    fn redraw(&mut self) {
        if !self.configured || self.surf.is_none() {
            return;
        }
        if self.frame_pending {
            self.dirty = true;
        } else {
            self.draw();
        }
    }

    fn draw(&mut self) {
        let now = Instant::now();
        let dt = (now - self.last_tick).as_secs_f32().min(0.05);
        self.last_tick = now;
        let animating = self.tick(dt);
        self.draws += 1;

        // pool and buffers are moved out while painting borrows self
        let mut pool = self.pool.take().unwrap();
        let mut bufs = std::mem::take(&mut self.bufs);
        let (w, h) = (self.w as i32, self.h as i32);
        let idx = match bufs.iter().position(|b| b.canvas(&mut pool).is_some()) {
            Some(i) => i,
            None if bufs.len() >= 3 => {
                // all buffers still held by the compositor: try again next frame
                self.pool = Some(pool);
                self.bufs = bufs;
                self.dirty = true;
                return;
            }
            None => {
                let (b, _) = pool.create_buffer(w, h, w * 4, wl_shm::Format::Xrgb8888).expect("buffer");
                bufs.push(b);
                bufs.len() - 1
            }
        };
        {
            let canvas = bufs[idx].canvas(&mut pool).unwrap();
            let mut pm = PixmapMut::from_bytes(canvas, w as u32, h as u32).unwrap();
            self.paint(&mut pm);
            // debug: FLARE_DUMP=file.png writes every presented frame (for headless tests)
            if let Some(path) = std::env::var_os("FLARE_DUMP") {
                let frame = Pixmap::from_vec(pm.data_mut().to_vec(), tiny_skia::IntSize::from_wh(w as u32, h as u32).unwrap());
                if let Some(f) = frame {
                    let _ = std::fs::write(path, editor::encode(&f, R { x: 0.0, y: 0.0, w: w as f32, h: h as f32 }));
                }
            }
        }
        self.pool = Some(pool);

        let surf = self.surf.as_ref().unwrap().wl_surface();
        surf.damage_buffer(0, 0, w, h);
        // always throttle to the compositor's frame clock; frame() redraws if still needed
        surf.frame(&self.qh, surf.clone());
        self.frame_pending = true;
        self.animating = animating;
        bufs[idx].attach_to(surf).expect("attach");
        surf.commit();
        self.bufs = bufs;
        self.dirty = false;
    }

    fn set_cursor(&mut self, icon: CursorIcon) {
        if icon != self.cursor {
            self.cursor = icon;
            if let Some(p) = &self.pointer {
                let _ = p.set_cursor(&self.conn, icon);
            }
        }
    }

    /// Unmap the overlay immediately (before encoding), so closing feels instant.
    fn hide(&mut self) {
        if let Some(vp) = self.viewport.take() {
            vp.destroy();
        }
        self.surf = None;
        self.configured = false;
        let _ = self.conn.flush();
    }
}

// ── wayland plumbing ─────────────────────────────────────────────────────

impl CompositorHandler for App {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: i32) {}
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, surface: &wl_surface::WlSurface, _: u32) {
        // a late callback may belong to an overlay that was closed for the file dialog
        if !self.configured || self.surf.as_ref().is_none_or(|s| s.wl_surface() != surface) {
            return;
        }
        self.frame_pending = false;
        if self.dirty || self.animating {
            self.draw();
        }
    }
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
}

impl OutputHandler for App {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl LayerShellHandler for App {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &LayerSurface) {
        self.exit = true;
    }
    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &LayerSurface, c: LayerSurfaceConfigure, _: u32) {
        self.on_configure(c.new_size.0, c.new_size.1);
    }
}

impl WindowHandler for App {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window) {
        self.exit = true;
    }
    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window, c: WindowConfigure, _: u32) {
        let get = |v: Option<std::num::NonZeroU32>| v.map_or(0, |n| n.get());
        self.on_configure(get(c.new_size.0), get(c.new_size.1));
    }
}

impl ActivationHandler for App {
    type RequestData = RequestData;
    fn new_token(&mut self, _: String, _: &RequestData) {}
}

impl Dispatch<WpViewporter, ()> for App {
    fn event(_: &mut Self, _: &WpViewporter, _: <WpViewporter as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<WpViewport, ()> for App {
    fn event(_: &mut Self, _: &WpViewport, _: <WpViewport as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

/// The portal returns the whole desktop; keep the part showing `output`.
fn crop_to_output(img: Pixmap, outputs: &OutputState, output: &wl_output::WlOutput) -> Pixmap {
    let rects: Vec<(i32, i32, i32, i32)> = outputs
        .outputs()
        .filter_map(|o| outputs.info(&o))
        .filter_map(|i| Some((i.logical_position?.0, i.logical_position?.1, i.logical_size?.0, i.logical_size?.1)))
        .collect();
    let Some(me) = outputs.info(output) else { return img };
    let (Some((x, y)), Some((w, h))) = (me.logical_position, me.logical_size) else { return img };
    if rects.len() < 2 {
        return img;
    }
    let minx = rects.iter().map(|r| r.0).min().unwrap();
    let miny = rects.iter().map(|r| r.1).min().unwrap();
    let maxx = rects.iter().map(|r| r.0 + r.2).max().unwrap();
    let s = img.width() as f32 / (maxx - minx).max(1) as f32;
    let (cx, cy) = (((x - minx) as f32 * s) as u32, ((y - miny) as f32 * s) as u32);
    let cw = ((w as f32 * s) as u32).min(img.width().saturating_sub(cx));
    let ch = ((h as f32 * s) as u32).min(img.height().saturating_sub(cy));
    let Some(mut out) = Pixmap::new(cw, ch) else { return img };
    let (iw, src) = (img.width() as usize, img.data());
    for row in 0..ch as usize {
        let s0 = ((cy as usize + row) * iw + cx as usize) * 4;
        out.data_mut()[row * cw as usize * 4..(row + 1) * cw as usize * 4].copy_from_slice(&src[s0..s0 + cw as usize * 4]);
    }
    out
}

impl SeatHandler for App {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
    fn new_capability(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat, cap: Capability) {
        if cap == Capability::Keyboard && self.keyboard.is_none() {
            self.keyboard = self
                .seat_state
                .get_keyboard_with_repeat(qh, &seat, None, self.loop_handle.clone(), Box::new(|app: &mut App, _, ev| app.key_repeat(ev)))
                .ok();
        }
        if cap == Capability::Pointer && self.pointer.is_none() {
            let surface = self.compositor.create_surface(qh);
            self.pointer = self
                .seat_state
                .get_pointer_with_theme(qh, &seat, self.shm.wl_shm(), surface, ThemeSpec::default())
                .ok();
        }
    }
    fn remove_capability(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat, _: Capability) {}
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl KeyboardHandler for App {
    fn enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &wl_surface::WlSurface, _: u32, _: &[u32], _: &[Keysym]) {}
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &wl_surface::WlSurface, _: u32) {}
    fn press_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, ev: KeyEvent) {
        self.key(ev);
    }
    fn repeat_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, ev: KeyEvent) {
        self.key_repeat(ev);
    }
    fn release_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, _: KeyEvent) {}
    fn update_modifiers(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, m: Modifiers, _: RawModifiers, _: u32) {
        self.mods = m;
        if self.cur.is_some() {
            self.redraw(); // shift snapping changes the live shape
        }
    }
}

impl PointerHandler for App {
    fn pointer_frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_pointer::WlPointer, events: &[PointerEvent]) {
        for ev in events {
            let p = (ev.position.0 as f32 * self.k, ev.position.1 as f32 * self.k);
            match ev.kind {
                PointerEventKind::Enter { .. } => {
                    if let Some(ptr) = &self.pointer {
                        let _ = ptr.set_cursor(&self.conn, self.cursor);
                    }
                    self.motion(p);
                }
                PointerEventKind::Leave { .. } => {}
                PointerEventKind::Motion { .. } => self.motion(p),
                PointerEventKind::Press { button, .. } => self.press(button, p),
                PointerEventKind::Release { button, .. } => self.release(button, p),
                PointerEventKind::Axis { vertical, .. } => self.scroll(vertical.absolute),
            }
        }
    }
}

impl ShmHandler for App {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl Dispatch<ZwlrScreencopyManagerV1, ()> for App {
    fn event(_: &mut Self, _: &ZwlrScreencopyManagerV1, _: <ZwlrScreencopyManagerV1 as Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<ZwlrScreencopyFrameV1, ()> for App {
    fn event(app: &mut Self, frame: &ZwlrScreencopyFrameV1, ev: zwlr_screencopy_frame_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        use zwlr_screencopy_frame_v1::Event;
        match ev {
            Event::Buffer { format: WEnum::Value(f), width, height, stride } => {
                // prefer the first shm format offered
                if app.cap.fmt.is_none() {
                    app.cap.fmt = Some((f, width, height, stride));
                }
                if frame.version() < 3 {
                    app.copy_frame(frame);
                }
            }
            Event::BufferDone => app.copy_frame(frame),
            Event::Flags { flags: WEnum::Value(f) } => {
                app.cap.y_invert = f.contains(zwlr_screencopy_frame_v1::Flags::YInvert);
            }
            Event::Ready { .. } => {
                app.cap.done = true;
                frame.destroy();
            }
            Event::Failed => app.cap.failed = true,
            _ => {}
        }
    }
}

impl App {
    fn copy_frame(&mut self, frame: &ZwlrScreencopyFrameV1) {
        let Some((fmt, w, h, stride)) = self.cap.fmt else {
            self.cap.failed = true;
            return;
        };
        if self.cap.buffer.is_some() {
            return;
        }
        let pool = self.pool.as_mut().unwrap();
        match pool.create_buffer(w as i32, h as i32, stride as i32, fmt) {
            Ok((buf, _)) => {
                frame.copy(buf.wl_buffer());
                self.cap.buffer = Some(buf);
            }
            Err(_) => self.cap.failed = true,
        }
    }
}

delegate_compositor!(App);
delegate_output!(App);
delegate_shm!(App);
delegate_seat!(App);
delegate_keyboard!(App);
delegate_pointer!(App);
delegate_layer!(App);
delegate_xdg_shell!(App);
delegate_xdg_window!(App);
delegate_activation!(App);
delegate_registry!(App);

impl ProvidesRegistryState for App {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}
