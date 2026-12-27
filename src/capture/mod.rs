mod cursor;
#[cfg(windows)]
mod d2d_tonemap;
#[cfg(target_os = "linux")]
mod color_probe;
#[cfg(target_os = "linux")]
mod ext_copy;
#[cfg(target_os = "linux")]
pub mod gnome_shell;
#[cfg(windows)]
mod gdi;
mod hdr;
mod hdr_png;
#[cfg(target_os = "linux")]
mod kwin;
#[cfg(target_os = "linux")]
mod pipewire_stream;
#[cfg(target_os = "linux")]
mod portal;
#[cfg(target_os = "linux")]
mod portal_screencast;
mod region;
mod screen;
mod tonemapping;
#[cfg(target_os = "linux")]
mod wayland_chain;
#[cfg(windows)]
mod wgc;
mod window;
#[cfg(target_os = "linux")]
mod x11_grab;

#[cfg(not(windows))]
pub use cursor::pointer_position;
pub use cursor::{capture_cursor_shot, composite_cursor_shot, composite_system_cursor};
#[cfg(windows)]
pub use d2d_tonemap::capture_hdr_to_sdr_sweep;
#[cfg(windows)]
pub(crate) use gdi::GdiRegionGrabber;
#[cfg(windows)]
pub use gdi::{fast_gdi_capture, fast_list_monitors};
pub use hdr::HdrCapture;
pub use hdr_png::{encode_hdr_png, read_cicp, HdrBitmap, HdrTransfer};
// still captures run one at a time behind the capture gate, so a process-wide
// cursor hint is safe. it exists because capture_one_monitor's signature is
// shared with windows, where the cursor is composited after the fact instead —
// wayland compositors are the only party that can bake the pointer in.
#[cfg(target_os = "linux")]
static INCLUDE_CURSOR: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(target_os = "linux")]
pub fn set_include_cursor(include: bool) {
    INCLUDE_CURSOR.store(include, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(target_os = "linux")]
fn include_cursor() -> bool {
    INCLUDE_CURSOR.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(target_os = "linux")]
pub fn capture_wayland_area(x: i32, y: i32, width: u32, height: u32) -> Result<RgbaImage> {
    kwin::capture_area_native(x, y, width, height, include_cursor())
}
#[cfg(target_os = "linux")]
pub use kwin::capture_interactive_window as capture_wayland_window;
#[cfg(target_os = "linux")]
pub use kwin::keep_own_windows_above;
#[cfg(target_os = "linux")]
pub use kwin::{configure_own_window, CaptureExclusionGuard};

#[cfg(target_os = "linux")]
pub fn capture_wayland_region(region: Rectangle) -> Result<RgbaImage> {
    compose_region(region, |monitor| wayland_freeze_output(&monitor.name))
}

// stitch a logical-coordinate region out of per-output native-resolution
// grabs, scaling mixed-dpi pieces onto the densest output's pixel grid.
// grab_one returns the full frame for one output; only intersecting outputs
// are grabbed
#[cfg(target_os = "linux")]
pub(crate) fn compose_region(
    region: Rectangle,
    mut grab_one: impl FnMut(&MonitorInfo) -> Result<RgbaImage>,
) -> Result<RgbaImage> {
    let monitors = list_monitors()?;
    let right = region.x.saturating_add_unsigned(region.width);
    let bottom = region.y.saturating_add_unsigned(region.height);
    let mut pieces = Vec::new();
    for monitor in monitors {
        let monitor_right = monitor.x.saturating_add_unsigned(monitor.width);
        let monitor_bottom = monitor.y.saturating_add_unsigned(monitor.height);
        let x0 = region.x.max(monitor.x);
        let y0 = region.y.max(monitor.y);
        let x1 = right.min(monitor_right);
        let y1 = bottom.min(monitor_bottom);
        if x0 >= x1 || y0 >= y1 {
            continue;
        }
        let frame = grab_one(&monitor)?;
        let scale_x = frame.width() as f64 / monitor.width as f64;
        let scale_y = frame.height() as f64 / monitor.height as f64;
        pieces.push((monitor, frame, (x0, y0, x1, y1), scale_x, scale_y));
    }
    if pieces.is_empty() {
        return Err(anyhow::anyhow!(
            "capture region does not intersect an output"
        ));
    }

    let target_scale_x = pieces.iter().map(|piece| piece.3).fold(1.0f64, f64::max);
    let target_scale_y = pieces.iter().map(|piece| piece.4).fold(1.0f64, f64::max);
    let target_width = (region.width as f64 * target_scale_x).round().max(1.0) as u32;
    let target_height = (region.height as f64 * target_scale_y).round().max(1.0) as u32;
    let single = pieces.len() == 1;
    let canvas = || RgbaImage::new(target_width, target_height);
    let mut captured = None;

    for (monitor, frame, (x0, y0, x1, y1), scale_x, scale_y) in pieces {
        let source_x = ((x0 - monitor.x) as f64 * scale_x).round() as u32;
        let source_y = ((y0 - monitor.y) as f64 * scale_y).round() as u32;
        let source_right = ((x1 - monitor.x) as f64 * scale_x).round() as u32;
        let source_bottom = ((y1 - monitor.y) as f64 * scale_y).round() as u32;
        let source_width = source_right.saturating_sub(source_x);
        let source_height = source_bottom.saturating_sub(source_y);
        if source_width == 0 || source_height == 0 {
            continue;
        }
        let destination_width = ((x1 - x0) as f64 * target_scale_x).round() as u32;
        let destination_height = ((y1 - y0) as f64 * target_scale_y).round() as u32;
        let destination_x = ((x0 - region.x) as f64 * target_scale_x).round() as i64;
        let destination_y = ((y0 - region.y) as f64 * target_scale_y).round() as i64;
        // Stitch unscaled pieces directly from their source frames. A
        // single piece can instead own the exact crop returned below.
        if !single && (source_width, source_height) == (destination_width, destination_height) {
            overlay_crop(
                captured.get_or_insert_with(canvas),
                &frame,
                (source_x, source_y, source_width, source_height),
                destination_x,
                destination_y,
            );
            continue;
        }
        let piece = if source_x == 0
            && source_y == 0
            && (source_width, source_height) == frame.dimensions()
        {
            frame
        } else {
            crop_rgba(&frame, source_x, source_y, source_width, source_height)
        };
        let piece = if piece.width() == destination_width && piece.height() == destination_height {
            piece
        } else {
            image::imageops::resize(
                &piece,
                destination_width.max(1),
                destination_height.max(1),
                image::imageops::FilterType::CatmullRom,
            )
        };
        // A single piece can own the result only when it exactly covers
        // the canvas after rounding. Don't keep excess backing storage.
        if single
            && destination_x == 0
            && destination_y == 0
            && piece.dimensions() == (target_width, target_height)
            && piece.as_raw().capacity() == target_width as usize * target_height as usize * 4
        {
            return over_empty_canvas(piece);
        }
        overlay_region(
            captured.get_or_insert_with(canvas),
            &piece,
            destination_x,
            destination_y,
        );
    }
    Ok(captured.unwrap_or_else(canvas))
}

// Opaque pixels replace the destination, even where outputs overlap.
// Delegate clipping and nonopaque sources to image's blend math.
#[cfg(target_os = "linux")]
pub(crate) fn overlay_region(canvas: &mut RgbaImage, piece: &RgbaImage, x: i64, y: i64) {
    overlay_crop(canvas, piece, (0, 0, piece.width(), piece.height()), x, y);
}

#[cfg(target_os = "linux")]
pub(crate) fn overlay_crop(
    canvas: &mut RgbaImage,
    frame: &RgbaImage,
    (sx, sy, width, height): (u32, u32, u32, u32),
    x: i64,
    y: i64,
) {
    let blend = |canvas: &mut RgbaImage| {
        if sx == 0 && sy == 0 && frame.dimensions() == (width, height) {
            image::imageops::overlay(canvas, frame, x, y);
        } else {
            let crop = image::imageops::crop_imm(frame, sx, sy, width, height);
            image::imageops::overlay(canvas, &*crop, x, y);
        }
    };

    let (Ok(left), Ok(top)) = (u32::try_from(x), u32::try_from(y)) else {
        return blend(canvas);
    };
    let width = width.min(frame.width().saturating_sub(sx));
    let height = height.min(frame.height().saturating_sub(sy));
    if width == 0 || height == 0 {
        return;
    }
    let rows = (0..height as usize).map(|i| {
        let start = ((sy as usize + i) * frame.width() as usize + sx as usize) * 4;
        &frame.as_raw()[start..start + width as usize * 4]
    });
    let opaque = |row: &[u8]| {
        let (blocks, tail) = row.as_chunks::<4>().0.as_chunks::<16>();
        blocks
            .iter()
            .all(|b| b.iter().fold(255, |a, p| a & p[3]) == 255)
            && tail.iter().all(|p| p[3] == 255)
    };
    if width > canvas.width().saturating_sub(left)
        || height > canvas.height().saturating_sub(top)
        || !rows.clone().all(opaque)
    {
        return blend(canvas);
    }
    let stride = canvas.width() as usize * 4;
    let start = top as usize * stride + left as usize * 4;
    for (i, row) in rows.enumerate() {
        let offset = start + i * stride;
        canvas.as_mut()[offset..offset + row.len()].copy_from_slice(row);
    }
}

// Match overlay onto a fresh transparent canvas, including transparent
// black for zero alpha and image's rounding for partial alpha. Rewrap
// the bytes to retain the canvas's default color metadata.
#[cfg(target_os = "linux")]
pub(crate) fn over_empty_canvas(mut piece: RgbaImage) -> Result<RgbaImage> {
    use image::Pixel;

    // Check fixed-size groups of alpha bytes. Opaque desktop pixels
    // are already equal to their composite.
    let blend = |pixels: &mut [[u8; 4]]| {
        for pixel in pixels {
            if pixel[3] != 255 {
                let mut background = image::Rgba([0; 4]);
                background.blend(&image::Rgba(*pixel));
                *pixel = background.0;
            }
        }
    };
    let (blocks, tail) = piece.as_mut().as_chunks_mut::<4>().0.as_chunks_mut::<16>();
    for block in blocks {
        if block.iter().fold(255, |a, p| a & p[3]) != 255 {
            blend(block);
        }
    }
    blend(tail);
    RgbaImage::from_raw(piece.width(), piece.height(), piece.into_raw())
        .ok_or_else(|| anyhow::anyhow!("composed frame size mismatch"))
}

#[cfg(target_os = "linux")]
pub use kwin::list_windows as list_wayland_windows;

// window-pick captures carry the compositor in the handle: kwin hands out
// its own uuids, the gnome companion extension gets a "gnome:<id>" prefix
#[cfg(target_os = "linux")]
pub fn capture_wayland_window_handle(handle: &str, include_cursor: bool) -> Result<RgbaImage> {
    match handle.strip_prefix("gnome:") {
        Some(id) => gnome_shell::capture_window(id.parse()?),
        None => kwin::capture_window(handle, include_cursor),
    }
}
#[cfg(target_os = "linux")]
pub(crate) use portal::portal_request;
#[cfg(target_os = "linux")]
pub use portal::{gui_is_wayland, is_wayland_session, portal_screenshot_interactive};
pub use region::RegionCapture;
pub use screen::ScreenCapture;
pub use tonemapping::TonemapParams;
#[cfg(windows)]
pub use wgc::capture_at_point as wgc_capture_at_point;
pub use window::WindowCapture;
#[cfg(target_os = "linux")]
pub use x11_grab::X11RegionGrabber;

use std::sync::OnceLock;

static TONEMAP_OVERRIDE: OnceLock<TonemapParams> = OnceLock::new();

thread_local! {
    // set while a parallel monitor-capture worker runs so par_convert falls back
    // to a serial pass instead of spawning a nested thread pool — the monitor
    // loop already occupies every core, so nesting would only oversubscribe.
    static SERIAL_CONVERT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

// run `f` with par_convert forced to its serial path on this thread. used by the
// parallel all_monitors workers.
pub(crate) fn capture_serial<R>(f: impl FnOnce() -> R) -> R {
    // RAII reset so the flag is cleared even if `f` panics — keeps the thread
    // usable if it is ever reused (scoped workers are one-shot today, but this
    // removes the footgun rather than relying on that).
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            SERIAL_CONVERT.with(|c| c.set(false));
        }
    }
    SERIAL_CONVERT.with(|c| c.set(true));
    let _reset = Reset;
    f()
}

