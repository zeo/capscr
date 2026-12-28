# platform limits

where capscr behaves differently on Linux than on Windows, why, and what would
have to change upstream to fix it. some of these are already solved on newer
compositors or by the bundled GNOME extension.

run `capscr --wayland-diag` on a Linux session to see which of them apply to that
machine.

## HDR-preserved capture (Windows and GNOME 50+)

Windows captures HDR displays through Windows.Graphics.Capture in FP16 and
tonemaps to SDR (or writes an HDR-preserved PNG). On GNOME 50
(March 2026) and later, while a shared monitor is in HDR mode, Mutter's
screencast PipeWire stream advertises 10-bit and FP16 formats with BT.2020+PQ
colorimetry. capscr pulls a one-shot 10-bit PQ frame off that stream for
fullscreen captures on GNOME (`src/capture/pipewire_stream.rs`,
`grab_hdr10_frame`) and runs it through the same tonemap and cICP-PNG
pipeline as Windows.

Other Linux desktops can't do this yet:

- KWin's `org.kde.KWin.ScreenShot2` returns 8-bit `QImage` frames with no
  colour metadata (checked against KWin 6.7.2), the screencast plugin pins
  its formats to 8-bit, and KDE declined `ext-image-copy-capture` ([bug
  513785], "resolved intentional", portals-first policy).
- wlroots compositors (sway 1.11+, Hyprland 0.54+) hand out the output's
  native 10-bit buffer over `ext-image-copy-capture`, but the protocol
  carries no colorimetry, so the pixels can't be trusted as PQ; the
  `wp_image_description_reference` groundwork for fixing that shipped in
  wayland-protocols 1.47 and the capture-side addition hasn't.

`capscr --wayland-diag` reports each output's colour signal and per-source
format depth, and its verdict line says which of these cases the session is
in.

Fixed on KDE when KWin's capture paths gain >8-bit formats.
Fixed on wlroots when ext-image-copy-capture gains colour metadata.

## GNOME window picking (solved by the companion extension)

On X11, KDE, and wlroots, clicking a window in capscr's own overlay picks it.
Mutter gives ordinary apps no window list or per-window capture API, so plain
GNOME routes window-mode capture through the screenshot portal's interactive
mode: GNOME draws its own picker, capscr receives the chosen pixels.

The bundled companion extension (`linux/gnome-extension`, installable from
Settings → general on a GNOME session) solves this. It runs inside the shell,
where it can read the window list, stacking order and window contents, and passes
capscr the same window rects and per-window pixels KWin's ScreenShot2 provides.
With it active, window mode uses capscr's own overlay. It answers only the
program that `capscr.desktop` starts, so other apps in the session can't use it
to read windows. A build started from elsewhere is refused.

Fixed without the extension when Mutter offers a supported
window-enumeration or window-capture API to unsandboxed clients.

## GNOME keep-above (solved by the companion extension)

The recording bar and pinned screenshots stay above other windows, including
fullscreen ones, on X11 (always-on-top), KDE (plasma-shell / KWin scripting),
and wlroots (layer-shell overlay). Mutter exposes no layer-shell to regular
clients and ignores client positioning entirely, so on plain GNOME these fall
back to a normal window: visible, but wherever Mutter puts it and not
guaranteed above a fullscreen surface.

The companion extension sets keep-above (Mutter stacks
those in a layer above fullscreen windows) and moves the bar and pins to the
spots capscr asks for.

Fixed without the extension when Mutter supports layer-shell for applications,
which upstream has long declined.

## recording bar visible in an everything-covering recording (solved on Plasma 6.7+)

Windows excludes the recording control bar from capture outright
(`SetWindowDisplayAffinity` with `WDA_EXCLUDEFROMCAPTURE`). Plasma 6.7 has
an equivalent, a per-window `excludeFromCapture` property
that KWin honours in screenshots and screencasts alike (6.6 introduced it for
screencasts only). capscr sets it on the bar through a KWin script, so on
Plasma 6.7+ the bar sits inside the region without appearing in the frames, as on
Windows.

Other desktops have no usable equivalent. Mutter has nothing comparable. Hyprland 0.50's
`no_screen_share` rule censors the window to a black box rather than removing
it, which looks worse in a recording than the bar itself, so capscr doesn't
use it. On those desktops (and X11, where root-window capture reads final
composited pixels) the bar keeps to the outside placement: below, above, or
beside the region, spilling onto a second monitor when the region fills the
first, inside it only when the region covers every monitor.

Fixed elsewhere when the `ext-surface-capture-control` protocol
proposal (wayland-protocols MR 450) or an equivalent lands in the remaining
compositors.

Related: KWin ≥ 6.6.1 hides all of a caller's windows from its own
ScreenShot2 grabs by default, which would silently drop pinned screenshots
from user captures. They are ordinary windows on Windows and belong in the
shot. capscr passes `hide-caller-windows: false` and excludes only the bar.

## GNOME system tray (solved by the companion extension)

capscr runs from the tray. GNOME ships no StatusNotifier host by default, so the
tray icon only appears if the user installs the AppIndicator extension. The
companion extension adds its own top-bar button carrying the capture menu. It
is not a StatusNotifier host, because that would conflict with the AppIndicator
extension over the watcher name. Without
either extension, capscr detects the missing host at startup and surfaces its
hub with a one-time explanation; global hotkeys, the desktop-file capture
actions, and relaunching to reopen the hub all keep it reachable.

Fixed without an extension when GNOME ships a StatusNotifier host.

## same result, different implementation

- pixel source: Windows uses WGC/DXGI/GDI; Linux picks per compositor
  (KWin ScreenShot2, `ext-image-copy-capture`, wlr-screencopy, or the
  portal), ordered at runtime by `src/capture/wayland_chain.rs`.
- recording audio: WASAPI loopback on Windows, the PulseAudio/PipeWire
  monitor on Linux.
- global hotkeys: a low-level hook on Windows; X11 grabs, the
  GlobalShortcuts portal, or opt-in evdev on Linux.
- credential vault: DPAPI on Windows, the freedesktop Secret Service on
  Linux.
- OCR: the built-in Windows OCR engine, `tesseract` on Linux.
- native menu theming: Windows needs a nudge to render the tray and
  context menus dark (`win_darkmode.rs`); Linux desktop menus follow the system
  theme on their own.

[bug 513785]: https://bugs.kde.org/show_bug.cgi?id=513785
