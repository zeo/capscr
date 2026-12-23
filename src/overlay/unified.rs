use crate::capture::Rectangle;
#[cfg(target_os = "linux")]
use image::RgbaImage;
#[cfg(target_os = "linux")]
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectionResult {
    Region(Rectangle),
    #[cfg(target_os = "linux")]
    FrozenRegion {
        rect: Rectangle,
        image: Arc<RgbaImage>,
    },
    Window(u32),
    WaylandWindow {
        handle: String,
        x: i32,
        y: i32,
    },
    Monitor {
        rect: Rectangle,
        output_name: Option<String>,
    },
    FullScreen,
    Cancelled,
    PickedColor(u8, u8, u8),
}

#[cfg(windows)]
mod windows_impl {
    use super::*;
    use crate::overlay::selection::aspect_target;
    use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
    use std::sync::Mutex;
    use windows::{
        core::{BOOL, PCWSTR},
        Win32::{
            Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
            Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS},
            Graphics::Gdi::{
                AlphaBlend, BeginPaint, BitBlt, CreateCompatibleDC, CreateDIBSection, CreatePen,
                CreateRectRgn, CreateSolidBrush, DeleteDC, DeleteObject, EndPaint, FillRect, GetDC,
                GetMonitorInfoW, GetStockObject, GetUpdateRgn, InvalidateRect, MonitorFromPoint,
                Rectangle as GdiRectangle, ReleaseDC, ScreenToClient, SelectClipRgn, SelectObject,
                SetBkColor, SetBkMode, SetTextColor, StretchBlt, TextOutW, AC_SRC_OVER, BITMAPINFO,
                BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, CAPTUREBLT, DIB_RGB_COLORS, HBITMAP, HDC,
                HOLLOW_BRUSH, MONITORINFO, MONITOR_DEFAULTTONEAREST, OPAQUE, PAINTSTRUCT, PS_SOLID,
                RGN_ERROR, SRCCOPY, TRANSPARENT,
            },
            System::LibraryLoader::GetModuleHandleW,
            UI::{
                Input::KeyboardAndMouse::{
                    SetFocus, VK_CONTROL, VK_DOWN, VK_ESCAPE, VK_LEFT, VK_RETURN, VK_RIGHT,
                    VK_SHIFT, VK_SPACE, VK_UP,
                },
                WindowsAndMessaging::{
                    AllowSetForegroundWindow, ASFW_ANY, BringWindowToTop, ChildWindowFromPointEx,
                    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, EnumWindows,
                    GetAncestor, GetCursorPos, GetForegroundWindow, GetMessageW, GetSystemMetrics,
                    GetWindowLongW, GetWindowRect, IsIconic, IsWindowVisible, PostQuitMessage,
                    RegisterClassW, SetCursorPos, SetForegroundWindow, SetLayeredWindowAttributes,
                    ShowWindow, TranslateMessage, CS_HREDRAW, CS_VREDRAW, CWP_SKIPINVISIBLE,
                    CWP_SKIPTRANSPARENT, GA_ROOT, GWL_EXSTYLE, GWL_STYLE, LWA_ALPHA, LWA_COLORKEY,
                    MSG, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
                    SM_YVIRTUALSCREEN, SW_SHOWNORMAL, WM_DESTROY, WM_KEYDOWN, WM_LBUTTONDOWN,
                    WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_RBUTTONDOWN,
                    WNDCLASSW, WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
                },
            },
        },
    };

    const CLICK_THRESHOLD: i32 = 5;
    const MIN_SELECTION_SIZE: i32 = 5;
    const MAGNIFIER_SIZE: i32 = 120;
    // more than "65535x65535" needs in the system font, 16 or 20 px high
    const LABEL_BOUNDS: (i32, i32) = (240, 48);
    static MAGNIFIER_ZOOM: AtomicI32 = AtomicI32::new(8);

    // layered-window dim alpha (0=fully transparent, 255=fully opaque).
    // 180 = ~70% dim — matches the previous AlphaBlend SourceConstantAlpha
    // value, so the perceived dim level is the same as before the
    // BitBlt-snapshot approach was replaced by DWM compositing.
    const OVERLAY_ALPHA: u8 = 180;
    // colorkey for "punch-through" areas in the overlay (selection rect
    // interior). RGB 0x00FF80 — an unnatural mid-green not likely to be
    // produced by any actual rendered content, so we don't accidentally
    // make legitimate green pixels in the dim layer transparent.
    const OVERLAY_COLORKEY: u32 = 0x0080FF00; // BGR for COLORREF: 00, 80, FF -> green channel high

    static SELECTING: AtomicBool = AtomicBool::new(false);
    static START_X: AtomicI32 = AtomicI32::new(0);
    static START_Y: AtomicI32 = AtomicI32::new(0);
    static END_X: AtomicI32 = AtomicI32::new(0);
    static END_Y: AtomicI32 = AtomicI32::new(0);
    static MOUSE_DOWN: AtomicBool = AtomicBool::new(false);
    static CANCELLED: AtomicBool = AtomicBool::new(false);
    static FULLSCREEN: AtomicBool = AtomicBool::new(false);
    // whether Shift (aspect-snap) was held at the moment the selection was
    // finalized. captured at commit so the saved rect matches the last painted
    // one even if Shift is released between finalizing and reading the rect.
    static SHIFT_AT_COMMIT: AtomicBool = AtomicBool::new(false);
    // whether a selection has been started (mouse-down or keyboard init). a
    // distinct flag instead of testing START for (0,0), which is a legal
    // coordinate — the top-left pixel of a primary-top-left virtual desktop.
    static DRAG_STARTED: AtomicBool = AtomicBool::new(false);
    static WINDOW_SELECTED: AtomicU32 = AtomicU32::new(0);
    static PICKED_COLOR_SET: AtomicBool = AtomicBool::new(false);
    static PICKED_R: AtomicU32 = AtomicU32::new(0);
    static PICKED_G: AtomicU32 = AtomicU32::new(0);
    static PICKED_B: AtomicU32 = AtomicU32::new(0);

    static SELECTOR_HWND: Mutex<Option<isize>> = Mutex::new(None);

    fn recover_lock<T>(slot: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
        match slot.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn take_handle(slot: &Mutex<Option<isize>>) -> Option<isize> {
        recover_lock(slot).take()
    }

    fn set_selector_hwnd(hwnd: Option<HWND>) {
        *recover_lock(&SELECTOR_HWND) = hwnd.map(|window| window.0 as isize);
    }

    fn clear_window_list() {
        recover_lock(&WINDOW_LIST).clear();
    }

    unsafe fn cleanup_selector_resources() {
        if let Some(dc) = take_handle(&BACK_DC) {
            let _ = DeleteDC(HDC(dc as *mut _));
        }
        if let Some(bmp) = take_handle(&BACK_BITMAP) {
            let _ = DeleteObject(HBITMAP(bmp as *mut _).into());
        }
        if let Some(dc) = take_handle(&DIM_DC) {
            let _ = DeleteDC(HDC(dc as *mut _));
        }
        if let Some(bmp) = take_handle(&DIM_BITMAP) {
            let _ = DeleteObject(HBITMAP(bmp as *mut _).into());
        }
        if let Some(dc) = take_handle(&SCREEN_DC) {
            let _ = DeleteDC(HDC(dc as *mut _));
        }
        if let Some(bmp) = take_handle(&SCREEN_BITMAP) {
            let _ = DeleteObject(HBITMAP(bmp as *mut _).into());
        }
    }

    struct SelectorCleanup {
        hwnd: Option<HWND>,
    }

    impl SelectorCleanup {
        fn new() -> Self {
            Self { hwnd: None }
        }

        fn attach(&mut self, hwnd: HWND) {
            self.hwnd = Some(hwnd);
        }

        fn disarm(&mut self) {
            self.hwnd = None;
        }
    }

    impl Drop for SelectorCleanup {
        fn drop(&mut self) {
            if let Some(hwnd) = self.hwnd.take() {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
            }
            SELECTING.store(false, Ordering::SeqCst);
            set_selector_hwnd(None);
            unsafe {
                cleanup_selector_resources();
            }
            clear_window_list();
        }
    }

    fn alt_held() -> bool {
        unsafe {
            let state = windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(
                windows::Win32::UI::Input::KeyboardAndMouse::VK_MENU.0 as i32,
            );
            state < 0
        }
    }

    fn ctrl_held() -> bool {
        unsafe {
            let state =
                windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(VK_CONTROL.0 as i32);
            state < 0
        }
    }

    fn shift_held() -> bool {
        unsafe {
            let state =
                windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(VK_SHIFT.0 as i32);
            state < 0
        }
    }

    fn find_child_hwnd_recursive(parent: HWND, screen_pt: POINT) -> HWND {
        unsafe {
            let mut client_pt = screen_pt;
            if !ScreenToClient(parent, &mut client_pt).as_bool() {
                return parent;
            }
            let child =
                ChildWindowFromPointEx(parent, client_pt, CWP_SKIPINVISIBLE | CWP_SKIPTRANSPARENT);
            if child.0.is_null() || child == parent {
                parent
            } else {
                find_child_hwnd_recursive(child, screen_pt)
            }
        }
    }

    fn find_child_window_at_point(pt: POINT) -> Option<CachedWindow> {
        let top_win = find_window_at_point(pt)?;
        let child_hwnd = find_child_hwnd_recursive(HWND(top_win.hwnd as *mut _), pt);
        if child_hwnd.0.is_null() || child_hwnd.0 == top_win.hwnd as *mut _ {
            return Some(top_win);
        }
        let mut rect = RECT::default();
        unsafe {
            let dwm_ok = DwmGetWindowAttribute(
                child_hwnd,
                DWMWA_EXTENDED_FRAME_BOUNDS,
                &mut rect as *mut RECT as *mut _,
                std::mem::size_of::<RECT>() as u32,
            )
            .is_ok();
            if dwm_ok || GetWindowRect(child_hwnd, &mut rect).is_ok() {
                let width = rect.right - rect.left;
                let height = rect.bottom - rect.top;
                if width > 5 && height > 5 {
                    return Some(CachedWindow {
                        hwnd: child_hwnd.0 as isize,
                        left: rect.left,
                        top: rect.top,
                        right: rect.right,
                        bottom: rect.bottom,
                    });
                }
            }
        }
        Some(top_win)
    }

    pub fn cancel_active_selection() {
        if SELECTING.load(Ordering::SeqCst) {
            CANCELLED.store(true, Ordering::SeqCst);
            let hwnd_val = *recover_lock(&SELECTOR_HWND);
            if let Some(h) = hwnd_val {
                unsafe {
                    let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                        Some(HWND(h as *mut _)),
                        windows::Win32::UI::WindowsAndMessaging::WM_CLOSE,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
        }
    }

    pub fn active_selector_active() -> bool {
        SELECTING.load(Ordering::SeqCst)
    }

    static SCREEN_BITMAP: Mutex<Option<isize>> = Mutex::new(None);
    static SCREEN_DC: Mutex<Option<isize>> = Mutex::new(None);
    // pre-darkened copy of SCREEN_BITMAP used to paint the "outside selection"
    // dim during a drag without a per-frame AlphaBlend. AlphaBlend on a 4K
    // back buffer goes through GDI's software path (~10-30ms per call) and
    // is the reason region selection felt locked to 60 Hz / lower. A cached
    // darken bitmap reduces per-frame work to two BitBlts.
    static DIM_BITMAP: Mutex<Option<isize>> = Mutex::new(None);
    static DIM_DC: Mutex<Option<isize>> = Mutex::new(None);
    // persistent back buffer for double-buffered WM_PAINT. Without this, every
    // mouse move allocated/freed a screen-size GDI bitmap (~32 MB on a 4K
    // display × ~100 mouse-events/sec = visible flicker / stutter).
    static BACK_BITMAP: Mutex<Option<isize>> = Mutex::new(None);
    static BACK_DC: Mutex<Option<isize>> = Mutex::new(None);
    static SCREEN_WIDTH: AtomicI32 = AtomicI32::new(0);
    static SCREEN_HEIGHT: AtomicI32 = AtomicI32::new(0);
    static VIRTUAL_X: AtomicI32 = AtomicI32::new(0);
    static VIRTUAL_Y: AtomicI32 = AtomicI32::new(0);

    static WINDOW_LIST: Mutex<Vec<CachedWindow>> = Mutex::new(Vec::new());
    // window enumeration kicked off ahead of the freeze-frame capture so it
    // overlaps that work instead of running serially at the top of select().
    // holds the JoinHandle the selector later consumes; if absent (no prewarm),
    // select() falls back to enumerating inline.
    static PREWARMED_WINDOWS: Mutex<Option<std::thread::JoinHandle<Vec<CachedWindow>>>> =
        Mutex::new(None);
    static HOVERED_WINDOW: AtomicU32 = AtomicU32::new(0);
    static CURSOR_X: AtomicI32 = AtomicI32::new(0);
    static CURSOR_Y: AtomicI32 = AtomicI32::new(0);
    // the view the window shows once its pending paint has run
    static VIEW: Mutex<Option<OverlayView>> = Mutex::new(None);

    #[derive(Debug, Clone)]
    struct CachedWindow {
        hwnd: isize,
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    fn enumerate_windows() -> Vec<CachedWindow> {
        let mut windows = Vec::new();
        unsafe {
            let windows_ptr = &mut windows as *mut Vec<CachedWindow>;
            let _ = EnumWindows(Some(enum_windows_callback), LPARAM(windows_ptr as isize));
        }
        windows
    }

    unsafe extern "system" fn enum_windows_callback(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let windows = &mut *(lparam.0 as *mut Vec<CachedWindow>);

        if !IsWindowVisible(hwnd).as_bool() {
            return BOOL(1);
        }

        if IsIconic(hwnd).as_bool() {
            return BOOL(1);
        }

        let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
        if style & WS_VISIBLE.0 == 0 {
            return BOOL(1);
        }

        let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        if ex_style & WS_EX_TOOLWINDOW.0 != 0 {
            return BOOL(1);
        }

        // GetWindowRect includes the ~7px transparent DWM shadow extent;
        // DwmGetWindowAttribute(DWMWA_EXTENDED_FRAME_BOUNDS) gives the
        // tight visible rectangle the user actually perceives as "the
        // window". Use the tighter one so the hover highlight + final
        // crop hug the window instead of overshooting into empty space.
        let mut rect = RECT::default();
        let dwm_ok = DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut rect as *mut RECT as *mut _,
            std::mem::size_of::<RECT>() as u32,
        )
        .is_ok();
        if !dwm_ok && GetWindowRect(hwnd, &mut rect).is_err() {
            return BOOL(1);
        }

        let width = rect.right - rect.left;
        let height = rect.bottom - rect.top;

        if width < 50 || height < 50 {
            return BOOL(1);
        }

        let root = GetAncestor(hwnd, GA_ROOT);
        if !root.0.is_null() && root != hwnd {
            return BOOL(1);
        }

        windows.push(CachedWindow {
            hwnd: hwnd.0 as isize,
            left: rect.left,
            top: rect.top,
            right: rect.right,
            bottom: rect.bottom,
        });

        BOOL(1)
    }

    // spawn window enumeration on a background thread. called at the very top of
    // the capture pipeline so it runs concurrently with the (usually dominant)
    // freeze-frame capture; select() then joins the result instead of paying the
    // EnumWindows + per-window DwmGetWindowAttribute cost on its critical path.
    pub fn prewarm_window_list() {
        if let Ok(handle) = std::thread::Builder::new()
            .name("capscr-window-enum".into())
            .spawn(enumerate_windows)
        {
            // replace any stale handle from a capture that never consumed it;
            // dropping a JoinHandle just detaches that thread, which finishes on
            // its own and discards its now-unused result.
            *PREWARMED_WINDOWS.lock().unwrap() = Some(handle);
        }
    }

    // consume the prewarmed enumeration if one is pending, otherwise enumerate
    // inline. a panicked enum thread falls back to a fresh inline enumeration.
    fn take_window_list() -> Vec<CachedWindow> {
        let handle = PREWARMED_WINDOWS.lock().unwrap().take();
        match handle {
            Some(h) => h.join().unwrap_or_else(|_| enumerate_windows()),
            None => enumerate_windows(),
        }
    }

    fn find_window_at_point(pt: POINT) -> Option<CachedWindow> {
        let windows = WINDOW_LIST.lock().unwrap();
        for win in windows.iter() {
            if pt.x >= win.left && pt.x < win.right && pt.y >= win.top && pt.y < win.bottom {
                return Some(win.clone());
            }
        }
        None
    }

    fn create_gdi_bitmap_from_image(img: &image::RgbaImage) -> Option<HBITMAP> {
        use windows::Win32::Graphics::Gdi::{
            CreateDIBSection, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
        };
        let width = img.width() as i32;
        let height = img.height() as i32;

        let mut bi: BITMAPINFO = unsafe { std::mem::zeroed() };
        bi.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height, // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        };

        let mut bits_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
        let hbmp =
            unsafe { CreateDIBSection(None, &bi, DIB_RGB_COLORS, &mut bits_ptr, None, 0) }.ok()?;

        if hbmp.is_invalid() || bits_ptr.is_null() {
            return None;
        }

        // Copy pixel bytes from img (RGBA) into the GDI DIB (BGRA), swapping R/B
        // in the same pass. The previous code did a full copy_from_slice and
        // then a second in-place swap loop — two passes over the whole virtual
        // screen; fusing them halves the memory traffic with byte-identical
        // output.
        let pixels = img.as_raw();
        unsafe {
            let len = (width as usize) * (height as usize) * 4;
            let dest_slice = std::slice::from_raw_parts_mut(bits_ptr as *mut u8, len);
            // RGBA -> BGRA for the GDI DIB (parallel over the full virtual screen)
            crate::capture::par_convert(pixels, dest_slice, |s| [s[2], s[1], s[0], s[3]]);
        }

        Some(hbmp)
    }

    // build a pre-dimmed BGRA GDI bitmap straight from the frozen RGBA frame in
    // a single pass, baking the darken into the copy. Replaces the old "BitBlt a
    // full screen copy then AlphaBlend a black layer over it" construction whose
    // AlphaBlend ran through GDI's software path (~10-30ms on a 4K back buffer)
    // on every region-capture open. dim_num is the retained fraction numerator
    // out of 255 (matches the prior SourceConstantAlpha=160 black overlay, i.e.
    // 255-160 = 95). off-by-one rounding vs AlphaBlend is invisible and never
    // reaches a saved pixel — this DIB is overlay-only.
    fn create_dim_gdi_bitmap_from_image(img: &image::RgbaImage, dim_num: u32) -> Option<HBITMAP> {
        let width = img.width() as i32;
        let height = img.height() as i32;

        let mut bi: BITMAPINFO = unsafe { std::mem::zeroed() };
        bi.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height, // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        };

        let mut bits_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
        let hbmp =
            unsafe { CreateDIBSection(None, &bi, DIB_RGB_COLORS, &mut bits_ptr, None, 0) }.ok()?;
        if hbmp.is_invalid() || bits_ptr.is_null() {
            return None;
        }

        let pixels = img.as_raw();
        unsafe {
            let len = (width as usize) * (height as usize) * 4;
            let dest_slice = std::slice::from_raw_parts_mut(bits_ptr as *mut u8, len);
            // RGBA -> BGRA, multiplying each channel by dim_num/255 to bake the
            // darken (parallel over the full virtual screen)
            crate::capture::par_convert(pixels, dest_slice, move |s| {
                let d = |v: u8| ((v as u32 * dim_num) / 255) as u8;
                [d(s[2]), d(s[1]), d(s[0]), 255]
            });
        }

        Some(hbmp)
    }

    fn create_32bpp_dib(width: i32, height: i32) -> Option<HBITMAP> {
        let mut bi: BITMAPINFO = unsafe { std::mem::zeroed() };
        bi.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height, // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        };
        let mut bits_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
        unsafe { CreateDIBSection(None, &bi, DIB_RGB_COLORS, &mut bits_ptr, None, 0) }.ok()
    }

    pub fn select(frozen_frame: Option<std::sync::Arc<image::RgbaImage>>) -> SelectionResult {
        // single-flight: the windows_impl module backs the entire selector with
        // process-wide statics (START_X / SCREEN_BITMAP / etc.). A second
        // simultaneous select() call from e.g. tray-click while a hotkey-bound
        // capture is mid-drag would scramble those, so we reject overlap and
        // let the caller treat it as cancelled.
        if SELECTING
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            tracing::info!("selector already active — dropping overlapping invocation");
            return SelectionResult::Cancelled;
        }
        let mut cleanup = SelectorCleanup::new();
        START_X.store(0, Ordering::SeqCst);
        START_Y.store(0, Ordering::SeqCst);
        END_X.store(0, Ordering::SeqCst);
        END_Y.store(0, Ordering::SeqCst);
        MOUSE_DOWN.store(false, Ordering::SeqCst);
        DRAG_STARTED.store(false, Ordering::SeqCst);
        CANCELLED.store(false, Ordering::SeqCst);
        FULLSCREEN.store(false, Ordering::SeqCst);
        WINDOW_SELECTED.store(0, Ordering::SeqCst);
        HOVERED_WINDOW.store(0, Ordering::SeqCst);
        PICKED_COLOR_SET.store(false, Ordering::SeqCst);
        *recover_lock(&VIEW) = None;

        let windows = take_window_list();
        *WINDOW_LIST.lock().unwrap() = windows;

        unsafe {
            let virt_x = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let virt_y = GetSystemMetrics(SM_YVIRTUALSCREEN);
            let virt_width = GetSystemMetrics(SM_CXVIRTUALSCREEN);
            let virt_height = GetSystemMetrics(SM_CYVIRTUALSCREEN);

            VIRTUAL_X.store(virt_x, Ordering::SeqCst);
            VIRTUAL_Y.store(virt_y, Ordering::SeqCst);
            SCREEN_WIDTH.store(virt_width, Ordering::SeqCst);
            SCREEN_HEIGHT.store(virt_height, Ordering::SeqCst);

            let screen_dc = GetDC(None);
            let mem_dc = CreateCompatibleDC(Some(screen_dc));
            if !mem_dc.is_invalid() {
                // If a pre-captured frozen frame is provided, convert it to GDI HBITMAP.
                // Otherwise, capture the screen live via GDI BitBlt snapshot.
                let (bitmap, needs_bitblt) = if let Some(frozen) = &frozen_frame {
                    if let Some(hbmp) = create_gdi_bitmap_from_image(frozen) {
                        (hbmp, false)
                    } else {
                        (
                            create_32bpp_dib(virt_width, virt_height).unwrap_or_default(),
                            true,
                        )
                    }
                } else {
                    (
                        create_32bpp_dib(virt_width, virt_height).unwrap_or_default(),
                        true,
                    )
                };

                if !bitmap.is_invalid() {
                    let old_bitmap = SelectObject(mem_dc, bitmap.into());
                    if needs_bitblt {
                        BitBlt(
                            mem_dc,
                            0,
                            0,
                            virt_width,
                            virt_height,
                            Some(screen_dc),
                            virt_x,
                            virt_y,
                            windows::Win32::Graphics::Gdi::ROP_CODE(SRCCOPY.0 | CAPTUREBLT.0),
                        )
                        .ok();
                    }

                    // build the dim layer once, used per-frame during drag to
                    // paint the "outside selection" area. With a frozen frame we
                    // bake the darken straight into a single copy pass (no
                    // per-open full-screen BitBlt + software AlphaBlend); without
                    // one (live-BitBlt path) we fall back to copy + a one-shot
                    // AlphaBlend from the live screen bitmap.
                    let mut dim_built = false;
                    if let Some(frozen) = &frozen_frame {
                        if let Some(dim_bmp) = create_dim_gdi_bitmap_from_image(frozen, 95) {
                            let dim_dc = CreateCompatibleDC(Some(screen_dc));
                            if !dim_dc.is_invalid() {
                                *DIM_BITMAP.lock().unwrap() = Some(dim_bmp.0 as isize);
                                *DIM_DC.lock().unwrap() = Some(dim_dc.0 as isize);
                                dim_built = true;
                            } else {
                                let _ = DeleteObject(dim_bmp.into());
                            }
                        }
                    }
                    if !dim_built {
                        let dim_dc = CreateCompatibleDC(Some(screen_dc));
                        let dim_bmp = create_32bpp_dib(virt_width, virt_height).unwrap_or_default();
                        if !dim_dc.is_invalid() && !dim_bmp.is_invalid() {
                            let old_dim = SelectObject(dim_dc, dim_bmp.into());
                            // start with a copy of the screen (mem_dc currently has bitmap selected)
                            let _ = BitBlt(
                                dim_dc,
                                0,
                                0,
                                virt_width,
                                virt_height,
                                Some(mem_dc),
                                0,
                                0,
                                SRCCOPY,
                            );
                            // darken via one AlphaBlend at startup (62% black overlay).
                            // amortised across the lifetime of the selector instead
                            // of paying it on every WM_PAINT.
                            let dim_brush_dc = CreateCompatibleDC(Some(screen_dc));
                            let dim_brush_bmp = create_32bpp_dib(1, 1).unwrap_or_default();
                            if !dim_brush_dc.is_invalid() && !dim_brush_bmp.is_invalid() {
                                let old_db = SelectObject(dim_brush_dc, dim_brush_bmp.into());
                                let black = CreateSolidBrush(windows::Win32::Foundation::COLORREF(
                                    0x00000000,
                                ));
                                let full = RECT {
                                    left: 0,
                                    top: 0,
                                    right: 1,
                                    bottom: 1,
                                };
                                FillRect(dim_brush_dc, &full, black);
                                let _ = DeleteObject(black.into());
                                let blend = BLENDFUNCTION {
                                    BlendOp: AC_SRC_OVER as u8,
                                    BlendFlags: 0,
                                    SourceConstantAlpha: 160,
                                    AlphaFormat: 0,
                                };
                                let _ = AlphaBlend(
                                    dim_dc,
                                    0,
                                    0,
                                    virt_width,
                                    virt_height,
                                    dim_brush_dc,
                                    0,
                                    0,
                                    1,
                                    1,
                                    blend,
                                );
                                SelectObject(dim_brush_dc, old_db);
                                let _ = DeleteObject(dim_brush_bmp.into());
                                let _ = DeleteDC(dim_brush_dc);
                            }
                            SelectObject(dim_dc, old_dim);
                            *DIM_BITMAP.lock().unwrap() = Some(dim_bmp.0 as isize);
                            *DIM_DC.lock().unwrap() = Some(dim_dc.0 as isize);
                        }
                    }

                    SelectObject(mem_dc, old_bitmap);
                    *SCREEN_BITMAP.lock().unwrap() = Some(bitmap.0 as isize);
                }
                *SCREEN_DC.lock().unwrap() = Some(mem_dc.0 as isize);
            }
            ReleaseDC(None, screen_dc);

            let instance = match GetModuleHandleW(PCWSTR::null()) {
                Ok(i) => i,
                Err(_) => {
                    return SelectionResult::Cancelled;
                }
            };
            let class_name: Vec<u16> = "UnifiedSelectorClass\0".encode_utf16().collect();

            let hinstance = windows::Win32::Foundation::HINSTANCE(instance.0);

            let wc = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(unified_wnd_proc),
                hInstance: hinstance,
                lpszClassName: PCWSTR(class_name.as_ptr()),
                hCursor: match windows::Win32::UI::WindowsAndMessaging::LoadCursorW(
                    None,
                    windows::Win32::UI::WindowsAndMessaging::IDC_CROSS,
                ) {
                    Ok(c) => c,
                    Err(_) => {
                        return SelectionResult::Cancelled;
                    }
                },
                ..Default::default()
            };

            RegisterClassW(&wc);

            let hwnd = match CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED,
                PCWSTR(class_name.as_ptr()),
                PCWSTR::null(),
                WS_POPUP,
                virt_x,
                virt_y,
                virt_width,
                virt_height,
                None,
                None,
                Some(hinstance),
                None,
            ) {
                Ok(h) => h,
                Err(_) => {
                    return SelectionResult::Cancelled;
                }
            };
            set_selector_hwnd(Some(hwnd));
            cleanup.attach(hwnd);

            // layered-window attributes: black background paints at 70%
            // alpha (dim layer over live HDR desktop), magic green colorkey
            // (#00FF80) becomes fully transparent (live desktop fully
            // visible inside the selection rectangle). before this, the
            // overlay BitBlt'd a snapshot of the desktop and displayed it
            // as a dim layer — on HDR displays that snapshot was the
            // SDR-tonemapped (overblown) view, and the user perceived the
            // entire screen as overblown the instant screenshot mode
            // started. now DWM composites the dim over the live HDR
            // framebuffer directly.
            // The freeze-frame is now perfectly color-correct and tonemapped in both SDR
            // and HDR, so we can make the selector window fully opaque and render
            // the static, dimmed freeze-frame snapshot on GDI backbuffer paint.
            let _ = SetLayeredWindowAttributes(
                hwnd,
                windows::Win32::Foundation::COLORREF(0),
                255,
                LWA_ALPHA,
            );

            let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
            // grab foreground + keyboard focus so Escape, arrow nudges, and Enter reach
            // WM_KEYDOWN. allow foreground activation across threads without attaching input queues
            // (which can deadlock when low-level mouse hooks are active).
            {
                let _ = AllowSetForegroundWindow(ASFW_ANY);
                let _ = SetForegroundWindow(hwnd);
                let _ = BringWindowToTop(hwnd);
                let _ = SetFocus(Some(hwnd));
            }

            let mut msg = MSG::default();
            while SELECTING.load(Ordering::SeqCst) {
                if GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                } else {
                    break;
                }
            }

            let _ = DestroyWindow(hwnd);
            set_selector_hwnd(None);
            cleanup_selector_resources();
            clear_window_list();
            cleanup.disarm();

            if CANCELLED.load(Ordering::SeqCst) {
                return SelectionResult::Cancelled;
            }

            if PICKED_COLOR_SET.load(Ordering::SeqCst) {
                let r = PICKED_R.load(Ordering::SeqCst) as u8;
                let g = PICKED_G.load(Ordering::SeqCst) as u8;
                let b = PICKED_B.load(Ordering::SeqCst) as u8;
                return SelectionResult::PickedColor(r, g, b);
            }

            if FULLSCREEN.load(Ordering::SeqCst) {
                return SelectionResult::FullScreen;
            }

            let window_id = WINDOW_SELECTED.load(Ordering::SeqCst);
            if window_id != 0 {
                return SelectionResult::Window(window_id);
            }

            let sx = START_X.load(Ordering::SeqCst);
            let sy = START_Y.load(Ordering::SeqCst);
            let ex = END_X.load(Ordering::SeqCst);
            let mut ey = END_Y.load(Ordering::SeqCst);

            if SHIFT_AT_COMMIT.load(Ordering::SeqCst) {
                let dy = ey - sy;
                let w = (ex - sx).abs() as f64;
                if let Some(target) = aspect_target(w, dy.abs() as f64) {
                    let sign_y = if dy >= 0 { 1 } else { -1 };
                    ey = sy + sign_y * (w / target).round() as i32;
                }
            }

            let width = (ex - sx).abs();
            let height = (ey - sy).abs();

            if width < MIN_SELECTION_SIZE || height < MIN_SELECTION_SIZE {
                return SelectionResult::Cancelled;
            }

            let mut rect = Rectangle::normalize(sx, sy, ex, ey);
            if !rect.width.is_multiple_of(2) {
                rect.width = rect.width.saturating_add(1);
            }
            if !rect.height.is_multiple_of(2) {
                rect.height = rect.height.saturating_add(1);
            }
            SelectionResult::Region(rect)
        }
    }

    // everything the overlay draws over the dimmed frame, in window coordinates.
    // two equal views paint identical pixels
    #[derive(Debug, Clone, Copy, PartialEq)]
    struct OverlayView {
        // the selection or the hovered window, shown undimmed inside a border
        lit: Option<RECT>,
        labelled: bool,
        cursor: Option<(i32, i32)>,
        loupe: (i32, i32),
        zoom: i32,
    }

    fn current_view() -> OverlayView {
        let virt_x = VIRTUAL_X.load(Ordering::SeqCst);
        let virt_y = VIRTUAL_Y.load(Ordering::SeqCst);
        let width = SCREEN_WIDTH.load(Ordering::SeqCst);
        let height = SCREEN_HEIGHT.load(Ordering::SeqCst);

        let sx = START_X.load(Ordering::SeqCst);
        let sy = START_Y.load(Ordering::SeqCst);
        let ex = END_X.load(Ordering::SeqCst);
        let mut ey = END_Y.load(Ordering::SeqCst);

        if shift_held() {
            let dy = ey - sy;
            let w = (ex - sx).abs() as f64;
            if let Some(target) = aspect_target(w, dy.abs() as f64) {
                let sign_y = if dy >= 0 { 1 } else { -1 };
                ey = sy + sign_y * (w / target).round() as i32;
            }
        }

        let has_selection = DRAG_STARTED.load(Ordering::SeqCst)
            && ((ex - sx).abs() > CLICK_THRESHOLD || (ey - sy).abs() > CLICK_THRESHOLD);
        let labelled = MOUSE_DOWN.load(Ordering::SeqCst) || has_selection;
        let lit = if labelled {
            Some(RECT {
                left: sx.min(ex),
                top: sy.min(ey),
                right: sx.max(ex),
                bottom: sy.max(ey),
            })
        } else {
            hovered_window_rect()
        };

        let screen_cursor = POINT {
            x: CURSOR_X.load(Ordering::SeqCst),
            y: CURSOR_Y.load(Ordering::SeqCst),
        };
        let (x, y) = (screen_cursor.x - virt_x, screen_cursor.y - virt_y);
        // flip against the bounds of the monitor the cursor is
        // on, not the whole virtual desktop, so the loupe never
        // straddles a bezel onto a neighbouring monitor when
        // the cursor nears a non-outermost monitor edge
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let (mon_left, mon_top, mon_right, mon_bottom) = unsafe {
            let hmon = MonitorFromPoint(screen_cursor, MONITOR_DEFAULTTONEAREST);
            if GetMonitorInfoW(hmon, &mut mi).as_bool() {
                (
                    mi.rcMonitor.left - virt_x,
                    mi.rcMonitor.top - virt_y,
                    mi.rcMonitor.right - virt_x,
                    mi.rcMonitor.bottom - virt_y,
                )
            } else {
                (0, 0, width, height)
            }
        };
        let beside = |at: i32, low: i32, high: i32| {
            if at + 30 + MAGNIFIER_SIZE > high {
                (at - MAGNIFIER_SIZE - 30).max(low)
            } else {
                at + 30
            }
        };

        OverlayView {
            lit: lit.map(|r| RECT {
                left: r.left - virt_x,
                top: r.top - virt_y,
                right: r.right - virt_x,
                bottom: r.bottom - virt_y,
            }),
            labelled,
            cursor: ((0..width).contains(&x) && (0..height).contains(&y)).then_some((x, y)),
            loupe: (
                beside(x, mon_left, mon_right),
                beside(y, mon_top, mon_bottom),
            ),
            zoom: MAGNIFIER_ZOOM.load(Ordering::Relaxed).max(1),
        }
    }

    fn hovered_window_rect() -> Option<RECT> {
        let hovered = HOVERED_WINDOW.load(Ordering::SeqCst);
        if hovered == 0 {
            return None;
        }
        let hwnd = HWND(hovered as usize as *mut _);
        let mut rect = RECT::default();
        unsafe {
            let dwm_ok = DwmGetWindowAttribute(
                hwnd,
                DWMWA_EXTENDED_FRAME_BOUNDS,
                &mut rect as *mut RECT as *mut _,
                std::mem::size_of::<RECT>() as u32,
            )
            .is_ok();
            (dwm_ok || GetWindowRect(hwnd, &mut rect).is_ok()).then_some(rect)
        }
    }

    fn label_origin(lit: &RECT) -> (i32, i32) {
        let y = if lit.top > 20 {
            lit.top - 18
        } else {
            lit.bottom + 5
        };
        (lit.left + 5, y)
    }

    // areas that cover every pixel where the two views differ
    fn changed_areas(
        old: &OverlayView,
        new: &OverlayView,
        (width, height): (i32, i32),
    ) -> Vec<RECT> {
        let mut areas = Vec::new();
        let mut add = |left, top, right, bottom| {
            areas.push(RECT {
                left,
                top,
                right,
                bottom,
            })
        };
        if (old.lit, old.labelled) != (new.lit, new.labelled) {
            match (old.lit, new.lit) {
                (Some(a), Some(b)) => {
                    // a pixel on the same side of all four edges in both views
                    // looks the same, so only the strips the edges crossed change
                    let (left, right) = (a.left.min(b.left) - 1, a.right.max(b.right) + 1);
                    let (top, bottom) = (a.top.min(b.top) - 1, a.bottom.max(b.bottom) + 1);
                    for (from, to) in [(a.left, b.left), (a.right, b.right)] {
                        add(from.min(to) - 1, top, from.max(to) + 1, bottom);
                    }
                    for (from, to) in [(a.top, b.top), (a.bottom, b.bottom)] {
                        add(left, from.min(to) - 1, right, from.max(to) + 1);
                    }
                }
                (Some(r), None) | (None, Some(r)) => {
                    add(r.left - 1, r.top - 1, r.right + 1, r.bottom + 1)
                }
                (None, None) => {}
            }
            for lit in [old, new]
                .iter()
                .filter(|v| v.labelled)
                .filter_map(|v| v.lit)
            {
                let (x, y) = label_origin(&lit);
                add(x, y, x + LABEL_BOUNDS.0, y + LABEL_BOUNDS.1);
            }
        }
        if (old.cursor, old.loupe, old.zoom) != (new.cursor, new.loupe, new.zoom) {
            for view in [old, new] {
                if let Some((x, y)) = view.cursor {
                    add(0, y, width, y + 1);
                    add(x, 0, x + 1, height);
                    let (x, y) = view.loupe;
                    add(x, y, x + MAGNIFIER_SIZE, y + MAGNIFIER_SIZE);
                }
            }
        }
        areas
    }

    // a full repaint copies the whole desktop twice, too slow for every mouse
    // move on a large one, so only what the new view changes is invalidated
    unsafe fn refresh_overlay(hwnd: HWND) {
        let view = current_view();
        let old = recover_lock(&VIEW).replace(view);
        let size = (
            SCREEN_WIDTH.load(Ordering::SeqCst),
            SCREEN_HEIGHT.load(Ordering::SeqCst),
        );
        match old {
            Some(old) => {
                for area in changed_areas(&old, &view, size) {
                    let _ = InvalidateRect(Some(hwnd), Some(&area), false);
                }
            }
            None => {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        }
    }

    unsafe fn draw_overlay(back_dc: HDC, view: &OverlayView, width: i32, height: i32) {
        // Paint the background using the dimmed freeze-frame snapshot (DIM_DC)
        // so the user sees a perfectly color-accurate static desktop freeze-frame.
        if let Some(dc) = *DIM_DC.lock().unwrap() {
            if let Some(bmp) = *DIM_BITMAP.lock().unwrap() {
                let dim_dc = HDC(dc as *mut _);
                let old_bmp = SelectObject(dim_dc, HBITMAP(bmp as *mut _).into());
                let _ = BitBlt(back_dc, 0, 0, width, height, Some(dim_dc), 0, 0, SRCCOPY);
                SelectObject(dim_dc, old_bmp);
            }
        } else {
            let black_brush = CreateSolidBrush(windows::Win32::Foundation::COLORREF(0x00000000));
            let full = RECT {
                left: 0,
                top: 0,
                right: width,
                bottom: height,
            };
            FillRect(back_dc, &full, black_brush);
            let _ = DeleteObject(black_brush.into());
        }

        if let Some(lit) = view.lit {
            let RECT {
                left,
                top,
                right,
                bottom,
            } = lit;
            if let Some(dc) = *SCREEN_DC.lock().unwrap() {
                if let Some(bmp) = *SCREEN_BITMAP.lock().unwrap() {
                    let mem_dc = HDC(dc as *mut _);
                    let old_bmp = SelectObject(mem_dc, HBITMAP(bmp as *mut _).into());
                    let _ = BitBlt(
                        back_dc,
                        left,
                        top,
                        right - left,
                        bottom - top,
                        Some(mem_dc),
                        left,
                        top,
                        SRCCOPY,
                    );
                    SelectObject(mem_dc, old_bmp);
                }
            } else if view.labelled {
                let key_brush =
                    CreateSolidBrush(windows::Win32::Foundation::COLORREF(OVERLAY_COLORKEY));
                FillRect(back_dc, &lit, key_brush);
                let _ = DeleteObject(key_brush.into());
            }

            // 1px white outline only, no fill and no chroma. a 12%-alpha
            // white wash inside the hovered window made bright UI look
            // hazy and made the cursor target less obvious.
            let border_pen = CreatePen(
                PS_SOLID,
                1,
                windows::Win32::Foundation::COLORREF(0x00FFFFFF),
            );

            let old_pen = SelectObject(back_dc, border_pen.into());
            let hollow = GetStockObject(HOLLOW_BRUSH);
            let old_brush = SelectObject(back_dc, hollow);
            SetBkMode(back_dc, TRANSPARENT);

            let _ = GdiRectangle(back_dc, left, top, right, bottom);

            SelectObject(back_dc, old_pen);
            SelectObject(back_dc, old_brush);
            let _ = DeleteObject(border_pen.into());

            if view.labelled {
                let size_text = format!("{}x{}", right - left, bottom - top);
                let (text_x, text_y) = label_origin(&lit);

                SetTextColor(back_dc, windows::Win32::Foundation::COLORREF(0x00FFFFFF));
                SetBkColor(back_dc, windows::Win32::Foundation::COLORREF(0x00000000));
                SetBkMode(back_dc, OPAQUE);

                let text_wide: Vec<u16> = size_text.encode_utf16().collect();
                let _ = TextOutW(back_dc, text_x, text_y, &text_wide);
            }
        }

        if let Some((cursor_x, cursor_y)) = view.cursor {
            let crosshair_pen = CreatePen(
                PS_SOLID,
                1,
                windows::Win32::Foundation::COLORREF(0x00808080),
            );
            let old_pen = SelectObject(back_dc, crosshair_pen.into());
            SetBkMode(back_dc, TRANSPARENT);

            let _ = windows::Win32::Graphics::Gdi::MoveToEx(back_dc, 0, cursor_y, None);
            let _ = windows::Win32::Graphics::Gdi::LineTo(back_dc, cursor_x - 20, cursor_y);
            let _ = windows::Win32::Graphics::Gdi::MoveToEx(back_dc, cursor_x + 20, cursor_y, None);
            let _ = windows::Win32::Graphics::Gdi::LineTo(back_dc, width, cursor_y);

            let _ = windows::Win32::Graphics::Gdi::MoveToEx(back_dc, cursor_x, 0, None);
            let _ = windows::Win32::Graphics::Gdi::LineTo(back_dc, cursor_x, cursor_y - 20);
            let _ = windows::Win32::Graphics::Gdi::MoveToEx(back_dc, cursor_x, cursor_y + 20, None);
            let _ = windows::Win32::Graphics::Gdi::LineTo(back_dc, cursor_x, height);

            SelectObject(back_dc, old_pen);
            let _ = DeleteObject(crosshair_pen.into());

            if let Some(dc) = *SCREEN_DC.lock().unwrap() {
                if let Some(bmp) = *SCREEN_BITMAP.lock().unwrap() {
                    let mem_dc = HDC(dc as *mut _);
                    let old_bmp = SelectObject(mem_dc, HBITMAP(bmp as *mut _).into());

                    let (mag_x, mag_y) = view.loupe;
                    let src_size = MAGNIFIER_SIZE / view.zoom;
                    let src_x = (cursor_x - src_size / 2).max(0).min(width - src_size);
                    let src_y = (cursor_y - src_size / 2).max(0).min(height - src_size);

                    let _ = StretchBlt(
                        back_dc,
                        mag_x,
                        mag_y,
                        MAGNIFIER_SIZE,
                        MAGNIFIER_SIZE,
                        Some(mem_dc),
                        src_x,
                        src_y,
                        src_size,
                        src_size,
                        SRCCOPY,
                    );

                    SelectObject(mem_dc, old_bmp);

                    let border_pen = CreatePen(
                        PS_SOLID,
                        1,
                        windows::Win32::Foundation::COLORREF(0x00FFFFFF),
                    );
                    let old_pen = SelectObject(back_dc, border_pen.into());
                    let hollow = GetStockObject(HOLLOW_BRUSH);
                    let old_brush = SelectObject(back_dc, hollow);
                    let _ = GdiRectangle(
                        back_dc,
                        mag_x,
                        mag_y,
                        mag_x + MAGNIFIER_SIZE,
                        mag_y + MAGNIFIER_SIZE,
                    );

                    let center_pen = CreatePen(
                        PS_SOLID,
                        1,
                        windows::Win32::Foundation::COLORREF(0x00808080),
                    );
                    SelectObject(back_dc, center_pen.into());
                    let cx = mag_x + MAGNIFIER_SIZE / 2;
                    let cy = mag_y + MAGNIFIER_SIZE / 2;
                    let _ = windows::Win32::Graphics::Gdi::MoveToEx(back_dc, cx - 10, cy, None);
                    let _ = windows::Win32::Graphics::Gdi::LineTo(back_dc, cx + 10, cy);
                    let _ = windows::Win32::Graphics::Gdi::MoveToEx(back_dc, cx, cy - 10, None);
                    let _ = windows::Win32::Graphics::Gdi::LineTo(back_dc, cx, cy + 10);

                    SelectObject(back_dc, old_pen);
                    SelectObject(back_dc, old_brush);
                    let _ = DeleteObject(border_pen.into());
                    let _ = DeleteObject(center_pen.into());
                }
            }
        }
    }

    unsafe extern "system" fn unified_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_PAINT => {
                // BeginPaint clears the update region, so read it first
                let damage = CreateRectRgn(0, 0, 0, 0);
                let damaged = GetUpdateRgn(hwnd, damage, false) != RGN_ERROR;
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);

                let view = *recover_lock(&VIEW).get_or_insert_with(current_view);
                let width = SCREEN_WIDTH.load(Ordering::SeqCst);
                let height = SCREEN_HEIGHT.load(Ordering::SeqCst);

                // compose the whole frame into a back buffer, then BitBlt once
                // to the window. The back buffer is cached for the life of the
                // selector — recreating it every paint allocated ~32 MB of GDI
                // memory per frame on 4K displays and caused visible flicker
                // under fast mouse movement.
                let (back_dc, _back_bmp) = {
                    let mut dc_guard = BACK_DC.lock().unwrap();
                    let mut bmp_guard = BACK_BITMAP.lock().unwrap();
                    if dc_guard.is_none() {
                        let dc = CreateCompatibleDC(Some(hdc));
                        let bmp = create_32bpp_dib(width, height).unwrap_or_default();
                        SelectObject(dc, bmp.into());
                        *dc_guard = Some(dc.0 as isize);
                        *bmp_guard = Some(bmp.0 as isize);
                    }
                    (
                        HDC(dc_guard.unwrap() as *mut _),
                        HBITMAP(bmp_guard.unwrap() as *mut _),
                    )
                };

                SelectClipRgn(back_dc, damaged.then_some(damage));
                let _ = DeleteObject(damage.into());
                draw_overlay(back_dc, &view, width, height);

                // single blit of the composited frame.
                let _ = BitBlt(hdc, 0, 0, width, height, Some(back_dc), 0, 0, SRCCOPY);

                // back_dc / back_bmp are cached for the life of the selector
                // window; they're freed in WM_DESTROY, not here.

                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let mouse_down = MOUSE_DOWN.load(Ordering::SeqCst);
                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);

                CURSOR_X.store(pt.x, Ordering::SeqCst);
                CURSOR_Y.store(pt.y, Ordering::SeqCst);

                if mouse_down {
                    END_X.store(pt.x, Ordering::SeqCst);
                    END_Y.store(pt.y, Ordering::SeqCst);
                } else {
                    let cached_opt = if ctrl_held() {
                        find_child_window_at_point(pt)
                    } else {
                        find_window_at_point(pt)
                    };
                    if let Some(cached) = cached_opt {
                        HOVERED_WINDOW.store(cached.hwnd as u32, Ordering::SeqCst);
                    } else {
                        HOVERED_WINDOW.store(0, Ordering::SeqCst);
                    }
                }
                refresh_overlay(hwnd);
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                let mut pt = POINT::default();
                GetCursorPos(&mut pt).ok();
                if alt_held() {
                    if let Some(dc) = *SCREEN_DC.lock().unwrap() {
                        let virt_x = VIRTUAL_X.load(Ordering::SeqCst);
                        let virt_y = VIRTUAL_Y.load(Ordering::SeqCst);
                        let mem_dc = HDC(dc as *mut _);
                        if let Some(bmp) = *SCREEN_BITMAP.lock().unwrap() {
                            let old_bmp = SelectObject(mem_dc, HBITMAP(bmp as *mut _).into());
                            let color = windows::Win32::Graphics::Gdi::GetPixel(
                                mem_dc,
                                pt.x - virt_x,
                                pt.y - virt_y,
                            );
                            SelectObject(mem_dc, old_bmp);
                            let r = (color.0 & 0xFF) as u32;
                            let g = ((color.0 >> 8) & 0xFF) as u32;
                            let b = ((color.0 >> 16) & 0xFF) as u32;
                            PICKED_R.store(r, Ordering::SeqCst);
                            PICKED_G.store(g, Ordering::SeqCst);
                            PICKED_B.store(b, Ordering::SeqCst);
                            PICKED_COLOR_SET.store(true, Ordering::SeqCst);
                        }
                    }
                    SELECTING.store(false, Ordering::SeqCst);
                    PostQuitMessage(0);
                    return LRESULT(0);
                }
                START_X.store(pt.x, Ordering::SeqCst);
                START_Y.store(pt.y, Ordering::SeqCst);
                END_X.store(pt.x, Ordering::SeqCst);
                END_Y.store(pt.y, Ordering::SeqCst);
                MOUSE_DOWN.store(true, Ordering::SeqCst);
                DRAG_STARTED.store(true, Ordering::SeqCst);
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                if MOUSE_DOWN.load(Ordering::SeqCst) {
                    let mut pt = POINT::default();
                    GetCursorPos(&mut pt).ok();
                    END_X.store(pt.x, Ordering::SeqCst);
                    END_Y.store(pt.y, Ordering::SeqCst);
                    MOUSE_DOWN.store(false, Ordering::SeqCst);
                    // remember the aspect-snap modifier at release time so the
                    // committed rect matches the last painted (snapped) one
                    SHIFT_AT_COMMIT.store(shift_held(), Ordering::SeqCst);

                    let sx = START_X.load(Ordering::SeqCst);
                    let sy = START_Y.load(Ordering::SeqCst);
                    let ex = END_X.load(Ordering::SeqCst);
                    let ey = END_Y.load(Ordering::SeqCst);

                    let dx = (ex - sx).abs();
                    let dy = (ey - sy).abs();

                    if dx <= CLICK_THRESHOLD && dy <= CLICK_THRESHOLD {
                        let cached_opt = if ctrl_held() {
                            find_child_window_at_point(pt)
                        } else {
                            find_window_at_point(pt)
                        };
                        if let Some(cached) = cached_opt {
                            WINDOW_SELECTED.store(cached.hwnd as u32, Ordering::SeqCst);
                        }
                        SELECTING.store(false, Ordering::SeqCst);
                        PostQuitMessage(0);
                    } else {
                        // Ctrl is the fine-tune modifier: holding it on release
                        // keeps the overlay open for arrow adjustment. Shift is
                        // only aspect-snap, so releasing with Shift held commits
                        // the snapped selection instead of leaving it uncommitted.
                        if !ctrl_held() {
                            SELECTING.store(false, Ordering::SeqCst);
                            PostQuitMessage(0);
                        }
                    }
                }
                LRESULT(0)
            }
            WM_KEYDOWN => {
                let key = wparam.0 as i32;
                if key == VK_ESCAPE.0 as i32 {
                    CANCELLED.store(true, Ordering::SeqCst);
                    SELECTING.store(false, Ordering::SeqCst);
                    PostQuitMessage(0);
                } else if key == VK_RETURN.0 as i32 || key == VK_SPACE.0 as i32 {
                    let sx = START_X.load(Ordering::SeqCst);
                    let sy = START_Y.load(Ordering::SeqCst);
                    let ex = END_X.load(Ordering::SeqCst);
                    let ey = END_Y.load(Ordering::SeqCst);
                    let has_selection = DRAG_STARTED.load(Ordering::SeqCst)
                        && ((ex - sx).abs() > CLICK_THRESHOLD || (ey - sy).abs() > CLICK_THRESHOLD);
                    if !has_selection {
                        FULLSCREEN.store(true, Ordering::SeqCst);
                    }
                    // capture aspect-snap at the moment of the Enter commit too
                    SHIFT_AT_COMMIT.store(shift_held(), Ordering::SeqCst);
                    SELECTING.store(false, Ordering::SeqCst);
                    PostQuitMessage(0);
                } else if key == VK_LEFT.0 as i32
                    || key == VK_RIGHT.0 as i32
                    || key == VK_UP.0 as i32
                    || key == VK_DOWN.0 as i32
                {
                    let mut pt = POINT::default();
                    let _ = GetCursorPos(&mut pt);

                    let dx = if key == VK_LEFT.0 as i32 {
                        -1
                    } else if key == VK_RIGHT.0 as i32 {
                        1
                    } else {
                        0
                    };
                    let dy = if key == VK_UP.0 as i32 {
                        -1
                    } else if key == VK_DOWN.0 as i32 {
                        1
                    } else {
                        0
                    };

                    let shift = shift_held();
                    let ctrl = ctrl_held();

                    if MOUSE_DOWN.load(Ordering::SeqCst) {
                        if ctrl && shift {
                            // ctrl + shift adjusts start point
                            let new_start_x = START_X.load(Ordering::SeqCst) + dx;
                            let new_start_y = START_Y.load(Ordering::SeqCst) + dy;
                            START_X.store(new_start_x, Ordering::SeqCst);
                            START_Y.store(new_start_y, Ordering::SeqCst);
                        } else if ctrl {
                            // ctrl alone shifts the whole selection (moves start and end)
                            let sx = START_X.load(Ordering::SeqCst);
                            let sy = START_Y.load(Ordering::SeqCst);
                            let ex = END_X.load(Ordering::SeqCst);
                            let ey = END_Y.load(Ordering::SeqCst);
                            START_X.store(sx + dx, Ordering::SeqCst);
                            START_Y.store(sy + dy, Ordering::SeqCst);
                            END_X.store(ex + dx, Ordering::SeqCst);
                            END_Y.store(ey + dy, Ordering::SeqCst);
                            let _ = SetCursorPos(ex + dx, ey + dy);
                        } else {
                            // shift or normal adjusts end point
                            let new_end_x = END_X.load(Ordering::SeqCst) + dx;
                            let new_end_y = END_Y.load(Ordering::SeqCst) + dy;
                            END_X.store(new_end_x, Ordering::SeqCst);
                            END_Y.store(new_end_y, Ordering::SeqCst);
                            let _ = SetCursorPos(new_end_x, new_end_y);
                        }
                    } else if ctrl && shift {
                        // Adjust top-left (start) boundary
                        let sx = START_X.load(Ordering::SeqCst);
                        let sy = START_Y.load(Ordering::SeqCst);
                        if DRAG_STARTED.load(Ordering::SeqCst) {
                            START_X.store(sx + dx, Ordering::SeqCst);
                            START_Y.store(sy + dy, Ordering::SeqCst);
                        }
                    } else if shift {
                        // Adjust bottom-right (end) boundary
                        let cur_x = CURSOR_X.load(Ordering::SeqCst);
                        let cur_y = CURSOR_Y.load(Ordering::SeqCst);
                        if !DRAG_STARTED.load(Ordering::SeqCst) {
                            // no selection yet — seed it at the cursor
                            START_X.store(cur_x, Ordering::SeqCst);
                            START_Y.store(cur_y, Ordering::SeqCst);
                            END_X.store(cur_x + dx, Ordering::SeqCst);
                            END_Y.store(cur_y + dy, Ordering::SeqCst);
                            DRAG_STARTED.store(true, Ordering::SeqCst);
                            let _ = SetCursorPos(cur_x + dx, cur_y + dy);
                        } else {
                            let new_end_x = END_X.load(Ordering::SeqCst) + dx;
                            let new_end_y = END_Y.load(Ordering::SeqCst) + dy;
                            END_X.store(new_end_x, Ordering::SeqCst);
                            END_Y.store(new_end_y, Ordering::SeqCst);
                            let _ = SetCursorPos(new_end_x, new_end_y);
                        }
                    } else if ctrl {
                        // Move entire selection
                        let sx = START_X.load(Ordering::SeqCst);
                        let sy = START_Y.load(Ordering::SeqCst);
                        let ex = END_X.load(Ordering::SeqCst);
                        let ey = END_Y.load(Ordering::SeqCst);
                        if DRAG_STARTED.load(Ordering::SeqCst) {
                            START_X.store(sx + dx, Ordering::SeqCst);
                            START_Y.store(sy + dy, Ordering::SeqCst);
                            END_X.store(ex + dx, Ordering::SeqCst);
                            END_Y.store(ey + dy, Ordering::SeqCst);
                            let mut cur_pt = POINT::default();
                            let _ = GetCursorPos(&mut cur_pt);
                            let _ = SetCursorPos(cur_pt.x + dx, cur_pt.y + dy);
                        } else {
                            // No selection: just move cursor
                            let new_x = pt.x + dx;
                            let new_y = pt.y + dy;
                            let _ = SetCursorPos(new_x, new_y);
                            CURSOR_X.store(new_x, Ordering::SeqCst);
                            CURSOR_Y.store(new_y, Ordering::SeqCst);
                        }
                    } else {
                        // Move cursor only
                        let new_x = pt.x + dx;
                        let new_y = pt.y + dy;
                        let _ = SetCursorPos(new_x, new_y);
                        CURSOR_X.store(new_x, Ordering::SeqCst);
                        CURSOR_Y.store(new_y, Ordering::SeqCst);
                    }
                    refresh_overlay(hwnd);
                }
                LRESULT(0)
            }
            WM_MOUSEWHEEL => {
                let delta = (wparam.0 >> 16) as i16;
                let current = MAGNIFIER_ZOOM.load(Ordering::Relaxed);
                let new_zoom = if delta > 0 {
                    (current + 1).min(30)
                } else {
                    (current - 1).max(2)
                };
                MAGNIFIER_ZOOM.store(new_zoom, Ordering::Relaxed);
                refresh_overlay(hwnd);
                LRESULT(0)
            }
            WM_RBUTTONDOWN => {
                CANCELLED.store(true, Ordering::SeqCst);
                SELECTING.store(false, Ordering::SeqCst);
                PostQuitMessage(0);
                LRESULT(0)
            }
            WM_DESTROY => {
                // release every selector resource even when teardown follows
                // an interrupted capture or a poisoned state lock
                unsafe {
                    cleanup_selector_resources();
                }
                SELECTING.store(false, Ordering::SeqCst);
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }

    // Capture each monitor via the DXGI HDR pipeline and composite into a
    // single virtual-screen DIB. Used as the overlay preview snapshot
    // when the user is on an HDR display so the preview doesn't show the
    // GDI-clipped (washed-out white) version. Returns None on any failure
    // so the caller can fall back to GDI BitBlt.
    fn capture_virtual_screen_hdr_to_dib(
        virt_x: i32,
        virt_y: i32,
        virt_width: i32,
        virt_height: i32,
    ) -> Option<HBITMAP> {
        use crate::capture::HdrCapture;
        use windows::Win32::Graphics::Gdi::{
            CreateDIBSection, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
        };

        let monitors = crate::capture::list_monitors().ok()?;
        if monitors.is_empty() {
            return None;
        }

        // top-down 32bpp DIB so memcpy lands at predictable offsets and
        // GDI reads pixels in the right order for SelectObject + BitBlt.
        let mut bi: BITMAPINFO = unsafe { std::mem::zeroed() };
        bi.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: virt_width,
            biHeight: -virt_height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        };

        let mut bits_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
        let hbmp =
            unsafe { CreateDIBSection(None, &bi, DIB_RGB_COLORS, &mut bits_ptr, None, 0) }.ok()?;
        if hbmp.is_invalid() || bits_ptr.is_null() {
            return None;
        }

        let row_stride = (virt_width as usize) * 4;
        let total_bytes = row_stride * (virt_height as usize);
        // initialise to opaque black so monitors that fail capture don't
        // show random heap noise.
        unsafe {
            std::ptr::write_bytes(bits_ptr as *mut u8, 0, total_bytes);
        }

        let mut any_ok = false;
        for monitor in &monitors {
            let mx = monitor.x;
            let my = monitor.y;
            let mw = monitor.width as i32;
            let mh = monitor.height as i32;
            let center = (mx + mw / 2, my + mh / 2);
            let img = match HdrCapture::new().capture_with_hdr_at(Some(center)) {
                Ok((img, _)) => img,
                Err(_) => continue,
            };
            // blit the tonemapped pixels into the right place in the DIB.
            // RgbaImage is RGBA; GDI 32bpp DIB is BGRA. swap on copy.
            let img_w = img.width() as i32;
            let img_h = img.height() as i32;
            let dst_x0 = mx - virt_x;
            let dst_y0 = my - virt_y;
            for row in 0..img_h.min(mh) {
                let dst_y = dst_y0 + row;
                if dst_y < 0 || dst_y >= virt_height {
                    continue;
                }
                let src_row_offset = (row as usize) * (img_w as usize) * 4;
                for col in 0..img_w.min(mw) {
                    let dst_x = dst_x0 + col;
                    if dst_x < 0 || dst_x >= virt_width {
                        continue;
                    }
                    let src = src_row_offset + (col as usize) * 4;
                    let dst = (dst_y as usize) * row_stride + (dst_x as usize) * 4;
                    let pixels = img.as_raw();
                    if src + 3 >= pixels.len() {
                        continue;
                    }
                    unsafe {
                        let p = bits_ptr as *mut u8;
                        *p.add(dst) = pixels[src + 2]; // B
                        *p.add(dst + 1) = pixels[src + 1]; // G
                        *p.add(dst + 2) = pixels[src]; // R
                        *p.add(dst + 3) = 255;
                    }
                }
            }
            any_ok = true;
        }

        if !any_ok {
            unsafe {
                let _ = windows::Win32::Graphics::Gdi::DeleteObject(hbmp.into());
            }
            return None;
        }

        Some(hbmp)
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use windows::Win32::Graphics::Gdi::{
            CombineRgn, CreateRectRgnIndirect, GdiFlush, GetObjectW, DIBSECTION, RGN_OR,
        };

        // tests that touch the selector's statics take turns
        static STATICS: Mutex<()> = Mutex::new(());

        #[test]
        fn cleanup_guard_resets_selector_state_without_a_window() {
            let _turn = recover_lock(&STATICS);
            SELECTING.store(true, Ordering::SeqCst);
            let cleanup = SelectorCleanup::new();
            drop(cleanup);
            assert!(!SELECTING.load(Ordering::SeqCst));
        }

        unsafe fn canvas(width: i32, height: i32) -> (HDC, HBITMAP, *const u32) {
            let dc = CreateCompatibleDC(None);
            let bitmap = create_32bpp_dib(width, height).unwrap();
            SelectObject(dc, bitmap.into());
            let mut info = DIBSECTION::default();
            GetObjectW(
                bitmap.into(),
                std::mem::size_of::<DIBSECTION>() as i32,
                Some(&mut info as *mut DIBSECTION as *mut _),
            );
            (dc, bitmap, info.dsBm.bmBits as *const u32)
        }

        #[test]
        fn repainting_changed_areas_matches_a_full_repaint() {
            const SIZE: (i32, i32) = (900, 600);
            let _turn = recover_lock(&STATICS);
            let _cleanup = SelectorCleanup::new();
            let frame = image::RgbaImage::from_fn(SIZE.0 as u32, SIZE.1 as u32, |x, y| {
                image::Rgba([(x * 7 + y) as u8, (y * 3) as u8, (x ^ y) as u8, 255])
            });
            let rect = |left, top, right, bottom| {
                Some(RECT {
                    left,
                    top,
                    right,
                    bottom,
                })
            };
            let lit = [
                None,
                rect(100, 100, 100, 100),
                rect(100, 100, 101, 180),
                rect(100, 100, 420, 330),
                rect(100, 100, 421, 329),
                rect(60, 12, 100, 100),
                rect(-8, -8, 908, 608),
                rect(600, 400, 899, 599),
            ];
            let cursors = [None, Some((0, 0)), Some((420, 330)), Some((899, 599))];
            let mut views = Vec::new();
            for (i, lit) in lit.into_iter().enumerate() {
                for labelled in [false, true] {
                    let cursor = cursors[(i + labelled as usize) % cursors.len()];
                    views.push(OverlayView {
                        lit,
                        labelled: labelled && lit.is_some(),
                        cursor,
                        loupe: cursor.map_or((0, 0), |(x, y)| (x - 150, y + 30)),
                        zoom: 2 + i as i32,
                    });
                }
            }

            unsafe {
                *recover_lock(&SCREEN_BITMAP) =
                    create_gdi_bitmap_from_image(&frame).map(|bitmap| bitmap.0 as isize);
                *recover_lock(&DIM_BITMAP) =
                    create_dim_gdi_bitmap_from_image(&frame, 95).map(|bitmap| bitmap.0 as isize);
                *recover_lock(&SCREEN_DC) = Some(CreateCompatibleDC(None).0 as isize);
                *recover_lock(&DIM_DC) = Some(CreateCompatibleDC(None).0 as isize);

                let (partial, partial_bitmap, partial_bits) = canvas(SIZE.0, SIZE.1);
                let (full, full_bitmap, full_bits) = canvas(SIZE.0, SIZE.1);
                let pixels = |bits| std::slice::from_raw_parts(bits, (SIZE.0 * SIZE.1) as usize);
                for old in &views {
                    for new in &views {
                        SelectClipRgn(partial, None);
                        draw_overlay(partial, old, SIZE.0, SIZE.1);
                        let damage = CreateRectRgn(0, 0, 0, 0);
                        for area in changed_areas(old, new, SIZE) {
                            let part = CreateRectRgnIndirect(&area);
                            CombineRgn(Some(damage), Some(damage), Some(part), RGN_OR);
                            let _ = DeleteObject(part.into());
                        }
                        SelectClipRgn(partial, Some(damage));
                        let _ = DeleteObject(damage.into());
                        draw_overlay(partial, new, SIZE.0, SIZE.1);
                        draw_overlay(full, new, SIZE.0, SIZE.1);
                        let _ = GdiFlush();
                        assert!(
                            pixels(partial_bits) == pixels(full_bits),
                            "stale pixels going from {old:?} to {new:?}"
                        );
                    }
                }
                for (dc, bitmap) in [(partial, partial_bitmap), (full, full_bitmap)] {
                    let _ = DeleteDC(dc);
                    let _ = DeleteObject(bitmap.into());
                }
            }
        }
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
mod fallback_impl {
    use super::*;

