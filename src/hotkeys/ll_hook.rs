// low-level keyboard hook (WH_KEYBOARD_LL) — capscr's authoritative hotkey
// dispatch path on Windows. unlike RegisterHotKey, an LL hook fires before
// WM_HOTKEY routing and before app-level handlers in any other process, so
// capscr wins races against other tools that may have registered the same
// chord. the callback consumes matched key presses (returns 1) so downstream
// handlers don't double-fire.
//
// CRITICAL: the hook callback runs on a kernel-managed thread and is subject
// to LowLevelHooksTimeout (300ms by default on Win10/11). it MUST return
// fast — no logging, no allocation in the hot path, no blocking. all work
// happens on the dispatcher thread that receives HookEvents over a channel.
//
// windows skips a hook that answers late and can remove it for good without
// telling anyone. so the hook thread outranks ordinary busy threads, and every
// chord is registered with RegisterHotKey as well: the hook eats a press before
// windows looks for hotkeys, so WM_HOTKEY only arrives for a press it missed

use crossbeam_channel::Sender;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock};
use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    self as keyboard, GetAsyncKeyState, RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS,
    VIRTUAL_KEY, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, PeekMessageW, PostThreadMessageW,
    SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, HHOOK, KBDLLHOOKSTRUCT, MSG,
    MSLLHOOKSTRUCT, PM_NOREMOVE, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_HOTKEY, WM_KEYDOWN, WM_KEYUP,
    WM_SYSKEYDOWN, WM_SYSKEYUP,
};

pub use super::{MOD_ALT, MOD_CTRL, MOD_SHIFT, MOD_WIN};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct HookBinding {
    pub vk: u32,
    pub mods: u8,
}

#[derive(Clone, Debug)]
pub enum HookEvent {
    Fire { task_id: String },
    Captured { vk: u32, mods: u8 },
}

// when set, the next non-modifier keydown is captured (vk + current mod
// mask) and sent on the channel as HookEvent::Captured. the press is
// swallowed (LRESULT(1)) so the captured key doesn't also fire any other
// handler. used by the hub's HotkeyInput to record the exact vk Windows
// delivers — eliminates browser e.code ↔ VK_* drift across keyboard
// layouts, NumLock state, and FN-combined laptop keys.
pub static CAPTURE_REQUEST: AtomicBool = AtomicBool::new(false);
static LAST_CAPTURED_XBUTTON: AtomicU8 = AtomicU8::new(0);
static LAST_FIRED_XBUTTON_DOWN: AtomicU8 = AtomicU8::new(0);

pub fn begin_capture() {
    CAPTURE_REQUEST.store(true, Ordering::SeqCst);
    // capture needs the keyboard (and mouse) hook live even if nothing is bound
    notify_hook_thread();
}

pub fn cancel_capture() {
    CAPTURE_REQUEST.store(false, Ordering::SeqCst);
    notify_hook_thread();
}

struct HookRegistry {
    bindings: HashMap<HookBinding, String>,
    enabled: bool,
    tx: Option<Sender<HookEvent>>,
}

static REGISTRY: OnceLock<Mutex<HookRegistry>> = OnceLock::new();

fn registry() -> &'static Mutex<HookRegistry> {
    REGISTRY.get_or_init(|| {
        Mutex::new(HookRegistry {
            bindings: HashMap::new(),
            enabled: true,
            tx: None,
        })
    })
}

pub fn init(tx: Sender<HookEvent>) {
    registry().lock().unwrap().tx = Some(tx);
}

// thread id of the hook thread. used to wake it (PostThreadMessageW) whenever
// the desired hook set changes, so it installs/uninstalls on its own thread —
// UnhookWindowsHookEx / SetWindowsHookExW must run on the owning thread
static HOOK_THREAD_ID: AtomicU32 = AtomicU32::new(0);
// thread message asking the hook thread to re-evaluate which hooks to install
const WM_REAPPLY: u32 = 0x8000 + 1; // WM_APP + 1

fn notify_hook_thread() {
    let tid = HOOK_THREAD_ID.load(Ordering::SeqCst);
    if tid != 0 {
        unsafe {
            let _ = PostThreadMessageW(tid, WM_REAPPLY, WPARAM(0), LPARAM(0));
        }
    }
}

