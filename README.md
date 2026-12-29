# flare

A fast screenshot and annotation tool for Wayland. Press a key, and the frozen
screen is up in ~30–50 ms: drag an area (or click a window), draw on it, then press
Space to copy it and save it.

flare captures the screen itself (wlr-screencopy) and draws on a layer-shell overlay
on the CPU with [tiny-skia](https://github.com/RazrFalcon/tiny-skia). No GTK, no Qt, no
GPU context, no portal round-trip. One ~5.4 MB binary, fonts included.

## Features

- Works on niri, Sway, Hyprland and other wlroots compositors, **GNOME** and **KDE Plasma**
- Select by dragging, or click a window to snap to it (niri and KDE Plasma 6);
  click empty space for the whole screen. Resize with handles, nudge with arrow keys.
- Tools: pencil, marker, line, arrow, measure, rectangle, ellipse, highlight box, text,
  callout, numbered counters, pixelate, blur, spotlight
- Attach images: pick files from the toolbar, or paste a copied picture or file; move,
  resize and layer them like anything else you draw
- Everything you draw stays editable: click it to select, drag to move, drag handles to
  reshape, scroll to resize, right-click for colour, size, style, duplicate, layering
- Lines and arrows bend: drag the handle in the middle
- Text: 20 fonts, multi-line, caret editing, paste, three styles (plain, outline, label),
  double-click to edit again
- Right-click menu with colours, sizes and every action; undo/redo for everything
- Animated toolbar, smooth window-snap and selection transitions, size label
- Copies PNG to the clipboard (`wl-copy`), saves to `~/Pictures/Screenshots`, notifies
- Uploads and copies the link: nest.rip, Catbox, Zipline or any host with a ShareX file (`.sxcu`)

## Requirements

Any Wayland desktop:

| Desktop | Capture | Overlay | Open time |
|---|---|---|---|
| niri, Sway, Hyprland, river, Wayfire, labwc… | wlr-screencopy | layer-shell | ~30–50 ms |
| KDE Plasma | xdg-desktop-portal | layer-shell | ~0.5–0.7 s |
| GNOME | xdg-desktop-portal | fullscreen window | ~0.5–0.7 s |

GNOME and KDE don't allow direct screen capture, so flare asks the screenshot portal,
which is slower because the desktop encodes a PNG first. Both ship the portal by default.
GNOME may ask once whether flare may take screenshots.

Runtime: `libxkbcommon`, `wl-clipboard` (for copying), optionally `notify-send` and
`curl` (for uploading).

## Install

Prebuilt binary (x86_64 / aarch64) into `~/.local/bin`:

```sh
curl -fsSL https://raw.githubusercontent.com/riz3y0/flare/main/install.sh | sh
```

Or download a tarball from [Releases](https://github.com/riz3y0/flare/releases), or build:

```sh
cargo install --git https://github.com/riz3y0/flare
```

(Building needs Rust, `pkg-config` and the libxkbcommon headers, e.g. `libxkbcommon-dev`.)

## Bind it

```kdl
// niri: ~/.config/niri/config.kdl, inside binds { }
Mod+Shift+S { spawn "flare"; }
Print       { spawn "flare" "full"; }
```

```ini
# Hyprland
bind = SUPER SHIFT, S, exec, flare
bind = , Print, exec, flare full
```

```
# Sway
bindsym $mod+Shift+s exec flare
bindsym Print exec flare full
```

**GNOME:** Settings → Keyboard → View and Customize Shortcuts → Custom Shortcuts → `+`,
command `flare` (and another with `flare full`). To use Print, first remove it from
Screenshots → "Take a screenshot interactively".

**KDE Plasma:** System Settings → Keyboard → Shortcuts → Add New → Command or Script,
command `flare`.

`flare` opens the editor; `flare full` saves and copies the focused output instantly.

## Keys

| Key | Action |
|---|---|
| drag / click | select an area / snap to the window under the cursor (empty = full screen) |
| **Space** | copy + save (whole screen if nothing is selected) |
| Enter / double-click | copy + save |
| Ctrl+C / Ctrl+S | copy only / save only |
| Ctrl+U | upload and copy the link (see [Uploading](#uploading)) |
| right-click | menu: colours, sizes, shape actions, copy/save/upload |
| V P M L A U | select & move, pencil, marker, line, arrow, measure |
| R E H T C N | rectangle, ellipse, highlight box, text, callout, counter |
| B G S | pixelate, blur, spotlight |
| I, Ctrl+V | attach an image from a file / from the clipboard |
| Ctrl+F (Shift: back) | next font for the selected text, else for new text |
| scroll, `[` `]` | size of the selected element, else of the next one |
| `1`–`7` | colour (also recolours the selected element) |
| F | fill the selected rectangle/ellipse (or new ones) |
| Shift while drawing | 45° lines, squares, circles |
| Del, Ctrl+D | delete / duplicate the selected element |
| PgUp / PgDn | bring to front / send to back |
| arrows (Shift: ×10) | nudge the selected element, else the capture area |
| Ctrl+Z / Ctrl+Y | undo / redo |
| Ctrl+A | select everything |
| Esc | deselect, then close |

While typing: Shift+Enter new line, Tab text style, Ctrl+F font, Ctrl+V paste,
Ctrl+Backspace delete word, Enter done, Esc cancel. With the Text tool, click existing
text to edit it.

## Uploading

Press Ctrl+U or the toolbar's upload button. The first time, a page opens in your browser to
connect a host, and the screenshot uploads as soon as you have:

| Host | What you need |
|---|---|
| [nest.rip](https://nest.rip) | log in there and paste your API key |
| [Catbox](https://catbox.moe) | nothing (or your userhash) |
| [Zipline](https://zipline.diced.sh) v4 | your server's address, username and password |
| any other | the ShareX file (`.sxcu`) your host offers |

The link lands on the clipboard; if the upload fails, the screenshot is saved to
`~/Pictures/Screenshots` instead. To switch hosts, run `flare setup`.

The connection is stored in `~/.config/flare/uploader.sxcu`. It contains your key, so don't
share it. No `.sxcu` from your host? Write one:

```json
{ "Version": "17.0.0", "RequestMethod": "POST",
  "RequestURL": "https://example.com/upload",
  "Headers": { "Authorization": "YOUR_KEY" },
  "Body": "MultipartFormData", "FileFormName": "file",
  "URL": "{json:data.link}" }
```

Supported: `MultipartFormData` and `Binary` bodies, and the `{json:…}`, `{response}`,
`{filename}`, `{base64:…}` and `{random:…}` syntax (also as `$json:…$` in old files).

## Theme

Colours come from `~/.config/flare/colors.json` (all keys optional, `#rrggbb`):

```json
{ "accent": "#a1cafd", "onAccent": "#003259", "surface": "#171b21",
  "highest": "#3a3f48", "text": "#e1e2e8", "outline": "#5d6168" }
```

The UI font, also the "Default" text font, is Inter SemiBold if installed, otherwise
whatever fontconfig picks for `sans:semibold`. The other 19 text fonts are built in; their
licences are in [`assets/fonts`](assets/fonts).

## Notes

- niri's IPC does not report where tiled windows sit on screen, so flare lays the
  columns out itself and picks the scroll offset whose window edges match the frozen
  frame. If a snap looks off, just drag instead.
- `FLARE_DEBUG=1 flare` prints the capture/overlay path, startup timing and detected windows.
- Multiple monitors: flare opens on niri's or KWin's focused output, on GNOME the first
  one; set `FLARE_OUTPUT=DP-1` to choose. `FLARE_BACKEND=portal` and `FLARE_WINDOW=xdg`
  force the GNOME-style paths anywhere.
- Fractional scaling is handled through wp_viewporter.

## License

MIT
