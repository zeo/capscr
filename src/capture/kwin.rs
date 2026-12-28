// KWin's private, authorized screenshot interface (org.kde.KWin.ScreenShot2).
// on kde+nvidia every public path (xcap, wlr-screencopy/libwayshot, grim, the
// desktop portal) hands back black frames or is denied, so this is the only
// working pixel source — the same one spectacle uses. requires
// `X-KDE-DBUS-Restricted-Interfaces=org.kde.KWin.ScreenShot2` on our .desktop,
// otherwise kwin answers with NoAuthorized.
use std::collections::HashMap;
use std::io::Read;
use std::os::fd::AsFd;

use anyhow::{anyhow, Result};
use image::RgbaImage;
use zbus::zvariant::{Fd, OwnedValue, Value};

#[derive(Debug, Clone)]
pub struct KwinWindow {
    pub handle: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

fn result_u32(results: &HashMap<String, OwnedValue>, key: &str) -> Result<u32> {
    let v = results
        .get(key)
        .ok_or_else(|| anyhow!("ScreenShot2 result missing '{key}'"))?;
    // kwin sends unsigned dimensions but the QImage format as a signed int;
    // accept either without caring which
    if let Ok(n) = v.downcast_ref::<u32>() {
        return Ok(n);
    }
    if let Ok(n) = v.downcast_ref::<i32>() {
        return Ok(n as u32);
    }
    Err(anyhow!("ScreenShot2 result '{key}' is not an integer"))
}

// grab a logical rectangle straight from the compositor. coordinates are in the
// same logical space capscr uses for monitors, so a monitor's x/y/w/h maps 1:1.
pub fn capture_area(
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    include_cursor: bool,
) -> Result<RgbaImage> {
    capture_area_with_resolution(x, y, width, height, false, include_cursor)
}

pub fn capture_area_native(
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    include_cursor: bool,
) -> Result<RgbaImage> {
    capture_area_with_resolution(x, y, width, height, true, include_cursor)
}

// kwin >= 6.6.1 drops the calling process's windows from every ScreenShot2
// grab by default. windows-parity wants the opposite: pinned screenshots are
// ordinary windows that belong in the user's captures, and only the recording
// bar is excluded (per-window, via exclude_own_windows_from_capture below).
// older kwin never reads the key, so passing it is safe everywhere
fn show_caller_windows(options: &mut HashMap<&str, Value>) {
    options.insert("hide-caller-windows", Value::from(false));
}

pub fn capture_screen(output_name: &str, include_cursor: bool) -> Result<RgbaImage> {
    capture_request(|conn, output| {
        let mut options: HashMap<&str, Value> = HashMap::new();
        options.insert("include-cursor", Value::from(include_cursor));
        options.insert("native-resolution", Value::from(true));
        show_caller_windows(&mut options);
        Ok(conn.call_method(
            Some("org.kde.KWin.ScreenShot2"),
            "/org/kde/KWin/ScreenShot2",
            Some("org.kde.KWin.ScreenShot2"),
            "CaptureScreen",
            &(output_name, options, output),
        )?)
    })
}

fn capture_area_with_resolution(
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    native_resolution: bool,
    include_cursor: bool,
) -> Result<RgbaImage> {
    if width == 0 || height == 0 {
        return Err(anyhow!("refusing to capture a zero-sized area"));
    }
    capture_request(|conn, output| {
        let mut options: HashMap<&str, Value> = HashMap::new();
        options.insert("include-cursor", Value::from(include_cursor));
        options.insert("native-resolution", Value::from(native_resolution));
        show_caller_windows(&mut options);
        Ok(conn.call_method(
            Some("org.kde.KWin.ScreenShot2"),
            "/org/kde/KWin/ScreenShot2",
            Some("org.kde.KWin.ScreenShot2"),
            "CaptureArea",
            &(x, y, width, height, options, output),
        )?)
    })
}

// let kwin perform its own window-under-pointer selection. unlike xcap's xcb
// window list, this sees native wayland clients as well as xwayland windows.
pub fn capture_interactive_window(include_cursor: bool) -> Result<RgbaImage> {
    capture_request(|conn, output| {
        let mut options: HashMap<&str, Value> = HashMap::new();
        options.insert("include-cursor", Value::from(include_cursor));
        options.insert("include-decoration", Value::from(true));
        options.insert("include-shadow", Value::from(false));
        options.insert("native-resolution", Value::from(true));
        show_caller_windows(&mut options);
        Ok(conn.call_method(
            Some("org.kde.KWin.ScreenShot2"),
            "/org/kde/KWin/ScreenShot2",
            Some("org.kde.KWin.ScreenShot2"),
            "CaptureInteractive",
            &(0u32, options, output),
        )?)
    })
}

pub fn capture_window(handle: &str, include_cursor: bool) -> Result<RgbaImage> {
    capture_request(|conn, output| {
        let mut options: HashMap<&str, Value> = HashMap::new();
        options.insert("include-cursor", Value::from(include_cursor));
        options.insert("include-decoration", Value::from(true));
        options.insert("include-shadow", Value::from(false));
        options.insert("native-resolution", Value::from(true));
        show_caller_windows(&mut options);
        Ok(conn.call_method(
            Some("org.kde.KWin.ScreenShot2"),
            "/org/kde/KWin/ScreenShot2",
            Some("org.kde.KWin.ScreenShot2"),
            "CaptureWindow",
            &(handle, options, output),
        )?)
    })
}

pub fn list_windows() -> Result<Vec<KwinWindow>> {
    type RunnerMatch = (
        String,
        String,
        String,
        i32,
        f64,
        HashMap<String, OwnedValue>,
    );

    let conn = zbus::blocking::Connection::session()?;
    let reply = conn.call_method(
        Some("org.kde.KWin"),
        "/WindowsRunner",
        Some("org.kde.krunner1"),
        "Match",
        &("",),
    )?;
    let matches: Vec<RunnerMatch> = reply.body().deserialize()?;
    let own_pid = std::process::id() as i32;
    let mut seen = std::collections::HashSet::new();
    let mut windows = Vec::new();

    for (match_id, _, _, _, _, _) in matches {
        let handle = match_id
            .split_once('_')
            .map_or(match_id.as_str(), |(_, id)| id);
        if !seen.insert(handle.to_owned()) {
            continue;
        }
        let reply = conn.call_method(
            Some("org.kde.KWin"),
            "/KWin",
            Some("org.kde.KWin"),
            "getWindowInfo",
            &(handle,),
        )?;
        let info: HashMap<String, OwnedValue> = reply.body().deserialize()?;
        let number = |key: &str| {
            info.get(key)
                .and_then(|value| value.downcast_ref::<f64>().ok())
        };
        let integer = |key: &str| {
            info.get(key)
                .and_then(|value| value.downcast_ref::<i32>().ok())
        };
        let flag = |key: &str| {
            info.get(key)
                .and_then(|value| value.downcast_ref::<bool>().ok())
                .unwrap_or(false)
        };
        if integer("pid") == Some(own_pid)
            || flag("minimized")
            || flag("skipSwitcher")
            || flag("skipTaskbar")
            || flag("excludeFromCapture")
        {
            continue;
        }
        let Some((x, y, width, height)) = number("x")
            .zip(number("y"))
            .zip(number("width").zip(number("height")))
            .map(|((x, y), (width, height))| (x, y, width, height))
        else {
            continue;
        };
        if width <= 5.0 || height <= 5.0 {
            continue;
        }
        windows.push((
            integer("layer").unwrap_or_default(),
            KwinWindow {
                handle: handle.to_owned(),
                x: x.round() as i32,
                y: y.round() as i32,
                width: width.round() as u32,
                height: height.round() as u32,
            },
        ));
    }
    // krunner's list has no z-order within a layer, so a window covered by
    // another (a fullscreen game over a browser, say) could win hover
    // hit-tests. sort topmost-first by the compositor's real stacking order
    // and fall back to the coarse layer sort when it isn't available.
    let by_stacking = stacking_order().map(|order| {
        order
            .iter()
            .enumerate()
            .map(|(index, uuid)| (uuid.clone(), index + 1))
            .collect::<HashMap<String, usize>>()
    });
    match by_stacking {
        Ok(position)
            if windows
                .iter()
                .any(|(_, window)| position.contains_key(window.handle.as_str())) =>
        {
            windows.sort_by_key(|(_, window)| {
                std::cmp::Reverse(position.get(window.handle.as_str()).copied().unwrap_or(0))
            });
        }
        Ok(_) => {
            tracing::debug!("stacking order shares no ids with the window list; using layers");
            windows.sort_by_key(|(layer, _)| std::cmp::Reverse(*layer));
        }
        Err(e) => {
            tracing::debug!("stacking order unavailable ({e:#}); using layers");
            windows.sort_by_key(|(layer, _)| std::cmp::Reverse(*layer));
        }
    }
    Ok(windows.into_iter().map(|(_, window)| window).collect())
}

// best-effort keep-above for this process's windows with exactly `title`,
// via the same restricted window-management interface stacking_order uses.
// xdg always_on_top is a no-op on wayland; this is kde's designed mechanism
// (what taskbar keep-above toggles send). returns how many windows matched.
pub fn keep_own_windows_above(title: &str) -> Result<usize> {
    use wayland_client::globals::{registry_queue_init, GlobalListContents};
    use wayland_client::protocol::wl_registry;
    use wayland_client::{Connection, Dispatch, QueueHandle};
    use wayland_protocols_plasma::plasma_window_management::client::{
        org_kde_plasma_window::{self, OrgKdePlasmaWindow},
        org_kde_plasma_window_management::{self, OrgKdePlasmaWindowManagement},
    };

    #[derive(Default)]
    struct KeepAbove {
        uuids: Vec<String>,
        info: HashMap<String, (Option<u32>, Option<String>)>,
    }

    impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for KeepAbove {
        fn event(
            _: &mut Self,
            _: &wl_registry::WlRegistry,
            _: wl_registry::Event,
            _: &GlobalListContents,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    impl Dispatch<OrgKdePlasmaWindowManagement, ()> for KeepAbove {
        fn event(
            state: &mut Self,
            _: &OrgKdePlasmaWindowManagement,
            event: org_kde_plasma_window_management::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let org_kde_plasma_window_management::Event::WindowWithUuid { uuid, .. } = event {
                state.uuids.push(uuid);
            }
        }
    }

    impl Dispatch<OrgKdePlasmaWindow, String> for KeepAbove {
        fn event(
            state: &mut Self,
            _: &OrgKdePlasmaWindow,
            event: org_kde_plasma_window::Event,
            uuid: &String,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            let entry = state.info.entry(uuid.clone()).or_default();
            match event {
                org_kde_plasma_window::Event::PidChanged { pid } => entry.0 = Some(pid),
                org_kde_plasma_window::Event::TitleChanged { title } => entry.1 = Some(title),
                _ => {}
            }
        }
    }

    let connection = Connection::connect_to_env()?;
    let (globals, mut event_queue) = registry_queue_init::<KeepAbove>(&connection)?;
    let queue = event_queue.handle();
    // v13 = window_with_uuid announcements
    let manager = globals.bind::<OrgKdePlasmaWindowManagement, _, _>(&queue, 13..=16, ())?;
    let mut state = KeepAbove::default();
    event_queue.roundtrip(&mut state)?;
    let windows: Vec<(String, OrgKdePlasmaWindow)> = state
        .uuids
        .clone()
        .into_iter()
        .map(|uuid| {
            let window = manager.get_window_by_uuid(uuid.clone(), &queue, uuid.clone());
            (uuid, window)
        })
        .collect();
    // each window streams its initial pid/title events after creation
    event_queue.roundtrip(&mut state)?;
    event_queue.roundtrip(&mut state)?;
    let own_pid = std::process::id();
    let mut flagged = 0usize;
    for (uuid, window) in &windows {
        let matched = state.info.get(uuid).is_some_and(|(pid, window_title)| {
            *pid == Some(own_pid) && window_title.as_deref() == Some(title)
        });
        if matched {
            const KEEP_ABOVE: u32 = 0x10;
            window.set_state(KEEP_ABOVE, KEEP_ABOVE);
            flagged += 1;
        }
    }
    event_queue.roundtrip(&mut state)?;
    Ok(flagged)
}

// kwin >= 6.7 removes a window with excludeFromCapture set from screenshots
// and screencasts alike — the compositor-side equivalent of the
// WDA_EXCLUDEFROMCAPTURE flag the windows recording bar uses. the property is
// only reachable from inside kwin, so a resident script flags this process's
// windows whose caption carries `marker`, and its windowAdded handler runs
// before the window is ever composited into a grab, so a bar mapped after the
// guard is armed never leaks into a frame. dropping the guard unloads the
// script; the property dies with the window.
pub struct CaptureExclusionGuard {
    script_path: std::path::PathBuf,
    // removed on drop
    _file: tempfile::TempPath,
}

const EXCLUSION_PLUGIN: &str = "capscr-capture-exclusion";

// arm a resident kwin script that pins, positions, and optionally excludes
// matching windows of this process from capture before they map
pub fn configure_own_window(
    marker: &str,
    position: Option<(i32, i32)>,
    exclude_from_capture: bool,
) -> Result<CaptureExclusionGuard> {
    let pid = std::process::id();
    let exclude_line = if exclude_from_capture {
        "        w.excludeFromCapture = true;\n"
    } else {
        ""
    };
    let place_lines = match position {
        Some((x, y)) => format!(
            "        w.keepAbove = true;\n        w.skipTaskbar = true;\n        w.skipSwitcher = true;\n        let g = w.frameGeometry;\n        w.frameGeometry = {{ x: {x}, y: {y}, width: g.width, height: g.height }};\n"
        ),
        None => String::new(),
    };
    // kwin appends the app name to captions, so match on containment
    let script = format!(
        "function apply(w) {{\n    if (w.pid == {pid} && w.caption.includes({marker:?})) {{\n{exclude_line}{place_lines}    }}\n}}\nworkspace.windowList().forEach(apply);\nworkspace.windowAdded.connect(apply);\n"
    );
    // kwin runs whatever this file holds, so nobody else may get to it first: a new
    // file only this user can write, under a name that can't be guessed
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(std::path::PathBuf::from)
        .filter(|dir| dir.is_dir())
        .unwrap_or_else(std::env::temp_dir);
    let mut file = tempfile::Builder::new()
        .prefix("capscr-kwin-")
        .suffix(".js")
        .tempfile_in(dir)?;
    std::io::Write::write_all(&mut file, script.as_bytes())?;
    let file = file.into_temp_path();

    let conn = zbus::blocking::Connection::session()?;
    // a stale copy from a crashed run would make loadScript return -1
    let _ = conn.call_method(
        Some("org.kde.KWin"),
        "/Scripting",
        Some("org.kde.kwin.Scripting"),
        "unloadScript",
        &(EXCLUSION_PLUGIN,),
    );
    let reply = conn.call_method(
        Some("org.kde.KWin"),
        "/Scripting",
        Some("org.kde.kwin.Scripting"),
        "loadScript",
        &(file.to_string_lossy().as_ref(), EXCLUSION_PLUGIN),
    )?;
    let id: i32 = reply.body().deserialize()?;
    if id < 0 {
        return Err(anyhow!("kwin refused the window helper script"));
    }
    let script_path = format!("/Scripting/Script{id}");
    conn.call_method(
        Some("org.kde.KWin"),
        script_path.as_str(),
        Some("org.kde.kwin.Script"),
        "run",
        &(),
    )?;
    Ok(CaptureExclusionGuard {
        script_path: script_path.into(),
        _file: file,
    })
}

impl Drop for CaptureExclusionGuard {
    fn drop(&mut self) {
        if let Ok(conn) = zbus::blocking::Connection::session() {
            let _ = conn.call_method(
                Some("org.kde.KWin"),
                self.script_path.to_string_lossy().as_ref(),
                Some("org.kde.kwin.Script"),
                "stop",
                &(),
            );
            let _ = conn.call_method(
                Some("org.kde.KWin"),
                "/Scripting",
                Some("org.kde.kwin.Scripting"),
                "unloadScript",
                &(EXCLUSION_PLUGIN,),
            );
        }
    }
}

// the compositor announces the full window stacking order (bottom to top,
// `;`-separated internal uuids) once on bind
fn stacking_order() -> Result<Vec<String>> {
    use wayland_client::globals::{registry_queue_init, GlobalListContents};
    use wayland_client::protocol::wl_registry;
    use wayland_client::{Connection, Dispatch, QueueHandle};
    use wayland_protocols_plasma::plasma_window_management::client::org_kde_plasma_window_management::{
        self, OrgKdePlasmaWindowManagement,
    };

    struct Stacking {
        uuids: Option<Vec<String>>,
    }

    impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Stacking {
        fn event(
            _: &mut Self,
            _: &wl_registry::WlRegistry,
            _: wl_registry::Event,
            _: &GlobalListContents,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    impl Dispatch<OrgKdePlasmaWindowManagement, ()> for Stacking {
        fn event(
            state: &mut Self,
            _: &OrgKdePlasmaWindowManagement,
            event: org_kde_plasma_window_management::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let org_kde_plasma_window_management::Event::StackingOrderUuidChanged { uuids } =
                event
            {
                state.uuids = Some(
                    uuids
                        .split(';')
                        .filter(|uuid| !uuid.is_empty())
                        .map(String::from)
                        .collect(),
                );
            }
        }
    }

    let connection = Connection::connect_to_env()?;
    let (globals, mut event_queue) = registry_queue_init::<Stacking>(&connection)?;
    let _manager = globals.bind::<OrgKdePlasmaWindowManagement, _, _>(
        &event_queue.handle(),
        12..=16,
        (),
    )?;
    let mut state = Stacking { uuids: None };
    for _ in 0..4 {
        event_queue.roundtrip(&mut state)?;
        if state.uuids.is_some() {
            break;
        }
    }
    state
        .uuids
        .ok_or_else(|| anyhow!("compositor sent no stacking order"))
}

// persistent-connection region grabber for recording loops: one session-bus
// connection and region-sized logical captures, instead of a fresh connection
// plus a full-monitor native-resolution grab per frame
pub struct KwinRegionGrabber {
    conn: zbus::blocking::Connection,
    // Only the dimensions of the last verified tightly packed reply.
    packed: Option<(u32, u32)>,
}

impl KwinRegionGrabber {
    pub fn new() -> Result<Self> {
        Ok(Self {
            conn: zbus::blocking::Connection::session()?,
            packed: None,
        })
    }

    pub fn grab(
        &mut self,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        include_cursor: bool,
    ) -> Result<RgbaImage> {
        let previous = self.packed.take();
        if width == 0 || height == 0 {
            return Err(anyhow!("refusing to capture a zero-sized area"));
        }
        let hint = if previous == Some((width, height)) {
            packed_len(width, height)
        } else {
            0
        };
        let (image, packed) = capture_request_on(&self.conn, hint, |conn, output| {
            let mut options: HashMap<&str, Value> = HashMap::new();
            options.insert("include-cursor", Value::from(include_cursor));
            options.insert("native-resolution", Value::from(false));
            show_caller_windows(&mut options);
            Ok(conn.call_method(
                Some("org.kde.KWin.ScreenShot2"),
                "/org/kde/KWin/ScreenShot2",
                Some("org.kde.KWin.ScreenShot2"),
                "CaptureArea",
                &(x, y, width, height, options, output),
            )?)
        })?;
        // Never assume a native-resolution, padded or overlong reply
        // matches a future logical recording request.
        if packed && image.dimensions() == (width, height) {
            self.packed = Some((width, height));
        }
        Ok(image)
    }
}

fn capture_request(
    call: impl FnOnce(&zbus::blocking::Connection, Fd<'_>) -> Result<zbus::Message>,
) -> Result<RgbaImage> {
    let conn = zbus::blocking::Connection::session()?;
    capture_request_on(&conn, 0, call).map(|(image, _)| image)
}

// A stable packed region close to a power of two can leave nearly
// half a frame in intermediate allocations during geometric growth.
// Limit speculative reservation to large, bounded payloads.
fn packed_len(w: u32, h: u32) -> usize {
    let n = (w as usize).saturating_mul(h as usize).saturating_mul(4);
    if (512 * 1024..64 * 1024 * 1024).contains(&n)
        && !n.is_power_of_two()
        && n > n.next_power_of_two() / 4 * 3
    {
        n
    } else {
        0
    }
}

fn read_pixels(mut reader: impl Read, hint: usize) -> std::io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    if hint != 0 {
        // Don't allocate a full frame for denied calls or short replies.
        const PROBE: u64 = 128 * 1024;
        if reader.by_ref().take(PROBE).read_to_end(&mut buf)? < PROBE as usize {
            return Ok(buf);
        }
        // Jump directly to the original growth boundary. This leaves
        // some space for a changed stride without extra intermediate
        // allocations. Always drain the entire reply, even if larger.
        let target = hint.next_power_of_two();
        let _ = buf.try_reserve_exact(target.saturating_sub(buf.len()));
    }
    reader.read_to_end(&mut buf)?;
    Ok(buf)
}

fn capture_request_on(
    conn: &zbus::blocking::Connection,
    hint: usize,
    call: impl FnOnce(&zbus::blocking::Connection, Fd<'_>) -> Result<zbus::Message>,
) -> Result<(RgbaImage, bool)> {
    let (mut reader, writer) = std::io::pipe()?;

    // kwin blocks on the pipe write once its buffer fills (images are MBs, the
    // pipe buffer is 64k), so the dbus reply won't land until someone drains it.
    // read on a side thread while the blocking call is in flight.
    let reader_thread = if hint == 0 {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            reader.read_to_end(&mut buf).map(|_| buf)
        })
    } else {
        std::thread::spawn(move || read_pixels(reader, hint))
    };

    let reply = call(conn, Fd::from(writer.as_fd()))?;
    // drop our write end so the reader sees EOF once kwin closes its copy
    drop(writer);

    let results: HashMap<String, OwnedValue> = reply.body().deserialize()?;
    let w = result_u32(&results, "width")?;
    let h = result_u32(&results, "height")?;
    let stride = result_u32(&results, "stride")?;
    let format = result_u32(&results, "format").unwrap_or(5); // QImage::Format_ARGB32

    let buf = reader_thread
        .join()
        .map_err(|_| anyhow!("ScreenShot2 reader thread panicked"))??;
    let packed = w.checked_mul(4) == Some(stride)
        && (stride as usize).checked_mul(h as usize) == Some(buf.len());
    Ok((decode(buf, w, h, stride, format)?, packed))
}

// the buffers kwin writes are native-endian QImage rows. the ARGB32/RGB32
// family (formats 4/5/6) is byte-order BGRA on little-endian; RGBA8888 (17/18)
// is already RGBA. rebuild as opaque RGBA8, honouring the row stride.
fn decode(mut buf: Vec<u8>, w: u32, h: u32, stride: u32, format: u32) -> Result<RgbaImage> {
    let needed = (stride as usize)
        .checked_mul(h as usize)
        .ok_or_else(|| anyhow!("ScreenShot2 buffer size overflow"))?;
    if buf.len() < needed {
        return Err(anyhow!(
            "ScreenShot2 short read: got {} bytes, expected {}",
            buf.len(),
            needed
        ));
    }
    let row_bytes = w.saturating_mul(4);
    if stride < row_bytes {
        return Err(anyhow!(
            "ScreenShot2 stride {stride} is too short for {w} pixels"
        ));
    }
    let bgra = match format {
        4..=6 => true,
        17 | 18 => false,
        _ => return Err(anyhow!("unsupported ScreenShot2 QImage format {format}")),
    };
    // Reuse the pipe reader's buffer. For padded rows the destination
    // starts no later than its source, so moving top to bottom is safe.
    let row_bytes = row_bytes as usize;
    let stride = stride as usize;
    if row_bytes != stride && row_bytes != 0 {
        for y in 1..h as usize {
            let start = y * stride;
            buf.copy_within(start..start + row_bytes, y * row_bytes);
        }
    }
    buf.truncate(row_bytes * h as usize);
    // read_to_end grows geometrically. Don't retain excess capacity in
    // the returned image during a recording or region selection.
    buf.shrink_to_fit();
    for pixel in buf.as_chunks_mut::<4>().0 {
        if bgra {
            pixel.swap(0, 2);
        }
        pixel[3] = 255;
    }
    RgbaImage::from_raw(w, h, buf).ok_or_else(|| anyhow!("ScreenShot2 buffer size mismatch"))
}

#[cfg(test)]
mod tests {
    use super::decode;

    #[test]
    fn recording_capacity_hint_is_bounded_and_never_truncates() {
        use super::{packed_len, read_pixels};
        assert_eq!(packed_len(3840, 2160), 3840 * 2160 * 4);
        assert_eq!(packed_len(1920, 1080), 1920 * 1080 * 4);
        assert_eq!(packed_len(3440, 1440), 0);
        assert_eq!(packed_len(1024, 1024), 0);
        assert_eq!(packed_len(u32::MAX, u32::MAX), 0);
        assert_eq!(packed_len(128, 128), 0);
        let hint = packed_len(640, 384);
        for n in [
            0,
            1,
            16_383,
            16_384,
            16_385,
            131072,
            131073,
            hint - 1,
            hint,
            hint + 1,
            hint + 64_000,
        ] {
            let bytes = vec![42; n];
            let out = read_pixels(&bytes[..], hint).unwrap();
            assert_eq!(out, bytes);
            if n == 0 {
                assert!(out.capacity() < hint);
            }
        }
    }

    #[test]
    fn recording_read_preserves_late_failures() {
        use std::io::{self, Read};
        struct Broken;
        impl Read for Broken {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::ErrorKind::BrokenPipe.into())
            }
        }
        for n in [0, 1, 16_384, 32_768, 139_412, 550_024, 657_123] {
            let reader = io::repeat(3).take(n).chain(Broken);
            let error = super::read_pixels(reader, 550_024).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
        }
    }

    #[test]
    fn decodes_padded_argb32_rows() {
        let raw = vec![3, 2, 1, 255, 0, 0, 0, 0];
        let image = decode(raw, 1, 1, 8, 5).unwrap();
        assert_eq!(image.get_pixel(0, 0).0, [1, 2, 3, 255]);
    }

    #[test]
    fn compacts_overlapping_rows_and_ignores_trailing_bytes() {
        let raw: Vec<u8> = (0..32).collect();
        for format in [4, 5, 6, 17, 18] {
            let image = decode(raw.clone(), 2, 3, 9, format).unwrap();
            assert_eq!(image.as_raw().len(), 24);
            for (x, y, pixel) in image.enumerate_pixels() {
                let v = (9 * y + 4 * x) as u8;
                let expected = if format < 17 {
                    [v + 2, v + 1, v, 255]
                } else {
                    [v, v + 1, v + 2, 255]
                };
                assert_eq!(pixel.0, expected);
            }
        }
        assert!(decode(raw[..26].to_vec(), 2, 3, 9, 5).is_err());
    }

    #[test]
    fn reuses_tightly_packed_pixels() {
        let raw = vec![17; 256];
        let ptr = raw.as_ptr();
        let image = decode(raw, 8, 8, 32, 5).unwrap();
        assert_eq!(image.as_raw().as_ptr(), ptr);
        assert!(image.pixels().all(|p| p.0 == [17, 17, 17, 255]));
    }

    #[test]
    fn rejects_short_stride() {
        assert!(decode(vec![0; 4], 2, 1, 4, 5).is_err());
    }

    #[test]
    fn rejects_unknown_qimage_format() {
        assert!(decode(vec![0; 4], 1, 1, 4, 99).is_err());
    }
}
