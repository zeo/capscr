// one recording session: the armed frame (windows), the running clock with
// its pauses, and the "recbar" control window that mirrors both

use crate::capture::Rectangle;
use crate::config::CaptureTask;
use crate::recording::PauseClock;
use crate::state::app_state;
use ceri::AppHandle;
use serde::Serialize;
use std::sync::Mutex;
use std::time::Instant;

#[cfg(windows)]
use crate::overlay::recording::{windows_impl as frame, FrameEvent, FrameMode};

#[cfg(any(windows, test))]
mod lease;

pub const LABEL: &str = "recbar";

struct Session {
    task: CaptureTask,
    region: Rectangle,
    // none while the frame is armed and nothing records yet
    clock: Option<(Instant, PauseClock)>,
}

static SESSION: Mutex<Option<Session>> = Mutex::new(None);

#[derive(Clone, Serialize)]
pub struct BarState {
    mode: &'static str,
    active_ms: u64,
    width: u32,
    height: u32,
}

fn snapshot() -> BarState {
    let session = SESSION.lock().unwrap();
    let Some(s) = session.as_ref() else {
        return BarState {
            mode: "idle",
            active_ms: 0,
            width: 0,
            height: 0,
        };
    };
    let (mode, active_ms) = match &s.clock {
        None => ("armed", 0),
        Some((start, clock)) => (
            if clock.is_paused() {
                "paused"
            } else {
                "recording"
            },
            clock.active(*start, Instant::now()).as_millis() as u64,
        ),
    };
    BarState {
        mode,
        active_ms,
        width: s.region.width,
        height: s.region.height,
    }
}

fn publish(app: &AppHandle) {
    app.emit_to(LABEL, "recbar://state", snapshot());
}

pub fn armed_task_id() -> Option<String> {
    SESSION
        .lock()
        .unwrap()
        .as_ref()
        .filter(|s| s.clock.is_none())
        .map(|s| s.task.id.clone())
}

#[cfg(windows)]
fn moved(app: &AppHandle, region: Rectangle) {
    if let Some(s) = SESSION.lock().unwrap().as_mut() {
        s.region = region;
    }
    if let Some(recorder) = app_state().gif_recorder.lock().unwrap().as_ref() {
        recorder.set_region(region);
    }
    place_bar(region);
    publish(app);
}

// shows the selected region as an adjustable frame; REC, Enter or the task
// hotkey starts the recording, Esc or the bar's close button drops it
#[cfg(windows)]
pub fn arm(app: &AppHandle, task: &CaptureTask, region: Rectangle) {
    *SESSION.lock().unwrap() = Some(Session {
        task: task.clone(),
        region,
        clock: None,
    });
    let handle = app.clone();
    frame::arm(
        region,
        Box::new(move |event| match event {
            FrameEvent::Moved(region) => moved(&handle, region),
            FrameEvent::Record => {
                let handle = handle.clone();
                std::thread::spawn(move || record(&handle));
            }
            FrameEvent::Cancel => cancel(&handle),
        }),
    );
    place_bar(region);
    publish(app);
}

pub fn record(app: &AppHandle) {
    let Some(session) = SESSION.lock().unwrap().take_if(|s| s.clock.is_none()) else {
        return;
    };
    #[cfg(windows)]
    let region = frame::region();
    #[cfg(not(windows))]
    let region = session.region;
    if let Err(e) = crate::commands::start_gif_recording(&session.task, app, region) {
        tracing::warn!("recording '{}' failed to start: {e:#}", session.task.id);
        crate::commands::emit_error(app, "recording", &format!("could not start recording: {e}"));
        finish(app);
    }
}

// called once the recorder runs, in place of the old overlay start
pub fn begin(app: &AppHandle, task: &CaptureTask, region: Rectangle) {
    *SESSION.lock().unwrap() = Some(Session {
        task: task.clone(),
        region,
        clock: Some((Instant::now(), PauseClock::default())),
    });
    #[cfg(windows)]
    {
        frame::set_mode(FrameMode::Recording);
        // the frame may have moved between REC and the recorder starting
        moved(app, frame::region());
    }
    #[cfg(not(windows))]
    {
        crate::overlay::RecordingOverlay::start(region);
        publish(app);
    }
}