    pub fn select(_frozen_frame: Option<std::sync::Arc<image::RgbaImage>>) -> SelectionResult {
        SelectionResult::FullScreen
    }
}

pub struct UnifiedSelector;

impl UnifiedSelector {
    #[cfg(windows)]
    pub fn select(frozen_frame: Option<std::sync::Arc<image::RgbaImage>>) -> SelectionResult {
        windows_impl::select(frozen_frame)
    }

    #[cfg(target_os = "linux")]
    pub fn select(frozen_frame: Option<std::sync::Arc<image::RgbaImage>>) -> SelectionResult {
        super::linux::select(frozen_frame)
    }

    #[cfg(not(any(windows, target_os = "linux")))]
    pub fn select(frozen_frame: Option<std::sync::Arc<image::RgbaImage>>) -> SelectionResult {
        fallback_impl::select(frozen_frame)
    }

    #[cfg(windows)]
    pub fn active_selector_active() -> bool {
        windows_impl::active_selector_active()
    }

    #[cfg(target_os = "linux")]
    pub fn active_selector_active() -> bool {
        super::linux::active_selector_active()
    }

    #[cfg(not(any(windows, target_os = "linux")))]
    pub fn active_selector_active() -> bool {
        false
    }

    #[cfg(windows)]
    pub fn cancel_active_selection() {
        windows_impl::cancel_active_selection();
    }

    #[cfg(target_os = "linux")]
    pub fn cancel_active_selection() {
        super::linux::cancel_active_selection();
    }

    #[cfg(not(any(windows, target_os = "linux")))]
    pub fn cancel_active_selection() {}

    /// kick off window enumeration on a background thread ahead of select() so
    /// it overlaps the freeze-frame capture. safe to call even if the resulting
    /// selection never materialises — the work is simply discarded.
    #[cfg(windows)]
    pub fn prewarm_window_list() {
        windows_impl::prewarm_window_list();
    }

    #[cfg(target_os = "linux")]
    pub fn prewarm_window_list() {
        super::linux::prewarm_window_list();
    }

    #[cfg(not(any(windows, target_os = "linux")))]
    pub fn prewarm_window_list() {}
}
