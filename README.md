# flare

A fast screenshot and annotation tool for Wayland. Press a key, and the frozen
screen is up in ~30–50 ms: drag an area (or click a window), draw on it, then press
Space to copy it and save it.

flare captures the screen itself (wlr-screencopy) and draws on a layer-shell overlay
on the CPU with [tiny-skia](https://github.com/RazrFalcon/tiny-skia). No GTK, no Qt, no
GPU context, no portal round-trip. One ~1.7 MB binary.

## Features

- Select by dragging, or click a window to snap to it (niri; floating windows elsewhere);
  click empty space for the whole screen. Resize with handles, nudge with arrow keys.
- Tools: pencil, line, arrow, rectangle, ellipse, marker, text, numbered counters, pixelate
- Colour wheel on right-drag, thickness on the scroll wheel, filled shapes, undo/redo
- Animated toolbar, smooth window-snap and selection transitions, size label
- Copies PNG to the clipboard (`wl-copy`), saves to `~/Pictures/Screenshots`, notifies

## Requirements

A wlroots-style compositor with **wlr-screencopy** and **wlr-layer-shell**: niri, Sway,
Hyprland, river, Wayfire, labwc… GNOME and KDE are not supported (no wlr-screencopy).

Runtime: `libxkbcommon`, `wl-clipboard` (for copying), optionally `notify-send`.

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

`flare` opens the editor; `flare full` saves and copies the focused output instantly.

## Keys

| Key | Action |
|---|---|
| drag / click | select an area / snap to the window under the cursor (empty = full screen) |
| **Space** | copy + save (whole screen if nothing is selected) |
| Enter / double-click | copy + save |
| Ctrl+C / Ctrl+S | copy only / save only |
| V P L A R E M T N B | select, pencil, line, arrow, rectangle, ellipse, marker, text, counter, pixelate |
| scroll, `[` `]` | thickness |
| right-drag, `1`–`7` | colour |
| F | filled rectangles / ellipses |
| Shift while drawing | 45° lines, squares, circles |
| arrows (Shift: ×10) | move the selection |
| Ctrl+Z / Ctrl+Shift+Z | undo / redo |
| Ctrl+A | select everything |
| Esc | cancel text / close |

## Theme

Colours come from `~/.config/flare/colors.json` (all keys optional, `#rrggbb`):

```json
{ "accent": "#a1cafd", "onAccent": "#003259", "surface": "#171b21",
  "highest": "#3a3f48", "text": "#e1e2e8", "outline": "#5d6168" }
```

The UI font is Inter SemiBold if installed, otherwise whatever fontconfig picks for
`sans:semibold`.

## Notes

- niri's IPC does not report where tiled windows sit on screen, so flare lays the
  columns out itself and picks the scroll offset whose window edges match the frozen
  frame. If a snap looks off, just drag instead.
- `FLARE_DEBUG=1 flare` prints startup timing and the detected windows.
- Integer output scales are handled; fractional scaling is not yet.

## License

MIT
