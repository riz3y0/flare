# flare

Fast screenshot + annotation tool for Wayland (niri / wlroots). Captures with
wlr-screencopy in-process, draws on a layer-shell overlay with tiny-skia (CPU, shm),
so the frozen screen is up in ~30-50 ms.

    flare        select + annotate
    flare full   save + copy the focused output, no UI

Saves to `~/Pictures/Screenshots`, copies with `wl-copy`. Colours follow Vesper's
`~/.local/state/vesper/colors.json`.

## Keys

| | |
|---|---|
| drag / click | select area / snap to window under cursor (click empty = full output) |
| V P L A R E M T N B | select, pencil, line, arrow, rectangle, ellipse, marker, text, counter, pixelate |
| scroll, `[` `]` | thickness |
| right-drag | colour wheel; `1`-`7` pick colour |
| F | filled rectangles/ellipses |
| Shift while drawing | 45° lines, squares/circles |
| arrows (Shift: 10px) | nudge selection |
| Space | copy + save (whole output if nothing selected) |
| Enter / double-click | copy + save |
| Ctrl+C / Ctrl+S | copy / save |
| Ctrl+Z / Ctrl+Shift+Z | undo / redo |
| Ctrl+A | select all |
| Esc | cancel text / close |

`FLARE_DEBUG=1` prints startup timing and detected windows. niri does not expose
tiled windows' positions, so flare lays the columns out itself and picks the scroll
offset whose window edges match the frozen frame.