fn has_keyboard_binding(reg: &HookRegistry) -> bool {
    // xbutton1 / xbutton2 are mouse side buttons; everything else is keyboard
    reg.bindings.keys().any(|b| b.vk != 0x05 && b.vk != 0x06)
}

fn has_mouse_binding(reg: &HookRegistry) -> bool {
    reg.bindings.keys().any(|b| b.vk == 0x05 || b.vk == 0x06)
}

// telemetry — every counter incremented from the hook callback or from the
// public API. read by hotkey_diagnostics so the user can see exactly where
// the chain is breaking (hook installed? callback firing? key matched?
// dispatcher running?). all atomic so the hook never blocks.
pub static HOOK_INSTALLED: AtomicBool = AtomicBool::new(false);
pub static HOOK_CALLS_TOTAL: AtomicU64 = AtomicU64::new(0);
pub static HOOK_KEYDOWN_CALLS: AtomicU64 = AtomicU64::new(0);
pub static HOOK_MATCHED_CALLS: AtomicU64 = AtomicU64::new(0);
pub static HOOK_DISPATCH_SENT: AtomicU64 = AtomicU64::new(0);
pub static HOOK_DISPATCH_DROPPED: AtomicU64 = AtomicU64::new(0);
pub static HOOK_LAST_VK: AtomicU32 = AtomicU32::new(0);
pub static HOOK_LAST_MODS: AtomicU8 = AtomicU8::new(0);

#[derive(Clone, Debug)]
pub struct HookTelemetry {
    pub installed: bool,
    pub enabled: bool,
    pub registered_count: usize,
    pub registered: Vec<(HookBinding, String)>,
    pub calls_total: u64,
    pub keydown_calls: u64,
    pub matched_calls: u64,
    pub dispatch_sent: u64,
    pub dispatch_dropped: u64,
    pub last_vk: u32,
    pub last_mods: u8,
}

pub fn snapshot_telemetry() -> HookTelemetry {
    let reg = registry().lock().unwrap();
    HookTelemetry {
        installed: HOOK_INSTALLED.load(Ordering::SeqCst),
        enabled: reg.enabled,
        registered_count: reg.bindings.len(),
        registered: reg.bindings.iter().map(|(k, v)| (*k, v.clone())).collect(),
        calls_total: HOOK_CALLS_TOTAL.load(Ordering::SeqCst),
        keydown_calls: HOOK_KEYDOWN_CALLS.load(Ordering::SeqCst),
        matched_calls: HOOK_MATCHED_CALLS.load(Ordering::SeqCst),
        dispatch_sent: HOOK_DISPATCH_SENT.load(Ordering::SeqCst),
        dispatch_dropped: HOOK_DISPATCH_DROPPED.load(Ordering::SeqCst),
        last_vk: HOOK_LAST_VK.load(Ordering::SeqCst),
        last_mods: HOOK_LAST_MODS.load(Ordering::SeqCst),
    }
}

pub fn set_bindings(bindings: HashMap<HookBinding, String>) {
    registry().lock().unwrap().bindings = bindings;
    notify_hook_thread();
}

pub fn set_enabled(enabled: bool) {
    registry().lock().unwrap().enabled = enabled;
    notify_hook_thread();
}

#[cfg(test)]
pub fn current_enabled() -> bool {
    registry().lock().unwrap().enabled
}

#[cfg(test)]
pub fn registered_bindings() -> Vec<(HookBinding, String)> {
    registry()
        .lock()
        .unwrap()
        .bindings
        .iter()
        .map(|(k, v)| (*k, v.clone()))
        .collect()
}