pub fn set_paused(app: &AppHandle, paused: bool) {
    {
        let mut session = SESSION.lock().unwrap();
        let Some((_, clock)) = session.as_mut().and_then(|s| s.clock.as_mut()) else {
            return;
        };
        clock.update(paused, Instant::now());
    }
    if let Some(recorder) = app_state().gif_recorder.lock().unwrap().as_ref() {
        recorder.set_paused(paused);
    }
    #[cfg(windows)]
    frame::set_mode(if paused {
        FrameMode::Paused
    } else {
        FrameMode::Recording
    });
    publish(app);
}

pub fn toggle_pause(app: &AppHandle) {
    let paused = SESSION
        .lock()
        .unwrap()
        .as_ref()
        .and_then(|s| s.clock.as_ref())
        .map(|(_, clock)| clock.is_paused());
    if let Some(paused) = paused {
        set_paused(app, !paused);
    }
}

pub fn cancel(app: &AppHandle) {
    if armed_task_id().is_some() {
        finish(app);
    }
}

pub fn finish(app: &AppHandle) {
    let mut session = SESSION.lock().unwrap();
    *session = None;
    // Invalidate this use before another trigger can see an empty session.
    #[cfg(windows)]
    let ticket = bar::idle();
    drop(session);
    crate::overlay::RecordingOverlay::stop();
    #[cfg(windows)]
    hide_bar();
    publish(app);
    #[cfg(windows)]
    bar::release_later(app, ticket);
}

pub fn recbar_status() -> BarState {
    snapshot()
}

pub fn recbar_record(app: AppHandle) {
    record(&app);
}

pub fn recbar_pause(app: AppHandle, paused: bool) {
    set_paused(&app, paused);
}

pub fn recbar_cancel(app: AppHandle) {
    cancel(&app);
}

// resizes the frame around its centre; 0x0 fills the monitor it sits on
pub fn recbar_preset(width: u32, height: u32) {
    #[cfg(windows)]
    {
        let current = frame::region();
        let (cx, cy) = (
            current.x + current.width as i32 / 2,
            current.y + current.height as i32 / 2,
        );
        let monitors = crate::capture::list_monitors().unwrap_or_default();
        let Some(m) = monitors
            .iter()
            .find(|m| {
                cx >= m.x && cy >= m.y && cx < m.x + m.width as i32 && cy < m.y + m.height as i32
            })
            .or(monitors.first())
        else {
            return;
        };
        let bounds = Rectangle::new(m.x, m.y, m.width, m.height);
        let next = if width == 0 || height == 0 {
            bounds
        } else {
            let (w, h) = (width.min(m.width), height.min(m.height));
            crate::overlay::recording::clamp_into(
                Rectangle::new(cx - w as i32 / 2, cy - h as i32 / 2, w, h),
                bounds,
                0,
            )
        };
        frame::set_region(next);
    }
    #[cfg(not(windows))]
    let _ = (width, height);
}

