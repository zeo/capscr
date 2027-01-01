# changelog

format follows [keep-a-changelog](https://keepachangelog.com/en/1.1.0/) loosely. dates are release-tag dates.

## [0.7.2] - 2027-01-02

### security
- zbus 5.19.3 and zvariant 5.15.2, for RUSTSEC-2026-0724, RUSTSEC-2026-0740, RUSTSEC-2026-0741 and RUSTSEC-2026-0752
- linux: the kde script that places the recording bar is a private file under a random name, and the gnome extension answers only capscr
- linux: the screencast restore token is readable by its owner only
- a plugin's fetch pattern must start with the host it reaches, and a hook that waited for a fetch gets only the rest of its time

### fixed
- windows: the capture hotkey works while a game or a build keeps the cpu full. windows could skip it, or the selector opened seconds late; capscr now runs at high priority from the press until the picture is taken
- windows: a hotkey press the keyboard hook misses still opens the selector, and win+l no longer leaves capscr thinking win is held
- windows: holding the hotkey down no longer closes the selector it opened
- the hub shows all of its contents again when it is reopened from the tray or after a capture
- linux: region, window and fullscreen captures work again on x11; in 0.7.1 the selector closed itself
- linux: alt, shift and ctrl work while they are held in the region selector
- linux: a copy on x11 stays on the clipboard when no clipboard manager runs
- searching or filtering the history keeps the thumbnails, and ctrl+wheel in the editor zooms around the pointer
- deleting or editing a capture removes its old thumbnail; thumbnails of captures deleted elsewhere go at launch once there are more than 1000

### changed
- drawing, moving shapes, cropping and pixelating in the editor follow the pointer on 4k captures
- the history holds only the thumbnails near the view in memory. tile buttons no longer fade out
- linux: the x11 region selector opens in about a third of the time, and the alt loupe comes up at once
- an upload that is also kept in the history as png is encoded once

## [0.7.1] - 2026-12-27

### security
- wasmtime 50.0.5, for RUSTSEC-2026-0691, RUSTSEC-2026-0692 and RUSTSEC-2026-0693. capscr doesn't build the features they affect

### fixed
- a capture or export that fails partway keeps what did succeed
- mp4 recordings no longer lose the first moments of movement after the screen stood still
- hub shortcuts stay out of open dialogs, and recording bar shortcuts stay off focused controls
- the editor keeps a drag with the pointer that started it, and export messages with the capture they belong to
- pinned image controls work from the keyboard
- an empty history shows the capture shortcuts you set

### changed
- png saves and uploads compress repeated content and drop an unused alpha channel, so files are smaller with the same pixels; encoding takes a little longer
- gif recordings save in under half the time with the built-in encoder, and the temporary file holds only the pixels that changed
- windows: the area selector repaints only what a mouse move changes
- linux: x11 recordings read frames through shared memory
- history filename searches narrow the previous results as you type

## [0.7.0] - 2026-12-17

### fixed
- trimming an mp4 in history keeps system audio and microphone narration in both precise and fast mode
- the windows recording bar opens again; since 0.5.57 its webview failed to start because it was built with different browser arguments from the other windows
- windows: reopening the hub from the tray after closing it, or after a capture fired from the open hub, shows its contents again instead of a blank window

### changed
- windows crate 0.62
- the desktop host runs on ceri instead of tauri, on windows and linux: windows, tray, commands, events, dialogs and the single-instance check. linux overlays no longer need gtk
- captures, the editor, history thumbnails, gif recording and uploads release their pixel buffers as soon as they are done and copy rows in place instead of whole frames
- plugins are compiled once and mapped from a cache on later starts
- linux: the tray idles at about a third of the memory it used and no longer wakes 20 times a second on x11. hotkeys wait on the x server instead of polling it, the hub page isn't built until it's first opened, and memory a closed window freed goes back to the system
- linux: memory an image save, recording, upload or capture freed goes back to the system once it ends; one jxl capture left about 75 MB resident at tray idle, now about 13 MB

## [0.6.0] - 2026-11-12

### removed
- plain ftp upload. breaking: uploads set to ftp, globally or in a capture task, now go to sftp. the ftp host is copied over when sftp has none, a one-time notice says so at startup, and the stored ftp password is deleted. check the sftp settings in destinations before the next upload

### security
- russh 0.65.1, fixing RUSTSEC-2026-0492 and RUSTSEC-2026-0495 in sftp uploads
- sftp uploads refuse a host key they haven't seen before. the connection test in destinations shows the fingerprint and asks before trusting it
- the marketplace registry is signed; capscr refuses a registry whose signature doesn't verify and won't install a plugin that needs a newer capscr
- the upload address guard also blocks private addresses wrapped in nat64 and 6to4
- the windows ffmpeg download is pinned to the gyan.dev 9.0.2 build and checked against an embedded sha256, like the linux one
- only the backend changes the output folder: browse opens the native picker and a typed path asks for confirmation
- the unused fs and notification plugins and their permissions are gone
- a plugin hook gets at most 2 seconds
- SECURITY.md: report vulnerabilities privately through github

### added
- plugins can be upload destinations
- plugins reload in place after install, uninstall or toggle, and each plugin gets a settings page built from its manifest
- plugins can opt into a json payload with capture details and delete links
- uploads are recorded per capture; history tags uploaded captures, copies the link and can delete the upload from imgur, s3 or sftp
- capture tasks run from the command line (`capscr --task=<id>`, `capscr --list-tasks`), the windows jump list and the gnome extension menu; settings show each task's id
- gif recordings can be trimmed, and mp4 clips export as gif
- microphone narration: record the default input and mix it with system audio
- the tray lists every upload destination

### fixed
- a filename template chrono can't format is rejected in settings instead of crashing the capture
- a config.toml that fails to load falls back to defaults with a notice naming the backup file
- gif, mp4, avif and jxl captures can be re-uploaded from history
- uploads and ocr no longer block the main thread
- failed plugin installs and failed saves clean up after themselves
- recorder threads stop when a recording is dropped, and the audio track is finished before muxing
- edits made while settings are saving are kept, and the hotkey status row updates when diagnostics load
- hdr10 captures convert from bt.2020 to bt.709 primaries before tonemapping
- hdr captures from a display rotated 180 degrees come out upright
- an hdr capture at a point on no output fails instead of grabbing the first output
- wayland monitor grabs on scaled displays are scaled to the logical size, so stitched and cropped captures line up
- a linux recording stops and keeps the file when the screen share ends
- pinned image windows can show, size, close and drag themselves
- the frozen-frame crop on a monitor left of the primary shrinks instead of shifting
- for recordings, "ask each time" reveals the file, as "open in editor" already did
- a hardware encoder whose trial encode hangs is skipped after 10 seconds instead of stalling every recording start
- shift-drag snaps to the same aspect ratios in every selector

### changed
- hdr tonemapping solves its curve once per frame instead of per bright pixel
- copying to the clipboard starts while the capture is still encoding
- settings that did nothing are gone

## [0.5.60] - 2026-11-11

### fixed
- the editor opens again: images load fitted to the window instead of hanging on "loading capture", and saving no longer fails with a tainted-canvas error
- editor saves no longer bake the selection outline into the image, and transparent pngs no longer smear when shapes move
- drags that leave the canvas keep going instead of committing early
- opening the editor no longer hangs when it restores its saved size
- uploading from the editor no longer hangs forever; a failed upload shows its error
- crop and pixelate areas dragged past the image edge are clipped to the image
- reopening a file in the editor right after saving it shows the saved pixels instead of a cached copy
- saving settings no longer undoes the one-time window growth
- number fields keep their right-click menu
- history tile dates no longer wrap onto a line with a stray dot, and a short last row of tiles no longer shows a grey block

### added
- editor shapes can be resized by their handles and restyled after drawing; text is re-edited by double-clicking it and can span several lines
- a custom color picker next to the editor swatches
- editor zoom: fit, 25% to 800%, ctrl+wheel at the cursor, ctrl+0 for fit and ctrl+1 for 100%
- ctrl+s saves and ctrl+c copies the edited image; the last tool, color, stroke and text size are remembered

### changed
- the editor toolbar is two rows: tools and actions on top, colors and tool settings below. every top-row button has the same shape, copy and upload are icon buttons, and the toolbar's close button is gone (use the titlebar or esc)
- the custom color swatch shows a spectrum until a custom color is picked
- crop, rotate and flip undo and redo along with the shapes, in one history
- saving keeps the editor open
- editor save, copy and upload send the image as raw bytes and run off the main thread, so other windows stay responsive during an upload
- the main window opens at 70% x 75% of the screen and the editor at 85% x 85%; existing windows grow once to that size, then keep whatever size you pick
- wider form fields, and settings tabs with several sections use two columns on wide windows
- right-clicking no longer shows the browser menu, except in text fields

## [0.5.57] - 2026-11-09

### security
- zip updated to 9.4, fixing RUSTSEC-2026-0367, -0368, -0369 and -0429 in the archive reader used by marketplace installs and the ffmpeg download
- wasmtime updated to 50.0, clearing its open advisories including the critical RUSTSEC-2026-0327 and -0379; building from source now needs Rust 1.97+
- rustls, rustls-webpki, quinn-proto, webpki-root-certs, zstd and crypto-bigint updated to patched releases, and the yanked async-executor, chacha20, clipboard-win and wnaf versions replaced
- vite, solid-js, seroval and postcss updated in the frontend so `npm audit` comes back clean

### added
- region recording on windows works like a screen recorder: the selection stays up as an armed frame you can drag, resize (shift keeps the aspect), nudge with the arrow keys or snap to a size preset, then REC starts it from a toolbar that never shows up in the frames
- recordings pause and resume from the toolbar or a new pause hotkey (unbound by default); paused time is cut from the gif or mp4 and doesn't count toward the max duration. linux gets the pause button on its rec bar
- the frame can be moved and resized mid-recording; the output keeps its starting size and the new area is scaled to fill it
- gif size presets (small, balanced, quality) plus advanced options: scale, max width, color count, dithering, per-frame palettes, changed-pixels-only frames, and an ffmpeg palettegen engine when ffmpeg is installed
- mp4 recordings can use nvidia nvenc, intel quick sync or amd amf; auto picks the first one that passes a trial encode, and regions outside the gpu encoder's size limits fall back to libx264
- a light theme next to the dark one, switched under settings > general > appearance
- a free memory when hidden option closes the main window's web view while it sits in the tray

### changed
- new dark look across the app, the toolbar, the editor and pins, with source sans 3 replacing hanken grotesk
- new app icon
- setup uses the new look and icon, and follows the windows light or dark setting
- gif saving and ffmpeg encodes run at below-normal priority so the rest of the desktop stays responsive
- windows region recording reuses one gdi capture surface for the whole recording instead of rebuilding it every frame

### fixed
- the history filter box no longer draws a second input frame inside the pill, and gets a focus ring
- task titles and the onboarding heading use the bundled medium weight instead of a synthesized bold
- a stop request sent while the recording overlay was still starting no longer gets lost

## [0.5.56] - 2026-09-09

### added
- the editor gains select/move/delete for committed shapes, a freehand pen, crop, rotate and flip (all undoable), shape fill, and adjustable pixelate strength. saving .bmp/.avif/.jxl is refused instead of writing mislabelled bytes, with copy/upload still exporting PNG
- tasks gain an annotate post-action: the shot opens in the editor without saving first, and saving there mints the capture (closing without saving discards it)
- the tray capture menu gains a region-into-editor entry, so a shot can go straight to annotating without a dedicated task
- settings exposes the global post-capture action as an after-capture choice for the titlebar quick captures

### fixed
- the global post-capture action speaks the same kebab-case as take_screenshot again, with every historical spelling still loading. titlebar quick captures were rejected by the backend
- save, copy and upload in the editor commit pending text first instead of silently dropping it
- staged annotation saves re-encode to the configured output format instead of writing mislabelled bytes
- pixelate renders in one read-modify-write pass instead of stalling on per-cell reads

## [0.5.55] - 2026-08-08

### changed
- the hub is restyled: bundled fonts, rounded chrome, reworked title and status bars, and settings fields that stack at narrow widths

### fixed
- binding a mouse side button no longer freezes hotkey capture or swallows the button release
- a task hotkey that fails mid-capture no longer leaves the selection overlay stuck
- the hub webview always connects directly, so a system proxy can't black-hole tauri.localhost
- replacing a stored upload password updates the existing vault entry instead of orphaning it, and destination connection tests probe the saved credentials correctly
- unsaved settings and task edits are guarded across tab switches, window close, and tray-driven config reloads

### security
- wasmtime updated to 47.0.3, fixing RUSTSEC-2026-0222 (stores could mix up type indices between engines); building from source now needs Rust 1.94+
- event-listener updated to 5.4.2, fixing RUSTSEC-2026-0221 (`StackSlot` let `!Send` tags cross thread boundaries), reached through the linux notification path
- nanoid updated to 3.3.18, fixing GHSA-2v37-7h3g-55p8 (a zero size hung `customAlphabet` and `customRandom`); it is a build-time postcss dependency and never ships in the bundle
- a hardening pass over runtime state, trust boundaries, marketplace fetching, and the release pipeline

## [0.5.54] - 2026-07-27

### fixed
- restored hub sizes are clamped to a DPI-aware 720 by 480 logical-pixel floor and the active monitor work area

## [0.5.53] - 2026-07-27

### fixed
- offline setup is signed after its payload is embedded

## [0.5.52] - 2026-07-27

### fixed
- Windows release checks validate the signed payload without depending on the runner's private certificate root

## [0.5.51] - 2026-07-26

### fixed
- Windows managed packages contain the signed application executable
- Windows releases stop producing MSI and legacy updater artifacts

## [0.5.50] - 2026-07-26

### fixed
- shared package signing invokes the project-local Tauri signer on clean runners

## [0.5.49] - 2026-07-26

### fixed
- shared package signing resolves release artifacts from the repository root

## [0.5.48] - 2026-07-26

### fixed
- shared installer packages use Capscr's existing updater signer, including legacy keys that the standalone pack tool cannot open

## [0.5.47] - 2026-07-26

### fixed
- the hub and editor now fit small high-DPI work areas, restore inside the active monitor, switch to compact navigation when narrow, and expose resize handles on every edge and corner

## [0.5.46] - 2026-07-26

### changed
- updates now use the shared signed installer; this release carries the one-time bridge from the existing MSI channel

### security
- updated the SSH transport to russh 0.62.4, which fixes the current remote denial-of-service advisories; RSA keys are disabled to avoid the unresolved timing side-channel in the Rust RSA implementation
- WebAssembly plugins now get a 64 MiB memory limit by default and can never request more than 256 MiB
- marketplace requests reject HTTPS downgrades, stop after five redirects, and enforce the registry response limit while reading
- plain FTP is disabled because it exposes credentials and captures in transit; existing FTP settings remain visible for migration to SFTP
- clipboard-only captures are no longer retained in history unless the user explicitly enables that setting
- opening a capture in its default Windows editor no longer passes the file path through `cmd.exe`

### fixed
- **fullscreen game capture on Wayland.** the wayland still chain now ends in a screencast source, so grabbing a fullscreen game no longer fails when the one-shot screenshot apis return an incomplete frame. this hits KWin on NVIDIA in particular, where a direct-scanned-out fullscreen buffer reads back empty through ScreenShot2 (and therefore through the screenshot portal too). screencast pulls the frame off a pipewire node instead, so it works where the cheaper sources give up. it stays the last resort behind kwin-screenshot2, ext-image-copy, wlr-screencopy, and the screenshot portal, and only trips a one-time source picker (the choice is remembered by restore token after that), so normal desktop captures keep taking the fast path with no prompt.

## [0.5.45] - 2026-07-18

### added
- linux support on x11 and wayland, as deb, rpm and appimage packages. all three update from inside the app
  - screenshots, history, uploads, the editor and pinning work as on windows. on gnome, window mode uses the portal's own picker
  - region gif and mp4 recording, with system audio from pulseaudio or pipewire
  - global hotkeys through x11, the wayland GlobalShortcuts portal, or an opt-in evdev fallback. the tray menu and `capscr --jump` work without them
  - wayland captures use KWin ScreenShot2, ext-image-copy-capture, wlr-screencopy or the screenshot portal, whichever the compositor offers. xwayland isn't required
  - upload credentials are kept in the system keyring, ocr uses tesseract, and the ffmpeg download is checked against a pinned sha256
  - `docs/platform-limits.md` lists what doesn't work on linux, and `capscr --wayland-diag` reports which limits apply to your session
- hdr capture on gnome 50+ for fullscreen captures of an hdr monitor, with the same tonemapping and optional hdr png as windows
- a gnome companion extension, installed from settings → general. it lets capscr pick windows in its own overlay, keeps the recording bar and pins above fullscreen windows, and adds a top-bar capture menu in place of the missing tray
- linux recordings show a blinking red frame around the recorded region, on x11, kde, wlroots compositors, and gnome with the extension
- on plasma 6.7+ the recording bar is left out of screenshots and recordings
- a "copy detected text (OCR)" post-action that puts a screenshot's text on the clipboard without saving a file
- each still-capture task can set its own capture delay. blank uses the global one
- ci runs the test suite and clippy on ubuntu as well as windows

### fixed
- the first frame of a linux recording no longer includes the region selector
- the hdr png post-action writes an hdr png again instead of falling back to sdr
- pinned screenshots show up in captures again on plasma 6.6.1+
- windows: the fallback used when gdi capture fails now picks the right monitor

## [0.5.43] - 2026-07-11

includes the changes from 0.5.41 and 0.5.42.

### security
- plugin network requests connect to the address that was checked instead of resolving the hostname again, which closes a dns-rebinding hole
- a wildcard in a plugin's fetch permission must follow a slash (`https://host/*`), so it can't match a look-alike domain such as `host.attacker.tld`
- the app's windows can load files only from capscr's own data folder instead of all of roaming appdata
- marketplace plugins that ask for permissions install disabled until you review and enable them in the plugins tab. plugins that ask for none are ready to use
- plugin zips are limited by their real unpacked size instead of the size they declare
- the downloaded ffmpeg is checked against its published sha256 before it runs
- ocr, trim, pin and drag-and-drop upload can open files only from the output and history folders
- fixed a small memory leak each time a plugin's memory grew

### fixed
- a missing or unknown field in `config.toml` no longer wipes every task and stored credential. defaults fill the gap and the file is repaired
- saving settings no longer turns global hotkeys back on after you disabled them
- switching the upload destination from the tray keeps unsaved edits in the hub
- the timer and stop bar no longer appear in full-height recordings
- releasing the mouse while holding shift commits the aspect-locked selection, and the saved area matches the last one drawn
- escape, arrow keys and enter reach the selection overlay even when another window had focus
- the magnifier stays on the monitor the cursor is on
- a selection starting at the top-left pixel of the desktop is accepted
- save, copy and upload in the editor stay disabled until the image loads, so an old image can't overwrite a newly opened file
- the capture count in the statusbar updates after each screenshot
- the update banner no longer covers the view's title
- numeric settings are clamped to their range when you leave the field
- fixed gdi and d3d handle leaks when a capture fails, and hdr capture recovers after an internal error

### changed
- the tasks view applies edits immediately, and deleting a task asks for confirmation
- history shows a still frame for clips and plays them on hover
- escape closes the trim dialog and pinned windows
- less idle work: the recording clock and the hdr warm-up run only when needed
- mp4 encoding no longer copies each frame when the size doesn't change
- capscr no longer adds itself to windows startup. turn it on in settings
- removed the ftp "use tls" checkbox and the `minimize_to_tray` setting, neither of which did anything

## [0.5.42] - 2026-07-11

### added
- a "region (last)" capture mode that captures your previous selection again. if there isn't one, it opens the region selector
- the plugins tab shows each plugin's permissions: clipboard, image read or modify, notifications, and allowed hosts

### changed
- the ftp destination no longer mentions ftps, which isn't implemented. use sftp for an encrypted transfer
- s3 endpoints starting with `http://` are refused, so credentials and images aren't sent unencrypted

### fixed
- quitting during an mp4 recording saves the clip instead of losing it, and reports a failed save
- uploads can't be redirected to an internal address, and connections use the address that was checked. marketplace and plugin downloads get the same protection
- plugins can't ask for `https://*`. each host has to be named
- the mouse cursor no longer has a dark halo in screenshots and recordings
- one bad value in `config.toml` no longer resets every setting. bad hdr values are clamped and malformed or duplicate hotkeys are unbound
- "capture saved" appears only once the file is written. a failed save shows an error and removes the empty file
- a recording cut short by a disk error, or saved without its audio, now says so
- temporary audio files are removed when an mp4 save fails
- captures in the history folder can be revealed in explorer and opened in the editor
- the custom http fields appear only when the custom destination is selected
- the task list no longer shows a hotkey that wasn't saved because another task uses it
- s3 can be chosen as a task's upload target
- pinned windows open and can be closed even if their image can't be loaded, and lowering the opacity no longer fades the controls
- with several hdr monitors, each capture uses its own monitor's sdr brightness, and an error in hdr capture no longer disables it until restart
- a non-ascii upload url no longer crashes the tray menu
- the empty-history hint shows the hotkeys you bound instead of the defaults
- updated dependencies with security advisories

## [0.5.41] - 2026-07-11

### added
- a new installer, `capscr-x.x.x-setup.exe`, wraps the signed msi. it supports `/S` for silent installs and `/uninstall`. the msi is still attached to releases, and in-app updates still use it

### fixed
- recordings no longer stop before the configured limit on large or busy regions. frames used to fill a 1 GB memory buffer, about 8 seconds of moving 1080p. gif frames now go to a temporary file, and mp4 is encoded while recording
- gif and mp4 playback speed stays within one frame of real time. 15 fps gifs ran about 11% fast, 60 fps gifs 20% slow, and mp4s could be up to a third too long
- system audio in mp4 recordings stays in sync after quiet stretches and no longer cuts the video short
- console windows no longer flash when capscr runs ffmpeg or opens a capture

### changed
- stopping an mp4 recording saves almost at once
- a recording that stops by itself says why: the time limit, the frame limit or low disk space
- system audio is captured only for mp4 recordings

## [0.5.40] - 2026-06-28

### fixed
- the text cursor and other monochrome cursors show up in screenshots and recordings

## [0.5.39] - 2026-06-25

### added
- offline ocr with the text recognition built into windows
- pin screenshots to the screen as borderless windows with adjustable opacity
- jpeg xl and avif output
- uploads to s3 and s3-compatible storage, with the keys encrypted by dpapi
- system audio in mp4 recordings

### changed
- the mouse wheel changes the magnifier's zoom
- arrow keys adjust the selection's edges, with shift, ctrl and ctrl+shift variants

## [0.5.38] - 2026-06-18

### added
- trim mp4 recordings from history. "precise" re-encodes for a frame-accurate cut, and "fast" copies the stream without re-encoding

### changed
- the global keyboard and mouse hooks run only while a shortcut needs them. by default there is no mouse hook
- copy, reveal, re-upload and delete in history confirm when they succeed

## [0.5.37] - 2026-06-13

### fixed
- capscr shows its own icon in explorer and the taskbar

## [0.5.36] - 2026-06-13

### added
- "show cursor" applies to gif and mp4 recordings as well as screenshots

### fixed
- the cursor is captured when the screen freezes and shown only if it was inside the selection. it used to land in the corner of region and window screenshots

## [0.5.35] - 2026-06-11

### fixed
- gif and mp4 recordings play at normal speed instead of too fast
- the red recording border no longer bleeds into recordings
- output folders on secondary drives are accepted. any writable local folder works

## [0.5.34] - 2026-06-11

### fixed
- the editor no longer opens as a blank white window that can't be closed

### changed
- gif and mp4 recordings can't be opened in the editor. clicking one in history shows the file in explorer, and recording tasks set to open the editor do the same

## [0.5.33] - 2026-06-10

### added
- a control bar with a timer and stop button while recording, placed outside the captured region

### fixed
- a blank white editor window that couldn't be closed
- copying a gif or mp4 puts the file on the clipboard instead of its path

## [0.5.32] - 2026-06-10

### performance
- hdr png encoding and tonemapping write less memory

## [0.5.31] - 2026-06-10

### performance
- region recording finds its monitor once at the start instead of on every frame
- hdr detection is cached for 2 seconds
- recordings use a 1 ms windows timer for steadier frame pacing

## [0.5.30] - 2026-06-10

### added
- ffmpeg is downloaded and set up when you start an mp4 recording without it

## [0.5.29] - 2026-06-10

### fixed
- mp4 recording finds ffmpeg next to the app or in its data folder, not only in the system PATH

## [0.5.28] - 2026-06-09

### added
- a first-launch prompt to set a screenshot shortcut if none is bound

### fixed
- the task name field no longer loses focus after each character
- capscr's windows have an icon in the taskbar

## [0.5.27] - 2026-06-09

### added
- mp4 (h.264) recording of a selected region
- in the region selector:
  - pressing the hotkey again cancels the selection
  - holding shift snaps to 1:1, 16:9, 16:10, 4:3 or 21:9
  - holding ctrl picks individual buttons, text boxes and panels inside a window
  - selections are rounded to even pixel sizes, which h.264 needs

## [0.5.26] - 2026-06-08

### fixed
- clippy warnings in the region gif encoder

## [0.5.25] - 2026-06-05

### changed
- the windows installer is now a standard msi instead of a custom nsis one, which had layout and icon problems

## [0.5.24] - 2026-06-05

### fixed
- mouse side buttons bound in capscr no longer also go back or forward in browsers

## [0.5.23] - 2026-06-05

### changed
- the plugins view loads only when you open its tab
- the installed plugins list no longer flashes "none installed" while loading

## [0.5.22] - 2026-06-04

### fixed
- clippy errors under rust 1.91 that blocked ci

## [0.5.21] - 2026-06-04

### security
- russh 0.60.3, fixing RUSTSEC-2026-0154 and RUSTSEC-2026-0153 in sftp uploads. it uses the `ring` crypto backend because `aws-lc-sys` doesn't build on the current msvc

## [0.5.20] - 2026-06-04

### added
- `CAPSCR_FAST_HDR=1` skips a wait of about 10 ms before hdr captures. it is off by default because some drivers may need the wait

## [0.5.19] - 2026-06-04

### changed
- keyboard focus is shown with a grey ring that matches the interface. it doesn't appear for mouse clicks

## [0.5.18] - 2026-06-04

### changed
- added regression tests for hdr tonemapping

## [0.5.17] - 2026-06-04

### performance
- removed leftover diagnostic logging that scanned the frame on every hdr capture. the output is unchanged

## [0.5.16] - 2026-06-04

### performance
- copying from history, copying or uploading an edited image, and saving a jpeg no longer duplicate the whole image first

## [0.5.15] - 2026-06-04

### performance
- copying a capture to the clipboard no longer duplicates the whole frame first, which saves tens of MB at 4k

## [0.5.14] - 2026-06-04

### changed
- the parallel-capture state resets even if a capture worker crashes

## [0.5.13] - 2026-06-04

### fixed
- a possible deadlock in hdr capture, introduced in 0.5.12

## [0.5.12] - 2026-06-04

### performance
- region, window and fullscreen modes capture several monitors at the same time. hdr monitors are still captured one at a time

## [0.5.11] - 2026-06-04

### performance
- pixel conversion when opening the selector is spread across cpu cores. the output is unchanged

## [0.5.10] - 2026-06-04

### fixed
- a capture taken right after launch waits briefly for plugins to load instead of skipping them

## [0.5.9] - 2026-06-04

### performance
- sdr captures skip two passes over the frame. the output is unchanged

## [0.5.8] - 2026-06-04

### performance
- sdr captures skip one full-frame copy

### changed
- history thumbnails load without blocking the interface

## [0.5.7] - 2026-06-04

### performance
- capture mode opens sooner: windows are listed in the background, and the dimmed backdrop is made from the frozen frame in one pass
- plugins, the jump list and the output folder check load in the background, so the tray icon and first capture are ready at launch

### changed
- removed a duplicate `gif` crate and unused dependencies

### added
- a loading animation, a fade between hub views, and support for `prefers-reduced-motion`
- the hub and the editor each load only their own code

## [0.5.6] - 2026-06-01

### fixed
- updates verify again. the app had the wrong public key for the signed releases

## [0.5.5] - 2026-05-31

### added
- mouse side buttons (Mouse4 and Mouse5) can be used as hotkeys, without a modifier key

## [0.5.4] - 2026-05-31

### fixed
- recording a hotkey in the tasks view works on systems where key presses weren't detected

## [0.5.3] - 2026-05-31

### fixed
- hdr screenshots keep more color in bright highlights, and text over highlights stays readable

## [0.5.2] - 2026-05-29

### fixed
- entering capture mode no longer sometimes blanks the primary monitor. black frames are detected and retried, then captured with gdi if they persist

## [0.5.1] - 2026-05-28

### fixed
- a slow plugin, such as one waiting up to 15 seconds on a network request after an upload, no longer blocks the next capture
- when a plugin replaces the image, the original `.hdr.png` is no longer saved beside it

## [0.5.0] - 2026-05-28

### added
- `on_capture` plugins receive the captured pixels and can let the capture through, cancel it or replace the image before it is saved, copied or uploaded. replacements apply in load order
- an `image` permission controls this: `["read"]` to receive pixels, `["read","modify"]` to cancel or replace. without it `on_capture` isn't called. replacement images are limited to 16384 px per side and 256 MB, and malformed ones are ignored
- `fetch_post` lets plugins send post requests, for example to discord or slack webhooks. it has the same permission and limits as `fetch`, with 1 MiB each for request and response
- `config_get` lets plugins read their own settings from `<plugins-dir>/<id>/config.toml`, up to 64 KiB. arrays and tables are skipped

### fixed
- the plugins tab lists installed wasm plugins

## [0.4.1] - 2026-05-28

### added
- the plugins tab lists plugins that failed to load at launch. restart after fixing one

### changed
- removed unused direct2d capture code

## [0.4.0] - 2026-05-28

### added
- wasm plugins run in the released builds. put `plugin.toml` and `plugin.wasm` in `%APPDATA%\com.capscr.capscr\data\plugins\<id>\` and they load at launch
- the `on_capture_saved` and `on_upload_success` hooks now fire. only `on_capture` did before
- functions plugins can call (module `capscr`):
  - `clipboard_write_text(ptr, len) -> i32`, which needs `clipboard = ["write"]`
  - `notify(title_ptr, title_len, body_ptr, body_len) -> i32`, which needs `notifications = ["show"]`
  - `fetch(url_ptr, url_len) -> i64`, an http get that needs `fetch = [...url patterns...]`. it returns the response body packed as `(ptr << 32) | len`, in memory allocated with the plugin's `capscr_alloc`
- permissions in the manifest's `[capabilities]` table are enforced. a call without permission returns an error code and logs a warning

### security
- plugin `fetch` is https-only, refuses non-web ports, blocks private and cloud-metadata addresses, and doesn't follow redirects
- plugin responses are limited to 1 MiB, each fetch to 10 seconds, and all fetches in one hook call to 15 seconds
- a plugin disabled in the plugins tab no longer runs at the next launch. the setting was ignored before
- `runtime.file` in a plugin manifest can't be a path on another drive, such as `C:/x`

### fixed
- hdr is detected per display, so captures are correct on setups that mix hdr and sdr monitors
- transparent windows are captured correctly with gdi
- window capture uses the window's visible bounds to decide whether it is on an hdr display

### changed
- default cargo features are now `["sftp", "plugin-runtime"]`
- the first capture is faster, because the graphics device is prepared at startup
- removed the direct2d capture path. hdr captures use wgc or the cpu hdr pipeline, with gdi as the fallback
- new app icons and installer images

### tests
- added end-to-end tests for the plugin runtime

## [0.3.52] - 2026-05-22

### added
- hdr png sidecars can use hlg instead of pq. choose it under settings → hdr → "output format". pq is still the default

### not included
- scrgb png output, because no major viewer reads it

## [0.3.51] - 2026-05-22

### added
- "test connection" works for imgur and custom http, so all four destinations have it

### changed
- the test result stays visible when you switch destinations

## [0.3.50] - 2026-05-22

### added
- a "fire" button beside each task runs it as its hotkey would. it is disabled while there are unsaved changes

## [0.3.49] - 2026-05-22

### added
- a "test connection" button for ftp and sftp. it connects, logs in and opens the remote folder without uploading, and shows which step failed

## [0.3.48] - 2026-05-22

### added
- ssh key login for sftp. the key is tried first, then the password if one is set. the passphrase is encrypted with dpapi
- a file picker for the private key and a passphrase field in the sftp form

### changed
- saving settings with an empty password or passphrase field keeps the stored one
- failed sftp logins say which method failed and why

## [0.3.47] - 2026-05-22

### security
- sftp remembers each server's key on first connect and refuses to upload if it changes. 0.3.46 accepted any key
- the keys are stored in `<config_dir>/ssh_known_hosts.toml`

### added
- settings → ssh lists trusted servers with their fingerprint and first-seen date. "forget" removes one, for when a server's key changes on purpose

## [0.3.46] - 2026-05-22

### added
- sftp uploads, as the global destination or for a single task. the password is encrypted with dpapi
- sftp is in the tray's "Upload destination" menu

### changed
- `sftp` is a default cargo feature. build with `--no-default-features` to leave it out
- sftp accepts any server key in this version, so use it only on a network you trust

## [0.3.45] - 2026-05-22

### fixed
- closing the hub hides it to the tray instead of minimising it. click the tray icon to bring it back, or choose Exit in the tray menu to quit
- the tray menu follows the windows dark theme, on windows 10 1903 and later

## [0.3.44] - 2026-05-22

### fixed
- hotkeys work even when another screenshot tool has registered the same keys, such as `PrintScreen`. capscr now uses a low-level keyboard hook, and the other tool no longer fires too
- holding a hotkey no longer queues several captures

### added
- "Disable all hotkeys" in the tray is remembered after a restart
- the statusbar shows `keys off` while hotkeys are disabled. click it to turn them back on
- the tasks view shows whether each hotkey is live or rejected
- settings → hotkeys has an on/off button and lists why a hotkey was rejected

## [0.3.43] - 2026-05-22

### security
- wasmtime 43, fixing 16 security advisories, two of them critical sandbox escapes
- plugins that hang or loop are stopped, by default after 500 ms, instead of freezing the capture
- the ftp password is encrypted with windows dpapi for the current user. plaintext passwords are converted at the first launch. a copied config.toml can't be decrypted under another account

### changed
- the ftp form shows when a password is stored. leave the field blank to keep it
- identical notifications within 1.5 seconds are shown once

## [0.3.42] - 2026-05-22

### added
- the first version of the wasm plugin runtime, behind the `plugin-runtime` cargo feature. the default build doesn't include it
- `docs/plugin-runtime.md`, a guide to writing plugins

### changed
- plugins without a `[runtime]` section are still listed but don't run

## [0.3.41] - 2026-05-22

### changed
- reinstalling overwrites the current version without asking to uninstall it first
- the installer has a darker theme and new images

### fixed
- the build script finds the tauri cli under both powershell and `cmd /c`

## [0.3.40] - 2026-05-21

### added
- tray menu: "Recent uploads" with the last 5 urls. click one to copy it
- tray menu: "Upload destination" to switch destinations
- tray menu: "Open hub" with entries for settings, tasks, history, destinations and plugins
- tray menu: disable or enable all hotkeys. this replaces the panic unbind and keeps your bindings

### changed
- the tray menu updates after uploads, destination changes and hotkey changes
- saving settings no longer turns hotkeys back on after you disabled them from the tray

## [0.3.39] - 2026-05-21

### fixed
- the save button lights up only when there are unsaved changes
- a single letter or digit can't be bound as a hotkey, because that blocks the key in every other app
- window capture tries again when the window is briefly missing
- a clearer message when the selected window closes before the capture

### added
- tray menu: "Unbind all hotkeys (panic)" clears every task's hotkey

### changed
- removed the decorative corner marks
- the hotkey field keeps listening after a rejected key and says that a modifier is needed

### known
- the nsis installer still uses the light windows theme and shows an "Already Installed" page on manual reinstall. in-app updates skip it

## [0.3.38] - 2026-05-20

### security
- uploads also block private ipv6 and ipv4-mapped addresses
- every redirect is checked
- the url imgur returns is checked before it is shown or copied

### fixed
- saving in a reopened editor could overwrite the wrong file
- images with backslashes in their path didn't load
- simultaneous captures could overwrite each other
- exiting from the tray saves a gif recording in progress
- installing an update waits up to 5 seconds for a capture to finish
- saving an empty edited image is refused
- duplicate hotkeys are rejected when the config loads and when tasks are saved
- hotkey conflicts and hotkey failures show a notification
- uploading after a capture shows a notification with the url
- re-uploading sends the original file instead of converting it to png
- history sorts captures taken within the same second correctly
- starting a gif task no longer stacks selection overlays
- a failed re-upload from history shows an error
- pasting something other than an image into the editor shows a message, and a pasted image counts as an unsaved change
- the color picker plays the capture sound
- marketplace buttons lock while a plugin is being installed, removed or toggled
- corrected the filename template hint, and the quality and hdr fields check their range
- stopping a gif recording could finish in the wrong order
- copying a url retries when the clipboard is busy
- a crash while saving the config can't corrupt it
- ftp connections are closed when building the public url fails

### changed
- the "prompt" post-action opens the editor instead of saving and copying

## [0.3.37] - 2026-05-19

### fixed
- a task's own upload target is used
- saving in the editor removes the outdated `.hdr.png`
- pressing a gif hotkey during another recording shows a message
- the ftps checkbox is disabled, because ftps isn't supported yet
- the ftp port field accepts only numbers
- choosing "upload" as a post-action sets the target to imgur
- a failed delete in history shows an error

## [0.3.36] - 2026-05-19

### fixed
- hotkeys keep working after settings are saved
- tasks without a hotkey no longer cause conflict notifications at startup

## [0.3.35] - 2026-05-19

### changed
- new installs and new tasks save the screenshot and copy it to the clipboard
- removed the hotkeys pane from settings, which had no effect. hotkeys are set per task
- the destinations page no longer says "https only", since ftp doesn't use https

## [0.3.34] - 2026-05-19

### added
- ftp settings in destinations: host, port, username, password, remote folder, tls and public url template
- a capture delay of 0 to 5000 ms in capture → timing

## [0.3.33] - 2026-05-19

### changed
- closing the hub minimises it instead of hiding it, so the taskbar jump list stays available
- the hub no longer reopens by itself at startup

### fixed
- a loading screen shows while the hub starts
- history lists captures with fewer disk reads

## [0.3.32] - 2026-05-19

### fixed
- the first capture sound no longer plays 200 to 500 ms late
- hdr tonemapping uses the display's sdr white level by default

## [0.3.31] - 2026-05-19

### added
- editor tools: numbered steps [5], line [6], ellipse [7] and highlighter [8]
- history: an hdr badge, filename search and a type filter. `.hdr.png` sidecars are hidden
- history updates as captures are saved
- `capscr --version` and `--help`
- the editor asks before closing with unsaved changes
- the hub reopens instantly after closing, for about 20 MB more memory while idle

### changed
- active-monitor capture uses the monitor the cursor is on instead of the primary one

### fixed
- hdr sidecars are saved beside the right file, and deleted with their capture
- losing access to the display is reported as "display capture is locked"
- a failed ftp upload closes the connection and removes the partial file
- a corrupt config is backed up as `config.bad.YYYYMMDD-HHMMSS.toml` before defaults are loaded
- pressing a hotkey repeatedly no longer stacks captures
- an unreachable captures folder on first run shows a notification
- "saved + copied" is shown only if the copy worked
- fixed a graphics memory leak when a capture ran out of memory
- uploads retry up to 3 times after temporary network errors
- the `capture.delay_ms` and `capture.show_cursor` settings work

## [0.3.30] - 2026-05-19

### added
- a plugins section and links to rot.lt in the readme

### changed
- the empty marketplace uses the same wording as rot.lt

## [0.3.29] - 2026-05-18

### added
- the marketplace tab can browse, install and uninstall plugins. downloads are checked against their sha256
- `config.marketplace.registry_url`, which defaults to https://rot.lt/capscr/registry.json
- docs/marketplace.md and docs/registry.example.json

## [0.3.25] - 2026-05-18

### added
- a recording timer in the statusbar (`rec mm:ss`)
- the tray tooltip names the task being recorded
- editor zoom from 50 to 400%, with Ctrl+=, Ctrl+-, Ctrl+0, ctrl+wheel or the toolbar

### changed
- capture errors are shown in plain language

## [0.3.24] - 2026-05-18

### added
- CONTRIBUTING.md, CODE_OF_CONDUCT.md and a pull request template
- Ctrl+V in the editor replaces the canvas with the clipboard image
- drag and drop takes up to 5 files at a time

### changed
- screen readers announce toasts

## [0.3.23] - 2026-05-18

### added
- Alt+S, Alt+T, Alt+H, Alt+D and Alt+M switch sidebar tabs
- your own imgur client id can be set in destinations

## [0.3.22] - 2026-05-18

### added
- a folder picker for the output directory
- a reset-to-defaults button in settings
- a message naming the stop hotkey when a gif recording starts

### fixed
- recording overlay flicker

## [0.3.21] - 2026-05-18

### added
- a background update check, with a banner when an update is available

## [0.3.20] - 2026-05-18

### added
- redo in the editor (Ctrl+Y or Ctrl+Shift+Z)
- an empty history shows your capture hotkeys

### changed
- hotkeys are handled as they arrive instead of being polled every 100 ms
- the selector reuses its buffer instead of allocating about 32 MB on each repaint
- notifications are grouped under capscr in the action center

## [0.3.19] - 2026-05-18

### added
- a warning before leaving settings with unsaved changes, and an `<edit unsaved>` note in the statusbar
- limits of 8 toasts and 6 upload cards on screen
- hotkey conflicts at startup show a notification

## [0.3.18] - 2026-05-18

### added
- a taskbar jump list: capture region, window or fullscreen, open the captures folder, open the hub

## [0.3.17] - 2026-05-18

### changed
- the hub opens faster on the first tray click

## [0.3.16] - 2026-05-18

### added
- a redesigned hub interface
- a new icon and installer images

## [0.3.15] and earlier

see commit log: `git log --oneline v0.3.15`.