pub fn install_tonemap_params(params: TonemapParams) {
    let _ = TONEMAP_OVERRIDE.set(params);
}

pub fn current_tonemap_params() -> TonemapParams {
    TONEMAP_OVERRIDE.get().copied().unwrap_or_default()
}

// capture path gate. SDR displays always take plain GDI BitBlt and HDR
// displays take the CPU BT.2390 tonemap. CAPSCR_USE_WGC=1 swaps the HDR path
// for Windows.Graphics.Capture with the OS-side tonemap: instant and OS
// quality, but it composes SDR content through the HDR compositor, which can
// shift SDR brightness against GDI BitBlt
#[cfg(windows)]
pub fn wgc_enabled() -> bool {
    static GATE: OnceLock<bool> = OnceLock::new();
    *GATE.get_or_init(|| {
        let raw = std::env::var("CAPSCR_USE_WGC").unwrap_or_else(|_| "<unset>".to_string());
        let forced_on = matches!(raw.trim(), "1" | "true" | "TRUE" | "on");
        tracing::info!(
            "CAPSCR_USE_WGC env var = {:?} -> wgc_enabled = {}",
            raw,
            forced_on,
        );
        forced_on
    })
}

// opt-in: skip the fixed ~10ms settle sleep before the first DXGI
// AcquireNextFrame in the CPU-HDR capture path. the first frame after
// DuplicateOutput is the current desktop, and the acquire loop + black-frame
// retry already recover a stale/black first frame, so the sleep is usually pure
// latency. left off by default because some drivers may rely on the settle
// time; CAPSCR_FAST_HDR=1 trims it once verified on real HDR hardware.
#[cfg(windows)]
pub fn fast_hdr_acquire_enabled() -> bool {
    static GATE: OnceLock<bool> = OnceLock::new();
    *GATE.get_or_init(|| {
        let raw = std::env::var("CAPSCR_FAST_HDR").unwrap_or_else(|_| "<unset>".to_string());
        let forced_on = matches!(raw.trim(), "1" | "true" | "TRUE" | "on");
        tracing::info!(
            "CAPSCR_FAST_HDR env var = {:?} -> fast_hdr_acquire_enabled = {}",
            raw,
            forced_on,
        );
        forced_on
    })
}

use anyhow::Result;
use image::RgbaImage;

pub trait Capture {
    fn capture(&self) -> Result<RgbaImage>;
}

// Match crop_imm(...).to_image(), including edge clipping and color space,
// but copy packed RGBA rows instead of reading and writing individual pixels.
pub(crate) fn crop_rgba(frame: &RgbaImage, x: u32, y: u32, width: u32, height: u32) -> RgbaImage {
    use image::GenericImageView;

    let width = width.min(frame.width().saturating_sub(x));
    let height = height.min(frame.height().saturating_sub(y));
    // Single-column crops are faster with the original pixel loop.
    if width == 1 {
        return image::imageops::crop_imm(frame, x, y, width, height).to_image();
    }
    let mut crop = frame.buffer_with_dimensions(width, height);
    if width > 0 && height > 0 {
        let stride = frame.width() as usize * 4;
        let start = y as usize * stride + x as usize * 4;
        for (i, row) in crop.as_mut().chunks_exact_mut(width as usize * 4).enumerate() {
            let offset = start + i * stride;
            row.copy_from_slice(&frame.as_raw()[offset..offset + row.len()]);
        }
    }
    crop
}