unsafe extern "system" fn hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    HOOK_CALLS_TOTAL.fetch_add(1, Ordering::SeqCst);
    if code < 0 {
        return unsafe { CallNextHookEx(None, code, wparam, lparam) };
    }
    let msg = wparam.0 as u32;
    let is_down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
    let is_up = msg == WM_KEYUP || msg == WM_SYSKEYUP;
    if !is_down && !is_up {
        return unsafe { CallNextHookEx(None, code, wparam, lparam) };
    }

    // SAFETY: lparam points at a KBDLLHOOKSTRUCT for the duration of the
    // callback. Microsoft documents this contract; we only read.
    let kb = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
    let raw_vk = kb.vkCode;
    // LLKHF_EXTENDED bit 0 of flags — set for the "real" cursor / nav cluster
    // (arrow keys, Home/End/PageUp/PageDown/Insert/Delete above the numpad)
    // and clear for the equivalent vks produced by the numpad keys when
    // NumLock is OFF. we use this to normalize numpad bindings: a user who
    // bound "Numpad5" expects it to fire regardless of NumLock state.
    let is_extended = (kb.flags.0 & 0x01) != 0;
    let vk = normalize_numpad_vk(raw_vk, is_extended);

    if is_modifier(vk) {
        return unsafe { CallNextHookEx(None, code, wparam, lparam) };
    }

    if !is_down {
        let _ = HELD_VK.compare_exchange(vk, 0, Ordering::SeqCst, Ordering::SeqCst);
        return unsafe { CallNextHookEx(None, code, wparam, lparam) };
    }

    HOOK_KEYDOWN_CALLS.fetch_add(1, Ordering::SeqCst);
    let mut repeat = is_repeat(vk, kb.time);
    if repeat && MISSED.load(Ordering::SeqCst) {
        // its release may have been missed too. windows still has the key as it was
        // before this event, and as down only if the press went past the hook
        repeat = unsafe { GetAsyncKeyState(raw_vk as i32) } < 0;
    }
    if !repeat {
        MISSED.store(false, Ordering::SeqCst);
    }
    let mods = held_modifiers();
    HOOK_LAST_VK.store(vk, Ordering::SeqCst);
    HOOK_LAST_MODS.store(mods, Ordering::SeqCst);

    // capture mode: swallow the press, ship (vk, mods) to the dispatcher,
    // and clear the flag so the *next* press goes back to normal matching.
    if CAPTURE_REQUEST.swap(false, Ordering::SeqCst) {
        let tx_opt = {
            let reg = match registry().lock() {
                Ok(g) => g,
                Err(_) => return LRESULT(1),
            };
            reg.tx.clone()
        };
        if let Some(tx) = tx_opt {
            let _ = tx.try_send(HookEvent::Captured { vk, mods });
        }
        return LRESULT(1);
    }

    let binding = HookBinding { vk, mods };

    // tight critical section: pull task_id and channel handle out under lock,
    // do the send afterwards. avoids holding the mutex while crossing thread
    // boundaries inside the LL timeout window.
    let (task_id, tx) = {
        let reg = match registry().lock() {
            Ok(g) => g,
            Err(_) => return unsafe { CallNextHookEx(None, code, wparam, lparam) },
        };
        if !reg.enabled {
            return unsafe { CallNextHookEx(None, code, wparam, lparam) };
        }
        (reg.bindings.get(&binding).cloned(), reg.tx.clone())
    };

    if let (Some(task_id), Some(tx)) = (task_id, tx) {
        HOOK_MATCHED_CALLS.fetch_add(1, Ordering::SeqCst);
        if repeat {
            return LRESULT(1);
        }
        match tx.try_send(HookEvent::Fire { task_id }) {
            Ok(()) => {
                HOOK_DISPATCH_SENT.fetch_add(1, Ordering::SeqCst);
                return LRESULT(1);
            }
            Err(_) => {
                HOOK_DISPATCH_DROPPED.fetch_add(1, Ordering::SeqCst);
            }
        }
    }

    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