#[cfg(windows)]
mod bar {
    use super::*;
    use std::sync::atomic::{AtomicIsize, Ordering};
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowRect, IsWindowVisible, SetWindowPos, ShowWindowAsync, HWND_TOPMOST,
        SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOSIZE, SWP_SHOWWINDOW, SW_HIDE,
    };

    // logical size; keep in sync with .recbar-wide in shared.css
    const BAR_W: u32 = 300;
    const BAR_H: u32 = 36;

    // read once the window is open, so the frame thread never waits on the loop
    static BAR_HWND: AtomicIsize = AtomicIsize::new(0);

    static LEASE: Mutex<lease::Lease> = Mutex::new(lease::Lease::new());

    pub fn prewarm(app: &AppHandle) {
        if LEASE.lock().unwrap().acquire() {
            ensure_open(app);
        }
    }

    pub fn closed(app: &AppHandle) {
        BAR_HWND.store(0, Ordering::SeqCst);
        if LEASE.lock().unwrap().closed() {
            ensure_open(app);
        }
    }

    pub(super) fn idle() -> u64 {
        LEASE.lock().unwrap().idle()
    }

    fn release_enabled() -> bool {
        app_state()
            .config
            .lock()
            .unwrap()
            .ui
            .free_memory_when_hidden
    }

    pub fn selection_cancelled(app: &AppHandle) {
        release_later(app, idle());
    }

    pub(super) fn release_later(app: &AppHandle, ticket: u64) {
        if !release_enabled() {
            return;
        }
        // Keep quick retries warm. Recheck the preference and the native
        // window, then reserve the close before dispatching it to the UI.
        let app = app.clone();
        crate::runtime().spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
            if !release_enabled() || SESSION.lock().unwrap().is_some() {
                return;
            }
            let (Some(windows), Some(handle)) = (app.windows(), hwnd()) else {
                return;
            };
            if unsafe { IsWindowVisible(handle).as_bool() } {
                return;
            }
            {
                let mut lease = LEASE.lock().unwrap();
                if !lease.retire(ticket) {
                    return;
                }
                BAR_HWND.store(0, Ordering::SeqCst);
            }
            windows.close(LABEL);
        });
    }

    fn ensure_open(app: &AppHandle) {
        let Some(windows) = app.windows() else {
            return;
        };
        if windows.state(LABEL).is_some() {
            return;
        }
        windows.open(ceri::WindowConfig {
            label: LABEL.to_string(),
            title: "capscr recording".to_string(),
            width: BAR_W,
            height: BAR_H,
            minimum_width: 1,
            minimum_height: 1,
            start_url: "/recbar.html".to_string(),
            decorations: false,
            resizable: false,
            visible: false,
            always_on_top: true,
            skip_taskbar: true,
            shadow: false,
            focused: false,
            // keeps the bar out of the recording it controls
            content_protected: true,
            ..ceri::WindowConfig::default()
        });
    }

    pub fn opened(app: &AppHandle) {
        let handle = app
            .windows()
            .and_then(|windows| windows.state(LABEL)?.handle);
        if let Some(ceri::NativeHandle::Win32 { hwnd }) = handle {
            BAR_HWND.store(hwnd, Ordering::SeqCst);
            // a quick selection can arm or start recording before the window
            // exists. use the current region, and never show a cancelled session
            if let Some(session) = SESSION.lock().unwrap().as_ref() {
                place_bar(session.region);
            }
        }
    }

    fn hwnd() -> Option<HWND> {
        let raw = BAR_HWND.load(Ordering::SeqCst);
        (raw != 0).then_some(HWND(raw as *mut _))
    }

    // async so a drag on the frame thread never waits on the webview's thread
    pub fn place_bar(region: Rectangle) {
        let Some(hwnd) = hwnd() else { return };
        let mut rect = RECT::default();
        unsafe {
            let _ = GetWindowRect(hwnd, &mut rect);
        }
        let b = frame::band();
        let outer = Rectangle::new(
            region.x - b,
            region.y - b,
            region.width + b as u32 * 2,
            region.height + b as u32 * 2,
        );
        let monitors = crate::capture::list_monitors().unwrap_or_default();
        let size = (rect.right - rect.left, rect.bottom - rect.top);
        let (x, y) = crate::overlay::recording::bar_position(outer, size, &monitors, true);
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                x,
                y,
                0,
                0,
                SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_ASYNCWINDOWPOS,
            );
        }
    }

    pub fn hide_bar() {
        if let Some(hwnd) = hwnd() {
            unsafe {
                let _ = ShowWindowAsync(hwnd, SW_HIDE);
            }
        }
    }
}

#[cfg(windows)]
pub use bar::{closed, opened, prewarm, selection_cancelled};
#[cfg(windows)]
use bar::{hide_bar, place_bar};