// Rotate a freshly-captured monitor image to match the orientation Windows
// reports for that monitor. DXGI Desktop Duplication and GDI BitBlt both
// hand back the framebuffer in its NATIVE (unrotated) orientation; if the
// user has set the monitor to Portrait in display settings, that means a
// 1920x1080-native panel gives us a 1920x1080 image while monitor.width()
// reports 1080 and monitor.height() reports 1920. compositing the native
// image into the rotated virtual-screen slot crops it and visually rotates
// it 90° in the saved PNG. fix: if captured dimensions are swapped vs the
// reported monitor dimensions, rotate the image to match.
//
// expected_w/h are what monitor.width()/height() report (post-rotation).
#[cfg(windows)]
pub fn orient_captured_image(
    img: RgbaImage,
    expected_w: u32,
    expected_h: u32,
    monitor_x: i32,
    monitor_y: i32,
) -> RgbaImage {
    let (iw, ih) = (img.width(), img.height());
    if iw == expected_w && ih == expected_h {
        return img;
    }
    if iw == expected_h && ih == expected_w {
        // dimensions swapped — monitor is in portrait. query the actual
        // rotation so we know whether to spin 90° or 270°.
        let rotation = current_monitor_rotation_at(monitor_x, monitor_y);
        // Unknown/180° default to 270°, the common physical portrait
        // orientation for desktop monitors mounted on a stand.
        let clockwise = rotation == MonitorRotation::Rotate90;
        // Keep the simple rotations below the large-frame crossover.
        let rotated = if u64::from(iw) * u64::from(ih) >= 6_000_000 {
            transpose_output(&img, clockwise, !clockwise)
        } else if clockwise {
            image::imageops::rotate90(&img)
        } else {
            image::imageops::rotate270(&img)
        };
        tracing::info!(
            "orient_captured_image: captured {iw}x{ih}, expected {expected_w}x{expected_h}, applied {:?}",
            rotation,
        );
        return rotated;
    }
    if iw == expected_w && ih == expected_h * 2 {
        // dimensions doubled vertically (some xcap quirk on certain
        // configurations); take the top half.
        return crop_rgba(&img, 0, 0, iw, expected_h);
    }
    tracing::warn!(
        "orient_captured_image: captured {iw}x{ih} doesn't match expected {expected_w}x{expected_h} and isn't a swap — passing through unchanged",
    );
    img
}