unsafe extern "system" fn mouse_hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    HOOK_CALLS_TOTAL.fetch_add(1, Ordering::SeqCst);
    if code < 0 {
        return unsafe { CallNextHookEx(None, code, wparam, lparam) };
    }
    let msg = wparam.0 as u32;
    let is_down = msg == 0x020B || msg == 0x00AB;
    let is_up = msg == 0x020C || msg == 0x00AC;

    if is_down || is_up {
        let ms = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
        let xbutton = (ms.mouseData >> 16) as u16;
        let vk = if xbutton == 1 { 0x05 } else { 0x06 };

        if is_down {
            HOOK_KEYDOWN_CALLS.fetch_add(1, Ordering::SeqCst);
            let mods = held_modifiers();
            HOOK_LAST_VK.store(vk, Ordering::SeqCst);
            HOOK_LAST_MODS.store(mods, Ordering::SeqCst);

            // capture mode
            if CAPTURE_REQUEST.swap(false, Ordering::SeqCst) {
                LAST_CAPTURED_XBUTTON.store(vk as u8, Ordering::SeqCst);
                let tx_opt = {
                    let reg = match registry().lock() {
                        Ok(g) => g,
                        Err(_) => return LRESULT(1),
                    };
                    reg.tx.clone()
                };
                if let Some(tx) = tx_opt {
                    let _ = tx.try_send(HookEvent::Captured { vk, mods });
                }
                return LRESULT(1);
            }

            let binding = HookBinding { vk, mods };
            let (task_id, tx) = {
                let reg = match registry().lock() {
                    Ok(g) => g,
                    Err(_) => return unsafe { CallNextHookEx(None, code, wparam, lparam) },
                };
                if !reg.enabled {
                    return unsafe { CallNextHookEx(None, code, wparam, lparam) };
                }
                (reg.bindings.get(&binding).cloned(), reg.tx.clone())
            };

            if let (Some(task_id), Some(tx)) = (task_id, tx) {
                HOOK_MATCHED_CALLS.fetch_add(1, Ordering::SeqCst);
                match tx.try_send(HookEvent::Fire { task_id }) {
                    Ok(()) => {
                        HOOK_DISPATCH_SENT.fetch_add(1, Ordering::SeqCst);
                        LAST_FIRED_XBUTTON_DOWN.store(vk as u8, Ordering::SeqCst);
                        return LRESULT(1);
                    }
                    Err(_) => {
                        HOOK_DISPATCH_DROPPED.fetch_add(1, Ordering::SeqCst);
                    }
                }
            }
        } else if is_up {
            // consume release event only if it was captured or its corresponding down event was consumed
            let was_captured = LAST_CAPTURED_XBUTTON.swap(0, Ordering::SeqCst) == vk as u8;
            let was_fired_down = LAST_FIRED_XBUTTON_DOWN.swap(0, Ordering::SeqCst) == vk as u8;

            if was_captured || was_fired_down {
                return LRESULT(1);
            }
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

// WM_HOTKEY means the hook was skipped for this press, or is gone: run the task
// from here instead
fn run_missed_press(msg: &MSG) {
    let held = HOT_KEY_MODIFIERS(msg.lParam.0 as u32 & 0xFFFF);
    let mods = HOTKEY_MODS
        .iter()
        .filter(|(_, flag)| held.contains(*flag))
        .fold(0, |mods, (bit, _)| mods | bit);
    let vk = (msg.lParam.0 as u32 >> 16) & 0xFFFF;
    // windows sends one for a press however long the key is held, so this is a repeat
    // only of a press the hook did see
    let repeat = is_repeat(vk, msg.time);
    if !MISSED.swap(true, Ordering::SeqCst) && repeat {
        return;
    }
    let Ok(reg) = registry().lock() else { return };
    let Some(tx) = &reg.tx else { return };
    let event = if CAPTURE_REQUEST.swap(false, Ordering::SeqCst) {
        HookEvent::Captured { vk, mods }
    } else {
        match reg.bindings.get(&HookBinding { vk, mods }) {
            Some(task_id) if reg.enabled => HookEvent::Fire {
                task_id: task_id.clone(),
            },
            _ => return,
        }
    };
    let _ = tx.try_send(event);
}

const HOTKEY_MODS: [(u8, HOT_KEY_MODIFIERS); 4] = [
    (MOD_CTRL, keyboard::MOD_CONTROL),
    (MOD_ALT, keyboard::MOD_ALT),
    (MOD_SHIFT, keyboard::MOD_SHIFT),
    (MOD_WIN, keyboard::MOD_WIN),
];

// asked from windows at each press and not counted from the events the hook saw:
// one missed release, such as the win key after win+l, would leave every later
// press with the wrong modifiers. only the key being delivered is unreliable here
fn held_modifiers() -> u8 {
    let bit = |vk: VIRTUAL_KEY, bit: u8| {
        if unsafe { GetAsyncKeyState(vk.0 as i32) } < 0 {
            bit
        } else {
            0
        }
    };
    bit(VK_CONTROL, MOD_CTRL)
        | bit(VK_MENU, MOD_ALT)
        | bit(VK_SHIFT, MOD_SHIFT)
        | bit(VK_LWIN, MOD_WIN)
        | bit(VK_RWIN, MOD_WIN)
}

// the key that went down last and when, until its release. a held key repeats at
// least once a second; past that the release was missed and this is a new press
static HELD_VK: AtomicU32 = AtomicU32::new(0);
static HELD_AT: AtomicU32 = AtomicU32::new(0);
const LONGEST_REPEAT_MS: u32 = 1100;
// that key went past the hook and windows sent WM_HOTKEY for it. in front of a window
// run as administrator the hook sees neither the presses nor the releases
static MISSED: AtomicBool = AtomicBool::new(false);

fn is_repeat(vk: u32, time: u32) -> bool {
    let held = HELD_VK.swap(vk, Ordering::SeqCst) == vk;
    let since = time.wrapping_sub(HELD_AT.swap(time, Ordering::SeqCst));
    held && since < LONGEST_REPEAT_MS
}

// when NumLock is OFF the physical numpad keys send the cursor/nav vks
// (VK_CLEAR for Numpad5, VK_HOME for Numpad7, etc) but with the extended
// flag CLEAR, while the dedicated cursor cluster sends the same vks with
// the extended flag SET. normalize the numpad-origin presses back to their
// VK_NUMPAD* equivalents so a binding for Numpad5 fires regardless of the
// NumLock LED state. mirrors the long-standing Windows convention used by
// every input driver that distinguishes numpad-vs-nav.
fn normalize_numpad_vk(vk: u32, is_extended: bool) -> u32 {
    if is_extended {
        return vk;
    }
    match vk {
        0x0C => 0x65, // VK_CLEAR -> VK_NUMPAD5
        0x21 => 0x69, // VK_PRIOR -> VK_NUMPAD9 (Page Up)
        0x22 => 0x63, // VK_NEXT -> VK_NUMPAD3 (Page Down)
        0x23 => 0x61, // VK_END -> VK_NUMPAD1
        0x24 => 0x67, // VK_HOME -> VK_NUMPAD7
        0x25 => 0x64, // VK_LEFT -> VK_NUMPAD4
        0x26 => 0x68, // VK_UP -> VK_NUMPAD8
        0x27 => 0x66, // VK_RIGHT -> VK_NUMPAD6
        0x28 => 0x62, // VK_DOWN -> VK_NUMPAD2
        0x2D => 0x60, // VK_INSERT -> VK_NUMPAD0
        0x2E => 0x6E, // VK_DELETE -> VK_DECIMAL
        _ => vk,
    }
}

fn is_modifier(vk: u32) -> bool {
    matches!(
        vk,
        // shift, ctrl and alt, each as either, left and right
        0x10..=0x12 | 0xA0..=0xA5 |
        // left and right win
        0x5B | 0x5C
    )
}

// install or remove the keyboard and mouse hooks to match the desired set.
// only ever runs on the hook thread — SetWindowsHookExW / UnhookWindowsHookEx
// must be called from the thread that owns the hook. idempotent: re-reads the
// registry on every call and only acts on the delta, so capscr keeps no
// system-wide input hook it doesn't currently need
#[cfg(windows)]
unsafe fn reapply_hooks(
    kbd: &mut Option<HHOOK>,
    mouse: &mut Option<HHOOK>,
    hinstance: windows::Win32::Foundation::HINSTANCE,
) {
    let (kbd_wanted, mouse_wanted) = {
        let capturing = CAPTURE_REQUEST.load(Ordering::SeqCst);
        match registry().lock() {
            Ok(reg) => (
                capturing || (reg.enabled && has_keyboard_binding(&reg)),
                capturing || (reg.enabled && has_mouse_binding(&reg)),
            ),
            Err(_) => return,
        }
    };

    if kbd_wanted && kbd.is_none() {
        match SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook_proc), Some(hinstance), 0) {
            Ok(h) => *kbd = Some(h),
            Err(e) => tracing::error!("SetWindowsHookExW(WH_KEYBOARD_LL) failed: {e}"),
        }
    } else if !kbd_wanted {
        if let Some(h) = kbd.take() {
            let _ = UnhookWindowsHookEx(h);
        }
    }

    if mouse_wanted && mouse.is_none() {
        match SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook_proc), Some(hinstance), 0) {
            Ok(h) => *mouse = Some(h),
            Err(e) => tracing::warn!("SetWindowsHookExW(WH_MOUSE_LL) failed: {e}"),
        }
    } else if !mouse_wanted {
        if let Some(h) = mouse.take() {
            let _ = UnhookWindowsHookEx(h);
        }
    }

    HOOK_INSTALLED.store(kbd.is_some(), Ordering::SeqCst);
}

