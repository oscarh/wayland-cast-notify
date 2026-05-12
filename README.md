# wayland-cast-notify

A small Wayland daemon that draws a coloured border (and optional label) around
the screen currently being captured by a screencast — Teams, Zoom, OBS, browser
`getDisplayMedia`, anything that goes through `xdg-desktop-portal`.

Targets Wayland compositors that implement `wlr-layer-shell-unstable-v1` —
wlroots-based (Sway, Hyprland, Wayfire, river, labwc, dwl, …), plus KWin
(Plasma) and COSMIC. **Does not work on GNOME**, which has explicitly chosen
not to implement layer-shell.

## What it does

When a screencast starts, `wayland-cast-notify` creates a `wlr-layer-shell`
overlay on the `overlay` layer of the captured output, with the input region
empty (click-through). It paints a transparent fill with a coloured border
and an optional warning label. When the screencast ends, the overlay is
destroyed.

The border is visible both locally and in the cast stream — there is no
Wayland protocol today that lets a client mark a surface as excluded from
screen capture (see [Background](#background-on-hiding-from-capture)), so a
"locally only" border is not implementable. Having the border show up in the
cast is actually a reasonable signal to viewers too: they can see that you
can see you're sharing.

## How it detects screencasts

Two watchers run in parallel and the daemon combines their information:

1. **DBus monitor of `org.freedesktop.portal.Request.Response`** — every
   screencast goes through `xdg-desktop-portal` (any backend: `-wlr`, `-kde`,
   `-hyprland`, …), and the portal's `Start` response carries a `streams`
   dict with `(node_id, position, size, source_type)` per captured target.
   This is what tells the daemon "a screencast is happening, here's what
   it's pointed at."
2. **PipeWire registry** — watches the lifecycle of video stream nodes,
   tracking when the screencast actually goes away. The daemon does not
   hard-code any portal-backend names; PipeWire is just the lifecycle source.
   Non-screencast video sources (webcams, virtual cams) appear here too but
   are silently ignored because the portal never mentions them.

The daemon matches the portal's `position`+`size` against each `wl_output`'s
`logical_position`+`logical_size` to find which output is being captured, and
draws the overlay only on that one.

The DBus signal is addressed to the requesting client (Slack, Brave, etc.),
not broadcast, so the daemon uses `org.freedesktop.DBus.Monitoring.BecomeMonitor`
to receive directed signals. Same-user processes can do this without special
privileges. If `BecomeMonitor` fails the daemon logs a warning and stays
inert — without portal info there is nothing meaningful to react to.

`source_type` distinguishes Monitor (1), Window (2) and Virtual (4) sources.
Today only Monitor matches against an output exactly; Window/Virtual streams
fall back to drawing on every output (they will get tighter handling once
window/region capture becomes available upstream).

## Detection coverage

| Source | Detected? | Notes |
|---|---|---|
| Slack / Zoom / native screen share | yes | portal → PipeWire stream |
| Browser "Entire Screen" | yes | portal → PipeWire |
| Browser "Window" share | yes | portal monitor capture + browser-side crop |
| **Chromium tab share** (Brave / Chrome / Edge) | **no** | tabs are captured directly from Chromium's internal compositor (`WebContentsCaptureMachine`) — the capture never touches the portal, so there is no system-level event to react to |
| Firefox in-browser tab capture | likely no | analogous internal path |

The tab-share gap is **unfixable from outside the browser**: there is no
Wayland or DBus event when Chromium captures one of its own tabs, because the
pixels come from inside the browser process. The only indicator is the
browser's own UI (e.g. Brave's red ring around the shared tab).

## Capture-target model

The daemon's core abstraction is `CaptureTarget { output_name, rect, label }`.
The `Resolver` keeps PipeWire stream state + portal stream selections + known
outputs in sync, and produces a `CaptureTarget` for every stream that the
portal has confirmed. `main.rs` diffs that list against currently-shown
overlays and creates / destroys layer surfaces accordingly.

For a confirmed stream the resolver:

1. **Matches by portal rect** — for `source_type == Monitor`, find the output
   whose `logical_position` + `logical_size` matches exactly.
2. **Falls back to all outputs** — for `source_type == Window` / `Virtual`
   (rect is a sub-region, not implemented yet) or any case where the rect
   doesn't match an output exactly. Honest fallback; the user still gets the
   warning.

The drawing code already handles arbitrary rects within an output, so when
Window / Virtual support lands upstream it's a resolver-only change — add a
new branch to `match_portal`.

## Requirements

- A Wayland compositor implementing `wlr-layer-shell-unstable-v1` (see top of
  README for the list).
- PipeWire.
- An `xdg-desktop-portal` backend appropriate for your compositor
  (`xdg-desktop-portal-wlr` for wlroots, `-kde` for KDE, etc.).
- Rust 1.75+ to build.

## Build

System packages (Debian / Ubuntu):

```sh
sudo apt install \
    clang \
    libfontconfig1-dev \
    libpipewire-0.3-dev \
    libwayland-dev \
    libxkbcommon-dev \
    pkg-config
```

Then:

```sh
cargo build --release
install -m 755 target/release/wayland-cast-notify ~/.local/bin/
```

## Configure

Optional. With no config file you get just a red 4px border and no warning
label — the rationale being that the label would appear in the cast anyway
(see [Background](#background-on-hiding-from-capture)), so it's not on by
default.

The full schema with defaults:

```toml
[border]
color = "#FF0000"
thickness = 4

[message]
text = ""                 # empty = no label
position = "top"          # top | bottom | top-left | top-right | bottom-left | bottom-right
font_size = 18
font_color = "#FFFFFF"
background = "#FF0000"
```

Create `~/.config/wayland-cast-notify.conf` and override only the keys you
care about — anything omitted uses the default.

`examples/wayland-cast-notify.conf` is a sample with the label enabled.

## Autostart

Tie the daemon's lifetime to your compositor session. For Sway, add to
`~/.config/sway/config`:

```
exec ~/.local/bin/wayland-cast-notify
```

For Hyprland (`~/.config/hypr/hyprland.conf`):

```
exec-once = ~/.local/bin/wayland-cast-notify
```

For other compositors, use whatever startup mechanism they provide.

## Logs

Logs go to stderr. Set `RUST_LOG=wayland_cast_notify=debug` for verbose
output. At `info` you get a one-liner per screencast lifecycle event
(`screencast confirmed by portal`, `overlay created`, `screencast stream
removed`).

## Background on hiding from capture

The original goal was a border visible to the user but absent from the cast.
There is no portable way to do this today:

- `wlr-screencopy-unstable-v1` and its successors
  (`ext-image-capture-source-v1` / `ext-image-copy-capture-v1`) have no
  client-side exclusion request.
- Hyprland, KWin (Plasma 6.6+), and niri have user-side rules to exclude a
  surface, but each replaces the surface with a black rectangle covering its
  bounding box — for a full-screen border surface that means a fully black
  cast, not a clean cast with a missing border.
- Achieving "re-composite without this surface" semantics would need either a
  wlroots / KWin patch or a new Wayland protocol; neither exists yet.

So `wayland-cast-notify` shows the border in the cast and is up-front about
it.

## License

MIT — see [LICENSE](LICENSE).