// wayland grabs come back at physical or logical scale depending on the source,
// and every caller stitches and crops in the monitor's logical pixels
#[cfg(any(not(windows), test))]
fn to_logical_size(img: RgbaImage, width: u32, height: u32) -> RgbaImage {
    if img.dimensions() == (width, height) || width == 0 || height == 0 {
        img
    } else {
        image::imageops::resize(&img, width, height, image::imageops::FilterType::CatmullRom)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg(windows)]
pub enum MonitorRotation {
    Identity,
    Rotate90,
    Rotate180,
    Rotate270,
    Unknown,
}

#[cfg(windows)]
fn current_monitor_rotation_at(x: i32, y: i32) -> MonitorRotation {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::{
        EnumDisplaySettingsW, GetMonitorInfoW, MonitorFromPoint, DEVMODEW, ENUM_CURRENT_SETTINGS,
        MONITORINFO, MONITORINFOEXW, MONITOR_DEFAULTTONULL,
    };
    unsafe {
        let hmon = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONULL);
        if hmon.is_invalid() {
            return MonitorRotation::Unknown;
        }
        let mut info = MONITORINFOEXW {
            monitorInfo: MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFOEXW>() as u32,
                ..Default::default()
            },
            ..Default::default()
        };
        if !GetMonitorInfoW(hmon, &mut info.monitorInfo as *mut _).as_bool() {
            return MonitorRotation::Unknown;
        }
        let mut devmode = DEVMODEW {
            dmSize: std::mem::size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        let ok = EnumDisplaySettingsW(
            windows::core::PCWSTR(info.szDevice.as_ptr()),
            ENUM_CURRENT_SETTINGS,
            &mut devmode,
        );
        if !ok.as_bool() {
            return MonitorRotation::Unknown;
        }
        // dmDisplayOrientation lives in the Anonymous2 union inside DEVMODEW.
        let orient = devmode.Anonymous1.Anonymous2.dmDisplayOrientation;
        // DMDO_DEFAULT = 0, DMDO_90 = 1, DMDO_180 = 2, DMDO_270 = 3
        match orient.0 {
            0 => MonitorRotation::Identity,
            1 => MonitorRotation::Rotate90,
            2 => MonitorRotation::Rotate180,
            3 => MonitorRotation::Rotate270,
            _ => MonitorRotation::Unknown,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rectangle {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl Rectangle {
    pub fn new(x: i32, y: i32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    #[cfg(any(test, windows))]
    pub fn normalize(start_x: i32, start_y: i32, end_x: i32, end_y: i32) -> Self {
        let x = start_x.min(end_x);
        let y = start_y.min(end_y);
        let width = (start_x - end_x).unsigned_abs();
        let height = (start_y - end_y).unsigned_abs();
        Self {
            x,
            y,
            width,
            height,
        }
    }
}

#[derive(Debug, Clone)]
pub struct MonitorInfo {
    pub id: u32,
    // only the linux grab paths match outputs by connector name
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub is_primary: bool,
}

// map an xcap monitor into capscr's MonitorInfo. accessors return results
// from xcap 0.9 on; a failing field fails the mapping rather than fabricating
// a monitor with zeroed geometry
pub(crate) fn monitor_info(m: &xcap::Monitor) -> Result<MonitorInfo> {
    Ok(MonitorInfo {
        id: m.id()?,
        name: m.name()?,
        x: m.x()?,
        y: m.y()?,
        width: m.width()?,
        height: m.height()?,
        is_primary: m.is_primary()?,
    })
}

#[cfg(not(windows))]
pub(crate) fn find_xcap_monitor(id: u32) -> Result<xcap::Monitor> {
    xcap::Monitor::all()?
        .into_iter()
        .find(|s| s.id().map(|i| i == id).unwrap_or(false))
        .ok_or_else(|| anyhow::anyhow!("monitor {id} not found"))
}

pub fn list_monitors() -> Result<Vec<MonitorInfo>> {
    #[cfg(windows)]
    {
        if let Ok(monitors) = fast_list_monitors() {
            return Ok(monitors);
        }
    }
    #[cfg(target_os = "linux")]
    if portal::is_wayland_session() {
        return wayland_list_monitors();
    }
    match xcap::Monitor::all() {
        Ok(screens) => screens.iter().map(monitor_info).collect(),
        // xcap enumerates through XCB even on wayland; without XWayland the
        // compositor's own output list is the source of truth
        #[cfg(target_os = "linux")]
        Err(e) if portal::is_wayland_session() => {
            tracing::debug!("xcap monitor enumeration failed ({e}); using wayland outputs");
            wayland_list_monitors()
        }
        Err(e) => Err(e.into()),
    }
}

// wayland output enumeration via wlroots protocols. ids live in their own
// namespace (counting down from u32::MAX) so they can never collide with
// xcap's ids; capture_one_monitor routes them to the wayland grab path.
#[cfg(target_os = "linux")]
fn wayland_list_monitors() -> Result<Vec<MonitorInfo>> {
    let conn = libwayshot_xcap::WayshotConnection::new()?;
    let outputs = conn.get_all_outputs();
    if outputs.is_empty() {
        return Err(anyhow::anyhow!("compositor reported no outputs"));
    }
    // wl_output carries the compositor's logical geometry but not KDE's
    // primary-output flag. XWayland still exposes the correct output names and
    // primary choice, so borrow only that flag and keep all geometry in the
    // Wayland coordinate space
    let primary_name = xcap::Monitor::all().ok().and_then(|monitors| {
        monitors
            .iter()
            .find(|monitor| monitor.is_primary().unwrap_or(false))
            .and_then(|monitor| monitor.name().ok())
    });
    let primary_index = primary_name
        .as_ref()
        .and_then(|name| outputs.iter().position(|output| output.name == *name))
        .or_else(|| {
            // without xwayland, fall back to the output holding the pointer
            pointer_position().and_then(|(x, y)| {
                outputs.iter().position(|output| {
                    let region = output.logical_region.inner;
                    x >= region.position.x
                        && x < region.position.x.saturating_add_unsigned(region.size.width)
                        && y >= region.position.y
                        && y < region.position.y.saturating_add_unsigned(region.size.height)
                })
            })
        })
        .unwrap_or_else(|| {
            tracing::info!("no primary-output signal from xwayland or pointer; using output 0");
            0
        });

    Ok(outputs
        .iter()
        .enumerate()
        .map(|(i, o)| MonitorInfo {
            id: u32::MAX - i as u32,
            name: o.name.clone(),
            x: o.logical_region.inner.position.x,
            y: o.logical_region.inner.position.y,
            width: o.logical_region.inner.size.width,
            height: o.logical_region.inner.size.height,
            is_primary: i == primary_index,
        })
        .collect())
}

#[cfg(target_os = "linux")]
pub fn active_wayland_monitor() -> Result<MonitorInfo> {
    let monitors = wayland_list_monitors()?;
    let active_name = zbus::blocking::Connection::session()
        .ok()
        .and_then(|conn| {
            conn.call_method(
                Some("org.kde.KWin"),
                "/KWin",
                Some("org.kde.KWin"),
                "activeOutputName",
                &(),
            )
            .ok()
        })
        .and_then(|reply| reply.body().deserialize::<String>().ok())
        .or_else(|| {
            pointer_position()
                .and_then(|(x, y)| xcap::Monitor::from_point(x, y).ok())
                .and_then(|monitor| monitor.name().ok())
        });
    active_name
        .as_ref()
        .and_then(|name| monitors.iter().find(|monitor| monitor.name == *name))
        .or_else(|| monitors.iter().find(|monitor| monitor.is_primary))
        .or_else(|| monitors.first())
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("compositor reported no outputs"))
}

// grab one monitor on wayland through the capability-ordered source chain
// (kwin ScreenShot2 stays first on kde: it's the only path that isn't black
// on kde+nvidia). each in-process grab is checked for the all-black frame
// nvidia hands back.
#[cfg(target_os = "linux")]
fn wayland_grab_monitor(monitor: &MonitorInfo) -> Result<RgbaImage> {
    wayland_chain::grab_monitor(monitor)
}

#[cfg(target_os = "linux")]
pub(crate) use wayland_chain::RecordingSource;

// Libwayshot composites into RGBA8 for region grabs, including every
// recording frame. Transfer those pixels instead of cloning them. Rewrap
// the raw buffer as before so the screencopy color metadata stays the same.
#[cfg(target_os = "linux")]
fn screencopy_rgba(img: image::DynamicImage) -> Result<RgbaImage> {
    let rgba = img.into_rgba8();
    RgbaImage::from_raw(rgba.width(), rgba.height(), rgba.into_vec())
        .ok_or_else(|| anyhow::anyhow!("screencopy buffer size mismatch"))
}

#[cfg(target_os = "linux")]
fn wlroots_grab(monitor: &MonitorInfo) -> Result<RgbaImage> {
    use libwayshot_xcap::region::{LogicalRegion, Position, Region, Size};
    let conn = libwayshot_xcap::WayshotConnection::new()?;
    let region = LogicalRegion {
        inner: Region {
            position: Position {
                x: monitor.x,
                y: monitor.y,
            },
            size: Size {
                width: monitor.width,
                height: monitor.height,
            },
        },
    };
    screencopy_rgba(conn.screenshot(region, include_cursor())?)
}

// freeze one output at native resolution for the selector. same source
// chain as wayland_grab_monitor, but by output name and at the compositor's
// full pixel density so the overlay maps 1:1 onto physical pixels.
#[cfg(target_os = "linux")]
pub fn wayland_freeze_output(name: &str) -> Result<RgbaImage> {
    wayland_chain::freeze_output(name)
}

// native-resolution single-output screencopy. the single-output api hands
// back the scanned-out buffer without applying the output transform, so
// rotated outputs are turned into logical orientation here, mirroring
// libwayshot's own composite path.
#[cfg(target_os = "linux")]
fn wlroots_freeze_output(name: &str) -> Result<RgbaImage> {
    let conn = libwayshot_xcap::WayshotConnection::new()?;
    let outputs = conn.get_all_outputs();
    let output = outputs
        .iter()
        .find(|output| output.name == name)
        .ok_or_else(|| anyhow::anyhow!("wayland output {name} disappeared"))?;
    let transform = output.transform;
    let frame = screencopy_rgba(conn.screenshot_single_output(output, include_cursor())?)?;
    Ok(apply_output_transform(frame, transform))
}

// single-output grabs (screencopy, ext-image-copy) hand back the scanned-out
// buffer without the output transform applied; rotate/flip it into logical
// orientation, mirroring libwayshot's composite path
#[cfg(target_os = "linux")]
pub(crate) fn apply_output_transform(
    mut frame: RgbaImage,
    transform: wayland_client::protocol::wl_output::Transform,
) -> RgbaImage {
    use wayland_client::protocol::wl_output::Transform;
    // A banded pass pays off on large frames or when it can fuse the
    // horizontal reflection. Keep the simple rotations for smaller inputs.
    let large = u64::from(frame.width()) * u64::from(frame.height()) >= 4_000_000;
    // Keep the compacting copy for padded or overallocated buffers.
    let dense = frame.as_raw().capacity() == frame.width() as usize * frame.height() as usize * 4;
    match transform {
        Transform::_90 if large => transpose_output(&frame, true, false),
        Transform::_270 if large => transpose_output(&frame, false, true),
        Transform::_90 => image::imageops::rotate90(&frame),
        Transform::_270 => image::imageops::rotate270(&frame),
        Transform::Flipped90 => transpose_output(&frame, true, true),
        Transform::Flipped270 => transpose_output(&frame, false, false),
        Transform::_180 if dense => {
            frame.as_mut().as_chunks_mut::<4>().0.reverse();
            frame
        }
        Transform::Flipped if dense => {
            let width = (frame.width() as usize).max(1);
            let pixels = frame.as_mut().as_chunks_mut::<4>().0;
            for row in pixels.chunks_exact_mut(width) {
                row.reverse();
            }
            frame
        }
        Transform::Flipped180 if dense => {
            // Horizontal reflection followed by a half-turn only swaps rows.
            let width = frame.width() as usize;
            if width != 0 {
                let split = (frame.height() as usize / 2) * width;
                let pixels = frame.as_mut().as_chunks_mut::<4>().0;
                let (top, bottom) = pixels.split_at_mut(split);
                for (a, b) in top
                    .chunks_exact_mut(width)
                    .zip(bottom.rchunks_exact_mut(width))
                {
                    a.swap_with_slice(b);
                }
            }
            frame
        }
        Transform::_180 => image::imageops::rotate180(&frame),
        Transform::Flipped => image::imageops::flip_horizontal(&frame),
        Transform::Flipped180 => {
            image::imageops::rotate180(&image::imageops::flip_horizontal(&frame))
        }
        _ => frame,
    }
}

// Quarter-turns, including reflection before rotation, are transposes with
// a choice of row and column direction. Work on a band of source rows at
// a time to keep adjacent source pixels hot and write contiguous runs.
#[cfg(any(windows, target_os = "linux"))]
fn transpose_output(frame: &RgbaImage, reverse_x: bool, reverse_y: bool) -> RgbaImage {
    use image::GenericImageView;

    let mut output = frame.buffer_with_dimensions(frame.height(), frame.width());
    let width = frame.width() as usize;
    let height = frame.height() as usize;
    if width == 0 || height == 0 {
        return output;
    }
    let src = frame.as_raw().as_chunks::<4>().0;
    let dst = output.as_mut().as_chunks_mut::<4>().0;
    const ROWS: usize = 16;
    for start in (0..height).step_by(ROWS) {
        let end = (start + ROWS).min(height);
        let column = if reverse_x { height - end } else { start };
        for x in 0..width {
            let row = if reverse_y { width - 1 - x } else { x };
            let first = row * height + column;
            for (i, pixel) in dst[first..first + (end - start)].iter_mut().enumerate() {
                let y = if reverse_x { end - 1 - i } else { start + i };
                *pixel = src[y * width + x];
            }
        }
    }
    output
}

// cli diagnostic behind --wayland-diag: report what the desktop offers and
// run every still source once per output, so a single command shows which
// pixel path works on a user's machine and how it fails when it doesn't
#[cfg(target_os = "linux")]
pub fn wayland_diagnostic() {
    let globals = crate::shell::wayland_globals();
    println!(
        "desktop: {:?} (XDG_CURRENT_DESKTOP={:?})",
        crate::shell::desktop(),
        std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default(),
    );
    println!("wayland session: {}", is_wayland_session());
    println!(
        "globals: plasma_shell={} layer_shell={} ext_image_copy={} wlr_screencopy={} color_management={}",
        globals.plasma_shell,
        globals.layer_shell,
        globals.ext_image_copy,
        globals.wlr_screencopy,
        globals.color_management,
    );
    println!(
        "kwin screenshot2 service: {}",
        if crate::shell::kwin_screenshot2_available() {
            "present"
        } else {
            "absent"
        },
    );
    println!(
        "globalshortcuts portal: {}",
        crate::shell::global_shortcuts_portal()
            .map(|v| format!("v{v}"))
            .unwrap_or_else(|| "absent".to_string()),
    );
    let monitors = match list_monitors() {
        Ok(monitors) => monitors,
        Err(e) => {
            println!("monitor enumeration failed: {e:#}");
            return;
        }
    };
    for monitor in &monitors {
        println!(
            "output {}: {}x{} at {},{}{}",
            monitor.name,
            monitor.width,
            monitor.height,
            monitor.x,
            monitor.y,
            if monitor.is_primary { " (primary)" } else { "" },
        );
    }
    if !is_wayland_session() {
        println!("x11 session: wayland sources not probed");
        return;
    }
    fn probe(label: &str, output: &str, grab: impl FnOnce() -> Result<RgbaImage>) {
        let started = std::time::Instant::now();
        let verdict = match grab() {
            Ok(img) if is_black_frame(&img) => {
                format!("all-black {}x{}", img.width(), img.height())
            }
            Ok(img) => format!("ok {}x{}", img.width(), img.height()),
            Err(e) => format!("error: {e:#}"),
        };
        println!(
            "  {label} on {output}: {verdict} in {}ms",
            started.elapsed().as_millis(),
        );
    }
    let mut ext_session = match ext_copy::ExtCopySession::new() {
        Ok(session) => Some(session),
        Err(e) => {
            println!("  ext-image-copy session: unavailable ({e:#})");
            None
        }
    };
    for monitor in &monitors {
        probe("kwin-screenshot2", &monitor.name, || {
            kwin::capture_screen(&monitor.name, false)
        });
        if let Some(session) = ext_session.as_mut() {
            probe("ext-image-copy", &monitor.name, || {
                session.grab_output(&monitor.name, false)
            });
        }
        probe("wlr-screencopy", &monitor.name, || {
            wlroots_freeze_output(&monitor.name)
        });
        probe("portal-screenshot", &monitor.name, || {
            portal_grab_monitor(monitor)
        });
        // the last-resort source: reads back fullscreen buffers the one-shot
        // apis miss, at the cost of a one-time picker this probe will trip
        probe("portal-screencast", &monitor.name, || {
            let mut stream = pipewire_stream::PipeWireFrameStream::open(false)?;
            stream.grab(monitor.x, monitor.y, monitor.width, monitor.height)
        });
    }

    // hdr readiness: what each output's signal looks like, and whether any
    // capture source can hand over more than 8 bits per channel. the verdict
    // flips the day a compositor starts offering deep buffers.
    println!("hdr readiness:");
    let mut hdr_signal = false;
    match color_probe::probe_outputs() {
        Ok(outputs) => {
            for info in outputs {
                hdr_signal |= info.is_hdr_signal();
                match info.failed {
                    Some(cause) => println!("  {}: color info unavailable ({cause})", info.output),
                    None => println!(
                        "  {}: tf={} primaries={} luminance={}{}",
                        info.output,
                        info.transfer.as_deref().unwrap_or("unknown"),
                        info.primaries.as_deref().unwrap_or("unknown"),
                        info.luminance
                            .map(|(min, max, reference)| format!(
                                "min {min} / max {max} / ref {reference} cd/m2"
                            ))
                            .unwrap_or_else(|| "unknown".to_string()),
                        info.target_max_cll
                            .map(|cll| format!(" target-max-cll={cll}"))
                            .unwrap_or_default(),
                    ),
                }
            }
        }
        Err(e) => println!("  color management: {e:#}"),
    }
    let mut deep_formats = false;
    if let Some(session) = ext_session.as_mut() {
        for monitor in &monitors {
            match session.offered_formats(&monitor.name) {
                Ok(formats) => {
                    let deep: Vec<String> = formats
                        .iter()
                        .filter(|f| {
                            let name = format!("{f:?}");
                            name.contains("16161616") || name.contains("2101010")
                        })
                        .map(|f| format!("{f:?}"))
                        .collect();
                    deep_formats |= !deep.is_empty();
                    println!(
                        "  ext-copy formats on {}: {} deep, {} total{}",
                        monitor.name,
                        deep.len(),
                        formats.len(),
                        if deep.is_empty() {
                            String::new()
                        } else {
                            format!(" ({})", deep.join(", "))
                        },
                    );
                }
                Err(e) => println!("  ext-copy formats on {}: {e:#}", monitor.name),
            }
        }
    } else {
        println!("  ext-copy formats: no session (source unavailable)");
    }
    let gnome_hdr = crate::shell::desktop() == crate::shell::DesktopEnv::Gnome && hdr_signal;
    let verdict = match (hdr_signal, deep_formats, gnome_hdr) {
        (_, _, true) => "an hdr output on gnome — fullscreen captures pull 10-bit pq frames off the screencast portal",
        (true, true, _) => "an hdr output AND a deep capture format exist, but the format carries no colorimetry; captures stay sdr until the capture protocol gains color metadata",
        (true, false, _) => "outputs run hdr but every capture source is 8-bit; captures stay sdr (compositor limitation)",
        (false, ..) => "no hdr signal on any output; sdr captures are lossless here",
    };
    println!("  verdict: {verdict}");
}

// the portal screenshot covers the whole desktop already; all_monitors uses
// this directly on portal-only sessions instead of stitching n crops of it
#[cfg(target_os = "linux")]
pub(crate) fn portal_whole_desktop() -> Result<RgbaImage> {
    portal::portal_screenshot()
}

// portal screenshots cover the whole desktop; crop this monitor's rect out
#[cfg(target_os = "linux")]
fn portal_grab_monitor(monitor: &MonitorInfo) -> Result<RgbaImage> {
    let full = portal::portal_screenshot()?;
    let monitors = list_monitors().unwrap_or_default();
    portal_monitor_image(full, monitor, &monitors)
}

#[cfg(target_os = "linux")]
fn portal_monitor_image(
    full: RgbaImage,
    monitor: &MonitorInfo,
    monitors: &[MonitorInfo],
) -> Result<RgbaImage> {
    let min_x = monitors.iter().map(|m| m.x).min().unwrap_or(0);
    let min_y = monitors.iter().map(|m| m.y).min().unwrap_or(0);
    let img_x = (monitor.x - min_x).max(0) as u32;
    let img_y = (monitor.y - min_y).max(0) as u32;
    let w = monitor.width.min(full.width().saturating_sub(img_x));
    let h = monitor.height.min(full.height().saturating_sub(img_y));
    if w == 0 || h == 0 {
        return Err(anyhow::anyhow!(
            "portal screenshot ({}x{}) doesn't cover monitor at {},{}",
            full.width(),
            full.height(),
            monitor.x,
            monitor.y,
        ));
    }
    // A portal grab on a single display is usually already the requested
    // image. Reuse only tightly packed backing storage, never spare bytes.
    if img_x == 0
        && img_y == 0
        && full.dimensions() == (w, h)
        && full.as_raw().capacity() == w as usize * h as usize * 4
    {
        return Ok(full);
    }
    Ok(crop_rgba(&full, img_x, img_y, w, h))
}

// run a 4-byte-per-pixel conversion from src into dst, splitting the work
// across cores for large frames. each output pixel is per_pixel(input_pixel).
// used for the full-virtual-screen BGRA<->RGBA swaps on the capture-open path,
// which are otherwise single-threaded scalar passes over tens of millions of
// pixels. small buffers run inline to avoid thread-spawn overhead. the result
// is byte-identical to the equivalent serial loop — this only changes how the
// bytes are computed, never which bytes, so it is safe on the (already
// tonemapped) freeze frame.
pub(crate) fn par_convert<F>(src: &[u8], dst: &mut [u8], per_pixel: F)
where
    F: Fn(&[u8]) -> [u8; 4] + Sync,
{
    let n = src.len().min(dst.len()) & !3; // whole pixels only
    let src = &src[..n];
    let dst = &mut dst[..n];

    // below ~1 MiB the spawn overhead outweighs the parallelism; and when the
    // caller is already a parallel monitor-capture worker (SERIAL_CONVERT set),
    // nesting another thread pool here would just oversubscribe the cores.
    const PAR_THRESHOLD: usize = 1 << 20;
    if n < PAR_THRESHOLD || SERIAL_CONVERT.with(|c| c.get()) {
        for (d, s) in dst.as_chunks_mut::<4>().0.iter_mut().zip(src.as_chunks::<4>().0) {
            d.copy_from_slice(&per_pixel(s));
        }
        return;
    }

    let threads = std::thread::available_parallelism()
        .map(|t| t.get().min(16))
        .unwrap_or(4)
        .max(1);
    let chunk_bytes = (n / 4).div_ceil(threads) * 4;
    let per_pixel = &per_pixel;
    std::thread::scope(|scope| {
        for (d_chunk, s_chunk) in dst.chunks_mut(chunk_bytes).zip(src.chunks(chunk_bytes)) {
            scope.spawn(move || {
                for (d, s) in d_chunk.as_chunks_mut::<4>().0.iter_mut().zip(s_chunk.as_chunks::<4>().0) {
                    d.copy_from_slice(&per_pixel(s));
                }
            });
        }
    });
}

// if the entire frame is alpha=0, force it fully opaque. GDI BitBlt and
// some HDR duplication formats leave the alpha channel zeroed even over
// real color, which would otherwise persist as a fully transparent PNG.
// only triggers when no pixel carries alpha, so a window capture with
// genuine per-pixel transparency is left untouched. mirrors the no-alpha
// icon handling in cursor capture
pub fn ensure_opaque_if_fully_transparent(img: &mut RgbaImage) {
    let bytes = img.width() as usize * img.height() as usize * 4;
    let pixels = img.as_mut()[..bytes].as_chunks_mut::<4>().0;
    // Most captures have visible pixels at the very start.
    if pixels.iter().take(8).any(|p| p[3] != 0) {
        return;
    }
    const ALPHA: u32 = u32::from_ne_bytes([0, 0, 0, 255]);
    // Reducing whole words lets the compiler vectorize the search. Stop
    // between small blocks rather than scanning past real transparency.
    for block in pixels.chunks(256) {
        let combined = block.iter().fold(0u32, |bits, &p| bits | u32::from_ne_bytes(p));
        if combined & ALPHA != 0 {
            return;
        }
    }
    for pixel in pixels {
        *pixel = (u32::from_ne_bytes(*pixel) | ALPHA).to_ne_bytes();
    }
}

// true when every sampled pixel is r=g=b=0. used to detect a failed or
// stale capture (poisoned duplication device, locked output) that came
// back as a black slice. the alpha channel is deliberately ignored:
// GDI-on-HDR and scRGB black frames carry opaque alpha over zero color, so
// testing raw bytes would miss them
pub fn is_black_frame(img: &RgbaImage) -> bool {
    let (w, h) = (img.width(), img.height());
    if w == 0 || h == 0 {
        return true;
    }
    for &y in &[0, h / 2, h - 1] {
        for x in 0..w {
            let p = img.get_pixel(x, y);
            if p[0] != 0 || p[1] != 0 || p[2] != 0 {
                return false;
            }
        }
    }
    true
}

// capture a single monitor as an oriented, opaque RGBA image.
//
// HDR monitors go through the CPU BT.2390 tonemap path (HdrCapture, the same
// path active-monitor capture uses), which builds a fresh D3D device per
// call. the previous freeze-frame path reused the cached duplication device
// that poisons over uptime and handed back black slices that fell through to
// GDI-on-HDR (transparent black), which was the selector black-screen bug.
// the WGC path (OS-side tonemap) and the Direct2D HdrToneMap path stay
// reachable via their env opt-ins / the --d2d-sweep diagnostic. SDR monitors
// use GDI BitBlt. any slice that still comes back fully black is retried
// through GDI before being accepted, and a fully-transparent slice is forced
// opaque
#[cfg(windows)]
pub fn capture_one_monitor(monitor: &MonitorInfo) -> Result<RgbaImage> {
    let center = (
        monitor.x + (monitor.width as i32) / 2,
        monitor.y + (monitor.height as i32) / 2,
    );
    let is_hdr = HdrCapture::is_hdr_at_point(center.0, center.1);

    let gdi_capture = || -> Result<RgbaImage> {
        match fast_gdi_capture(monitor.x, monitor.y, monitor.width, monitor.height) {
            Ok(img) => Ok(img),
            Err(e) => {
                tracing::warn!("fast GDI capture failed — falling back to xcap: {e:#}");
                // fast_list_monitors ids don't share xcap's id scheme, so
                // resolve the xcap monitor by position instead
                let screen = xcap::Monitor::from_point(center.0, center.1)
                    .map_err(|e| anyhow::anyhow!("xcap monitor lookup: {e}"))?;
                screen.capture_image().map_err(|e| anyhow::anyhow!("{e}"))
            }
        }
    };

    let raw: RgbaImage = if is_hdr {
        if wgc_enabled() {
            wgc_capture_at_point(center.0, center.1).or_else(|e| {
                tracing::warn!("WGC capture failed at {center:?} — GDI fallback: {e:#}");
                gdi_capture()
            })?
        } else {
            HdrCapture::new()
                .capture_with_hdr_at(Some(center))
                .map(|(img, _)| img)
                .or_else(|e| {
                    tracing::warn!("CPU HDR capture failed at {center:?} — GDI fallback: {e:#}");
                    gdi_capture()
                })?
        }
    } else {
        gdi_capture()?
    };

    let mut img = orient_captured_image(raw, monitor.width, monitor.height, monitor.x, monitor.y);

    if is_black_frame(&img) {
        tracing::warn!(
            "monitor {}x{}+{}+{} captured all-black — GDI fallback",
            monitor.width,
            monitor.height,
            monitor.x,
            monitor.y,
        );
        if let Ok(g) = gdi_capture() {
            let g = orient_captured_image(g, monitor.width, monitor.height, monitor.x, monitor.y);
            if !is_black_frame(&g) {
                img = g;
            }
        }
    }

    ensure_opaque_if_fully_transparent(&mut img);
    Ok(img)
}

// xcap reads the pixels back over the socket. at scale 1 its monitor rect is in
// root pixels, which shared memory delivers in a fraction of the time
#[cfg(target_os = "linux")]
fn grab_unscaled_x11(screen: &xcap::Monitor, monitor: &MonitorInfo) -> Result<RgbaImage> {
    if screen.scale_factor()? != 1.0 {
        return Err(anyhow::anyhow!("the monitor is scaled"));
    }
    X11RegionGrabber::new()?.grab(monitor.x, monitor.y, monitor.width, monitor.height)
}

// capture a single monitor as an oriented, opaque RGBA image. no HDR surface
// exists on this platform yet, so every monitor is grabbed as sdr; the same
// black-frame/opacity guards as the Windows path keep a failed grab from
// silently producing an empty capture.
#[cfg(not(windows))]
pub fn capture_one_monitor(monitor: &MonitorInfo) -> Result<RgbaImage> {
    // on wayland, xcap goes through XWayland and returns black frames on the
    // nvidia driver; take the compositor grab chain (kwin ScreenShot2, then
    // screencopy, then portal) directly so we get real pixels the first time
    #[cfg(target_os = "linux")]
    if portal::is_wayland_session() {
        let grab = wayland_grab_monitor(monitor)?;
        let mut img = to_logical_size(grab, monitor.width, monitor.height);
        ensure_opaque_if_fully_transparent(&mut img);
        return Ok(img);
    }
    #[cfg(target_os = "linux")]
    let raw = match find_xcap_monitor(monitor.id) {
        Ok(screen) => match grab_unscaled_x11(&screen, monitor)
            .or_else(|_| screen.capture_image().map_err(anyhow::Error::from))
        {
            Ok(img) => img,
            Err(e) if portal::is_wayland_session() => {
                tracing::warn!("xcap wayland capture failed ({e}); using compositor grab");
                wayland_grab_monitor(monitor)?
            }
            Err(e) => {
                // some X servers size the root drawable lazily (WSLg's RDP
                // backend), which makes xcap's full-monitor GetImage fail
                // with a Match error; grabbing the monitor rect straight off
                // the root, clamped to its real bounds, still returns the
                // visible pixels
                tracing::warn!("xcap monitor capture failed ({e}); using root grab");
                X11RegionGrabber::new()?.grab(
                    monitor.x,
                    monitor.y,
                    monitor.width,
                    monitor.height,
                )?
            }
        },
        // monitors enumerated through the wayland fallback have no xcap
        // counterpart at all
        Err(_) if portal::is_wayland_session() => wayland_grab_monitor(monitor)?,
        Err(e) => return Err(e),
    };
    #[cfg(not(any(windows, target_os = "linux")))]
    let raw = find_xcap_monitor(monitor.id)?.capture_image()?;

    let mut img = to_logical_size(raw, monitor.width, monitor.height);
    ensure_opaque_if_fully_transparent(&mut img);
    Ok(img)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_crop_preserves_pixels_color_space_and_clipping() {
        let mut frame = RgbaImage::from_fn(11, 7, |x, y| {
            image::Rgba([x as u8, y as u8, (x ^ y) as u8, (x * y) as u8])
        });
        frame.set_color_space(image::metadata::Cicp::DISPLAY_P3).unwrap();
        for (x, y, w, h) in [
            (0, 0, 11, 7),
            (3, 2, 5, 3),
            (10, 6, u32::MAX, u32::MAX),
            (u32::MAX, 1, 2, 4),
            (2, 7, 4, 0),
        ] {
            let expected = image::imageops::crop_imm(&frame, x, y, w, h).to_image();
            let crop = crop_rgba(&frame, x, y, w, h);
            assert_eq!(crop.dimensions(), expected.dimensions());
            assert_eq!(crop.color_space(), expected.color_space());
            assert_eq!(crop.as_raw(), expected.as_raw());
        }
    }

    #[cfg(windows)]
    #[test]
    fn exact_monitor_reuses_pixels_and_doubled_height_takes_only_the_top_half() {
        let mut frame = RgbaImage::from_fn(11, 14, |x, y| {
            image::Rgba([x as u8, y as u8, (x ^ y) as u8, (x * y) as u8])
        });
        frame.set_color_space(image::metadata::Cicp::DISPLAY_P3).unwrap();
        let pixels = frame.as_raw().as_ptr();
        let exact = orient_captured_image(frame, 11, 14, 0, 0);
        assert_eq!(pixels, exact.as_raw().as_ptr());
        let expected = image::imageops::crop_imm(&exact, 0, 0, 11, 7).to_image();
        let top = orient_captured_image(exact, 11, 7, 0, 0);
        assert_eq!(top.color_space(), expected.color_space());
        assert_eq!(top, expected);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn portal_monitor_reuses_exact_frames_and_clips_offset_outputs() {
        let left = MonitorInfo {
            id: 1,
            name: "left".into(),
            x: -7,
            y: -3,
            width: 11,
            height: 7,
            is_primary: true,
        };
        let mut frame = RgbaImage::from_fn(11, 7, |x, y| {
            image::Rgba([x as u8, y as u8, (x ^ y) as u8, (x * y) as u8])
        });
        frame.set_color_space(image::metadata::Cicp::DISPLAY_P3).unwrap();
        let pixels = frame.as_raw().as_ptr();
        let exact = portal_monitor_image(frame, &left, std::slice::from_ref(&left)).unwrap();
        assert_eq!(exact.as_raw().as_ptr(), pixels);

        let right = MonitorInfo { x: 0, y: 0, ..left.clone() };
        let outputs = [left.clone(), right.clone()];
        let expected = image::imageops::crop_imm(&exact, 7, 3, 4, 4).to_image();
        let cropped = portal_monitor_image(exact, &right, &outputs).unwrap();
        assert_eq!(cropped.color_space(), expected.color_space());
        assert_eq!(cropped, expected);
        assert!(portal_monitor_image(cropped, &right, &outputs).is_err());

        let padded = RgbaImage::from_raw(11, 7, vec![77; 11 * 7 * 4 + 5]).unwrap();
        let packed = portal_monitor_image(padded, &left, &outputs).unwrap();
        assert_eq!(packed.as_raw().capacity(), 11 * 7 * 4);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn output_transform_preserves_every_pixel_and_color_space() {
        use image::imageops::{flip_horizontal, rotate180, rotate270, rotate90};
        use wayland_client::protocol::wl_output::Transform;

        let mut frame = RgbaImage::from_fn(29, 37, |x, y| {
            image::Rgba([x as u8, y as u8, (x ^ y) as u8, (x * y) as u8])
        });
        frame.set_color_space(image::metadata::Cicp::DISPLAY_P3).unwrap();
        // Exercise both large-frame branches on a small, unaligned tile.
        assert_eq!(transpose_output(&frame, true, false), rotate90(&frame));
        assert_eq!(transpose_output(&frame, false, true), rotate270(&frame));
        let flipped = flip_horizontal(&frame);
        for (transform, expected) in [
            (Transform::_90, rotate90(&frame)),
            (Transform::_180, rotate180(&frame)),
            (Transform::_270, rotate270(&frame)),
            (Transform::Flipped90, rotate90(&flipped)),
            (Transform::Flipped180, rotate180(&flipped)),
            (Transform::Flipped270, rotate270(&flipped)),
            (Transform::Flipped, flipped),
        ] {
            let actual = apply_output_transform(frame.clone(), transform);
            assert_eq!(actual.color_space(), expected.color_space());
            assert_eq!(actual, expected);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn same_shape_transforms_only_reuse_exact_pixel_buffers() {
        use wayland_client::protocol::wl_output::Transform;

        for transform in [Transform::_180, Transform::Flipped, Transform::Flipped180] {
            for (tail, spare) in [(0, 0), (0, 7), (3, 0)] {
                let mut raw = Vec::with_capacity(7 * 5 * 4 + tail + spare);
                raw.resize(7 * 5 * 4 + tail, 77);
                let frame = RgbaImage::from_raw(7, 5, raw).unwrap();
                let pixels = frame.as_raw().as_ptr();
                let result = apply_output_transform(frame, transform);
                if tail + spare == 0 {
                    assert_eq!(result.as_raw().as_ptr(), pixels);
                }
                assert_eq!(result.as_raw().len(), 7 * 5 * 4);
                assert_eq!(result.as_raw().capacity(), 7 * 5 * 4);
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn stitched_pieces_match_overlay_even_on_overlap_and_clipping() {
        let background = RgbaImage::from_fn(51, 15, |x, y| {
            image::Rgba([y as u8, 201, 88, (x * 5) as u8])
        });
        for alpha in [255, 0, 127] {
            let frame = RgbaImage::from_fn(35, 9, |x, y| {
                let a = if (x == 34 && y == 8) || (x == 2 && alpha == 0) {
                    alpha
                } else {
                    255
                };
                image::Rgba([x as u8, y as u8, 99, a])
            });
            for (x, y) in [(0, 0), (16, 6), (19, 10), (-5, -4), (51, 0)] {
                let mut expected = background.clone();
                let mut actual = background.clone();
                image::imageops::overlay(&mut expected, &frame, x, y);
                overlay_region(&mut actual, &frame, x, y);
                assert_eq!(actual, expected);
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn stitched_crops_use_source_stride_and_only_selected_pixels() {
        let background = RgbaImage::from_pixel(47, 19, image::Rgba([91, 28, 72, 179]));
        for alpha in [255, 0, 120] {
            let frame = RgbaImage::from_fn(53, 14, |x, y| {
                let a = if x == 39 && y == 10 { alpha } else { 255 };
                image::Rgba([x as u8, y as u8, 77, a])
            });
            for (sx, sy, w, h) in [(5, 2, 35, 9), (7, 3, 32, 8), (51, 9, 20, 7), (0, 1, 0, 5)] {
                let crop = crop_rgba(&frame, sx, sy, w, h);
                for (x, y) in [(1, 2), (-4, -2), (36, 15)] {
                    let mut expected = background.clone();
                    let mut actual = background.clone();
                    image::imageops::overlay(&mut expected, &crop, x, y);
                    overlay_crop(&mut actual, &frame, (sx, sy, w, h), x, y);
                    assert_eq!(actual, expected);
                }
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn single_piece_matches_overlay_including_hidden_colors_and_rounding() {
        let mut frame = RgbaImage::from_fn(256, 256, |x, y| {
            image::Rgba([x as u8, (x ^ y) as u8, 201, y as u8])
        });
        frame.set_color_space(image::metadata::Cicp::DISPLAY_P3).unwrap();
        let storage = frame.as_raw().as_ptr();
        let mut expected = RgbaImage::new(256, 256);
        image::imageops::overlay(&mut expected, &frame, 0, 0);
        let actual = over_empty_canvas(frame).unwrap();
        assert_eq!(actual.as_raw().as_ptr(), storage);
        assert_eq!(actual.color_space(), expected.color_space());
        assert_eq!(actual, expected);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn screencopy_reuses_rgba_and_converts_rgb() {
        let mut frame = RgbaImage::from_pixel(3, 2, image::Rgba([1, 2, 3, 4]));
        frame.set_color_space(image::metadata::Cicp::DISPLAY_P3).unwrap();
        let ptr = frame.as_raw().as_ptr();
        let out = screencopy_rgba(frame.into()).unwrap();
        assert_eq!(out.as_raw().as_ptr(), ptr);
        assert_eq!(out.dimensions(), (3, 2));
        assert_eq!(out.color_space(), image::metadata::Cicp::SRGB);
        assert!(out.pixels().all(|p| p.0 == [1, 2, 3, 4]));

        let rgb = image::RgbImage::from_pixel(2, 3, image::Rgb([17, 18, 19]));
        let out = screencopy_rgba(rgb.into()).unwrap();
        assert_eq!(out.dimensions(), (2, 3));
        assert!(out.pixels().all(|p| p.0 == [17, 18, 19, 255]));
    }

    #[test]
    fn hidpi_grab_is_scaled_to_the_logical_monitor_size() {
        let grab = RgbaImage::from_pixel(300, 150, image::Rgba([0, 0, 255, 255]));
        let logical = to_logical_size(grab, 200, 100);
        assert_eq!(logical.dimensions(), (200, 100));
        assert_eq!(*logical.get_pixel(150, 50), image::Rgba([0, 0, 255, 255]));
        let exact = RgbaImage::from_fn(4, 2, |x, y| image::Rgba([x as u8, y as u8, 7, 255]));
        assert_eq!(to_logical_size(exact.clone(), 4, 2), exact);
    }

    #[test]
    fn test_rectangle_normalize() {
        let rect = Rectangle::normalize(100, 200, 50, 100);
        assert_eq!(rect.x, 50);
        assert_eq!(rect.y, 100);
        assert_eq!(rect.width, 50);
        assert_eq!(rect.height, 100);
    }

    #[test]
    fn capture_one_monitor_matches_reported_dimensions() {
        // no-ops headless (no display -> list_monitors errs); with a display it
        // proves the per-monitor grab returns pixels at the reported size
        // the app sets dpi awareness in main before anything enumerates, and a
        // dpi-unaware test process sees logical sizes on a scaled display
        crate::set_dpi_awareness();
        let monitors = match list_monitors() {
            Ok(m) => m,
            Err(e) => {
                if std::env::var_os("CAPSCR_REQUIRE_CAPTURE").is_some() {
                    panic!("monitor enumeration failed in capture CI: {e:#}");
                }
                eprintln!("no display for capture smoke test: {e:#}");
                return;
            }
        };
        let Some(m) = monitors.first() else {
            assert!(
                std::env::var_os("CAPSCR_REQUIRE_CAPTURE").is_none(),
                "capture CI found no monitors"
            );
            return;
        };
        let img = match capture_one_monitor(m) {
            Ok(img) => img,
            Err(e) => {
                if std::env::var_os("CAPSCR_REQUIRE_CAPTURE").is_some() {
                    panic!("capture_one_monitor failed after monitor enumeration: {e:#}");
                }
                eprintln!("capture unavailable for capture smoke test: {e:#}");
                return;
            }
        };
        eprintln!(
            "captured {}x{} from monitor {}",
            img.width(),
            img.height(),
            m.id
        );
        assert_eq!((img.width(), img.height()), (m.width, m.height));
    }

    #[test]
    fn test_region_capture_new() {
        let rect = Rectangle::new(0, 0, 100, 100);
        let capture = RegionCapture::new(rect);
        let region = capture.region();
        assert_eq!(region.width, 100);
    }

    #[test]
    fn test_region_capture_from_coords() {
        let capture = RegionCapture::from_coords(0, 0, 100, 100);
        let region = capture.region();
        assert_eq!(region.width, 100);
    }

    #[test]
    fn test_window_capture_methods() {
        let _ = WindowCapture::focused();
        let _ = WindowCapture::from_title("nonexistent");
    }

    #[test]
    fn opaque_forces_alpha_when_fully_transparent() {
        // real color with alpha=0 everywhere -> alpha forced to 255, color kept
        let mut img = RgbaImage::from_pixel(4, 4, image::Rgba([10, 20, 30, 0]));
        ensure_opaque_if_fully_transparent(&mut img);
        for p in img.pixels() {
            assert_eq!(*p, image::Rgba([10, 20, 30, 255]));
        }
    }

    #[test]
    fn opaque_leaves_mixed_alpha_untouched() {
        let mut img = RgbaImage::from_pixel(4, 4, image::Rgba([10, 20, 30, 0]));
        img.put_pixel(1, 1, image::Rgba([1, 2, 3, 128]));
        ensure_opaque_if_fully_transparent(&mut img);
        assert_eq!(*img.get_pixel(0, 0), image::Rgba([10, 20, 30, 0]));
        assert_eq!(*img.get_pixel(1, 1), image::Rgba([1, 2, 3, 128]));
    }

    #[test]
    fn alpha_check_reads_only_pixels_and_preserves_partial_blocks() {
        let mut bytes = vec![37; 513 * 4 + 8];
        for pixel in bytes[..513 * 4].as_chunks_mut::<4>().0 {
            pixel[3] = 0;
        }
        let mut frame = RgbaImage::from_raw(513, 1, bytes).unwrap();
        for x in [7, 8, 255, 256, 511, 512] {
            frame.get_pixel_mut(x, 0)[3] = 1;
            let original = frame.clone();
            ensure_opaque_if_fully_transparent(&mut frame);
            assert_eq!(frame.as_raw(), original.as_raw());
            frame.get_pixel_mut(x, 0)[3] = 0;
        }
        ensure_opaque_if_fully_transparent(&mut frame);
        assert!(frame.pixels().all(|p| p[3] == 255));
        assert_eq!(&frame.as_raw()[513 * 4..], &[37; 8]);
    }

    #[test]
    fn black_frame_detects_zero_rgb_even_with_opaque_alpha() {
        // the scRGB / GDI-on-HDR case: zero color, opaque alpha
        let img = RgbaImage::from_pixel(8, 8, image::Rgba([0, 0, 0, 255]));
        assert!(is_black_frame(&img));
    }

    #[test]
    fn black_frame_false_on_any_nonzero_color() {
        let mut img = RgbaImage::from_pixel(8, 8, image::Rgba([0, 0, 0, 0]));
        // single lit pixel on the last sampled row
        img.put_pixel(3, 7, image::Rgba([0, 0, 1, 0]));
        assert!(!is_black_frame(&img));
    }

    #[test]
    fn black_frame_true_on_all_zero() {
        let img = RgbaImage::from_pixel(8, 8, image::Rgba([0, 0, 0, 0]));
        assert!(is_black_frame(&img));
    }

    #[test]
    fn par_convert_small_buffer_is_exact() {
        // below the parallel threshold -> serial path. BGRA->RGBA, opaque alpha.
        let src = [1u8, 2, 3, 4, 5, 6, 7, 8];
        let mut got = [0u8; 8];
        par_convert(&src, &mut got, |s| [s[2], s[1], s[0], 255]);
        assert_eq!(got, [3, 2, 1, 255, 7, 6, 5, 255]);
    }

    #[test]
    fn par_convert_matches_serial_across_chunk_boundaries() {
        // larger than PAR_THRESHOLD (1 MiB) so the multi-threaded path runs;
        // a non-uniform pattern catches any chunk-boundary or off-by-one bug.
        let px = 400_000usize; // 1.6 MB
        let mut src = vec![0u8; px * 4];
        for (i, b) in src.iter_mut().enumerate() {
            *b = (i % 251) as u8;
        }
        let mut got = vec![0u8; px * 4];
        par_convert(&src, &mut got, |s| [s[2], s[1], s[0], s[3]]);

        let mut want = vec![0u8; px * 4];
        for (d, s) in want.as_chunks_mut::<4>().0.iter_mut().zip(src.as_chunks::<4>().0) {
            d[0] = s[2];
            d[1] = s[1];
            d[2] = s[0];
            d[3] = s[3];
        }
        assert_eq!(
            got, want,
            "parallel output must match the serial swap byte-for-byte"
        );
    }

    #[test]
    fn capture_serial_path_is_identical_to_parallel() {
        // capture_serial only changes whether par_convert spawns threads, never
        // the bytes it produces. a >1 MiB buffer exercises the parallel path.
        let px = 400_000usize;
        let mut src = vec![0u8; px * 4];
        for (i, b) in src.iter_mut().enumerate() {
            *b = (i % 251) as u8;
        }
        let mut parallel = vec![0u8; px * 4];
        par_convert(&src, &mut parallel, |s| [s[2], s[1], s[0], 255]);

        let mut serial = vec![0u8; px * 4];
        capture_serial(|| par_convert(&src, &mut serial, |s| [s[2], s[1], s[0], 255]));

        assert_eq!(
            parallel, serial,
            "capture_serial must not change the output bytes"
        );
    }
}