// a chord another program holds can't be registered; the hook still sees it first
unsafe fn reapply_hotkeys(current: &mut Vec<HookBinding>) {
    let wanted: Vec<HookBinding> = match registry().lock() {
        Ok(reg) if reg.enabled => reg.bindings.keys().copied().collect(),
        Ok(_) => Vec::new(),
        Err(_) => return,
    };
    let keep = |binding: &&HookBinding| binding.vk != 0x05 && binding.vk != 0x06;
    for id in 1..=current.len() as i32 {
        let _ = UnregisterHotKey(None, id);
    }
    *current = wanted.iter().filter(keep).copied().collect();
    for (id, binding) in (1..).zip(current.iter()) {
        let flags = HOTKEY_MODS
            .iter()
            .filter(|(bit, _)| binding.mods & bit != 0)
            .fold(keyboard::MOD_NOREPEAT, |flags, (_, flag)| flags | *flag);
        if let Err(e) = RegisterHotKey(None, id, flags, binding.vk) {
            tracing::debug!("RegisterHotKey({binding:?}) failed: {e}");
        }
    }
}

pub fn spawn_hook_thread() -> std::io::Result<()> {
    std::thread::Builder::new()
        .name("capscr-llkeyboard".into())
        .spawn(|| unsafe {
            use windows::core::PCWSTR;
            use windows::Win32::System::LibraryLoader::GetModuleHandleW;
            use windows::Win32::System::Threading::GetCurrentThreadId;
            // or a full cpu keeps the hook waiting past its timeout
            crate::hurry::answer_keys_first();

            let hinstance = GetModuleHandleW(PCWSTR::null())
                .map(|h| windows::Win32::Foundation::HINSTANCE(h.0))
                .unwrap_or_default();

            // windows refuses messages to a thread that has no queue yet, and the
            // bindings usually arrive while this one is starting
            let mut msg = MSG::default();
            let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);

            // publish our thread id so set_bindings / set_enabled / capture can
            // wake us (WM_REAPPLY) to re-evaluate which hooks should be live
            HOOK_THREAD_ID.store(GetCurrentThreadId(), Ordering::SeqCst);

            let mut kbd_hook: Option<HHOOK> = None;
            let mut mouse_hook: Option<HHOOK> = None;
            let mut hotkeys = Vec::new();
            reapply_hooks(&mut kbd_hook, &mut mouse_hook, hinstance);
            reapply_hotkeys(&mut hotkeys);
            tracing::info!(
                "LL hook thread ready (keyboard={}, mouse={})",
                kbd_hook.is_some(),
                mouse_hook.is_some()
            );

            // GetMessageW keeps the thread pumping so any installed LL hook
            // fires; it also delivers WM_HOTKEY and the WM_REAPPLY wakeups.
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                if msg.message == WM_REAPPLY {
                    reapply_hooks(&mut kbd_hook, &mut mouse_hook, hinstance);
                    reapply_hotkeys(&mut hotkeys);
                    continue;
                }
                if msg.message == WM_HOTKEY {
                    run_missed_press(&msg);
                    // the hooks may have been removed, so put them in again
                    for hook in [kbd_hook.take(), mouse_hook.take()].into_iter().flatten() {
                        let _ = UnhookWindowsHookEx(hook);
                    }
                    reapply_hooks(&mut kbd_hook, &mut mouse_hook, hinstance);
                    continue;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            HOOK_INSTALLED.store(false, Ordering::SeqCst);
            HOOK_THREAD_ID.store(0, Ordering::SeqCst);
            if let Some(mh) = mouse_hook {
                let _ = UnhookWindowsHookEx(mh);
            }
            if let Some(kh) = kbd_hook {
                let _ = UnhookWindowsHookEx(kh);
            }
        })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use windows::Win32::System::Threading::{
        OpenThread, ResumeThread, SuspendThread, THREAD_SUSPEND_RESUME,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP,
        VK_F21, VK_F22,
    };

    // the bindings are one per process, and cargo runs tests side by side
    static BINDINGS: Mutex<()> = Mutex::new(());

    fn key(vk: VIRTUAL_KEY, up: bool) {
        let event = INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    dwFlags: if up {
                        KEYEVENTF_KEYUP
                    } else {
                        KEYBD_EVENT_FLAGS(0)
                    },
                    ..Default::default()
                },
            },
        };
        let sent = unsafe { SendInput(&[event], std::mem::size_of::<INPUT>() as i32) };
        assert_eq!(sent, 1, "the key was refused");
    }

    #[test]
    fn a_press_the_hook_misses_still_runs_its_task() {
        let _bindings = BINDINGS.lock().unwrap();
        let (tx, rx) = crossbeam_channel::unbounded();
        init(tx);
        let chord = HookBinding {
            vk: VK_F22.0 as u32,
            mods: MOD_CTRL | MOD_SHIFT,
        };
        spawn_hook_thread().unwrap();
        set_bindings(HashMap::from([(chord, "shot".to_string())]));
        for _ in 0..500 {
            if HOOK_INSTALLED.load(Ordering::SeqCst) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            HOOK_INSTALLED.load(Ordering::SeqCst),
            "no hook for the bindings"
        );
        std::thread::sleep(Duration::from_millis(300));
        let fired = || {
            let mut count = 0;
            while let Ok(event) = rx.recv_timeout(Duration::from_millis(700)) {
                assert!(matches!(event, HookEvent::Fire { task_id } if task_id == "shot"));
                count += 1;
            }
            count
        };
        let press = || {
            for vk in [VK_CONTROL, VK_SHIFT, VK_F22] {
                key(vk, false);
            }
            for vk in [VK_F22, VK_SHIFT, VK_CONTROL] {
                key(vk, true);
            }
        };

        press();
        assert_eq!(fired(), 1);

        for _ in 0..5 {
            key(VK_F22, false);
        }
        key(VK_F22, true);
        assert_eq!(fired(), 0, "without its modifiers");

        key(VK_CONTROL, false);
        key(VK_SHIFT, false);
        for _ in 0..5 {
            key(VK_F22, false);
            std::thread::sleep(Duration::from_millis(100));
        }
        for vk in [VK_F22, VK_SHIFT, VK_CONTROL] {
            key(vk, true);
        }
        assert_eq!(fired(), 1, "held down");

        // a hook that can't answer in time, as on a full cpu
        let id = HOOK_THREAD_ID.load(Ordering::SeqCst);
        let thread = unsafe { OpenThread(THREAD_SUSPEND_RESUME, false, id) }.unwrap();
        unsafe { SuspendThread(thread) };
        press();
        unsafe { ResumeThread(thread) };
        assert!(fired() >= 1, "the hook was late");

        let calls = HOOK_CALLS_TOTAL.load(Ordering::SeqCst);
        press();
        assert_eq!(fired(), 1, "after the hook was late");
        assert!(
            HOOK_CALLS_TOTAL.load(Ordering::SeqCst) > calls,
            "the hook is back"
        );

        set_bindings(HashMap::new());
    }

    #[test]
    fn quick_presses_run_when_the_hook_misses_their_releases() {
        let _bindings = BINDINGS.lock().unwrap();
        let (tx, rx) = crossbeam_channel::unbounded();
        init(tx);
        let vk = VK_F21.0 as u32;
        let down = || unsafe { GetAsyncKeyState(vk as i32) } < 0;
        // pressed while nothing is bound, so that windows has it as down
        set_bindings(HashMap::new());
        key(VK_F21, false);
        for _ in 0..100 {
            if down() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(down(), "the key did not go down");

        set_bindings(HashMap::from([(
            HookBinding { vk, mods: 0 },
            "shot".to_string(),
        )]));
        let missed = |time| {
            run_missed_press(&MSG {
                message: WM_HOTKEY,
                lParam: LPARAM((vk << 16) as isize),
                time,
                ..Default::default()
            })
        };
        let seen = |message: u32, time| {
            let event = KBDLLHOOKSTRUCT {
                vkCode: vk,
                time,
                ..Default::default()
            };
            let event = LPARAM(&raw const event as isize);
            unsafe { hook_proc(0, WPARAM(message as usize), event) };
        };
        let fired = || rx.try_iter().count();

        seen(WM_KEYUP, 9_900);
        missed(10_000);
        seen(WM_KEYDOWN, 10_500);
        seen(WM_KEYDOWN, 10_530);
        assert_eq!(fired(), 1, "still held");

        key(VK_F21, true);
        for _ in 0..100 {
            if !down() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        missed(10_900);
        missed(11_300);
        assert_eq!(fired(), 2, "behind an elevated window");
        seen(WM_KEYDOWN, 11_700);
        assert_eq!(fired(), 1, "in front of another window again");

        seen(WM_KEYDOWN, 11_900);
        missed(12_000);
        assert_eq!(fired(), 0, "the hook answered late");

        seen(WM_KEYUP, 12_100);
        set_bindings(HashMap::new());
    }

    #[test]
    fn numpad_normalization_remaps_only_non_extended() {
        // numpad-origin (extended bit clear) → remapped to VK_NUMPAD*
        assert_eq!(normalize_numpad_vk(0x0C, false), 0x65); // CLEAR -> NUMPAD5
        assert_eq!(normalize_numpad_vk(0x24, false), 0x67); // HOME -> NUMPAD7
        assert_eq!(normalize_numpad_vk(0x26, false), 0x68); // UP -> NUMPAD8
        assert_eq!(normalize_numpad_vk(0x2D, false), 0x60); // INSERT -> NUMPAD0
        assert_eq!(normalize_numpad_vk(0x2E, false), 0x6E); // DELETE -> DECIMAL
                                                            // dedicated cursor cluster (extended bit set) → left alone
        assert_eq!(normalize_numpad_vk(0x24, true), 0x24); // HOME stays HOME
        assert_eq!(normalize_numpad_vk(0x26, true), 0x26); // UP stays UP
                                                           // unrelated vks pass through
        assert_eq!(normalize_numpad_vk(0x41, false), 0x41); // A
        assert_eq!(normalize_numpad_vk(0x2C, false), 0x2C); // PrintScreen
    }

    #[test]
    fn modifiers_recognized() {
        for vk in [0x10, 0x11, 0x12, 0xA0, 0xA2, 0xA5, 0x5B, 0x5C] {
            assert!(is_modifier(vk), "{vk:#x}");
        }
        for vk in [0x41, 0x2C, 0x13, 0x5D, 0xA6] {
            assert!(!is_modifier(vk), "{vk:#x}");
        }
    }

    #[test]
    fn bindings_set_and_read() {
        let _bindings = BINDINGS.lock().unwrap();
        let mut map = HashMap::new();
        map.insert(
            HookBinding { vk: 0x2C, mods: 0 },
            "task-printscreen".to_string(),
        );
        set_bindings(map);
        let bindings = registered_bindings();
        assert_eq!(bindings.len(), 1);
        assert_eq!(bindings[0].0.vk, 0x2C);
        assert_eq!(bindings[0].1, "task-printscreen");
    }

    #[test]
    fn enabled_toggle_roundtrips() {
        let _bindings = BINDINGS.lock().unwrap();
        set_enabled(false);
        assert!(!current_enabled());
        set_enabled(true);
        assert!(current_enabled());
    }

    #[test]
    fn xbutton_down_up_consumption_tracking() {
        LAST_FIRED_XBUTTON_DOWN.store(0x05, Ordering::SeqCst);
        assert_eq!(LAST_FIRED_XBUTTON_DOWN.swap(0, Ordering::SeqCst), 0x05);
        assert_eq!(LAST_FIRED_XBUTTON_DOWN.load(Ordering::SeqCst), 0);
    }
}
