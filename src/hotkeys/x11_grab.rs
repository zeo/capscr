// keyboard global hotkeys on x11: passive key grabs on one connection, read by
// a thread that sleeps on the socket until the server sends something.
// global-hotkey's x11 backend polled that socket and its command channel every
// 50 ms, waking an idle tray process 20 times a second for its whole life.
// registration runs on the caller's thread; x11rb's RustConnection lets one
// thread block reading events while another sends requests and waits for
// their replies on the same connection.

use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock, Mutex};

use crossbeam_channel::{Receiver, Sender};
use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use x11rb::connection::Connection;
use x11rb::errors::ReplyError;
use x11rb::protocol::xproto::{ConnectionExt, GrabMode, KeyButMask, Keycode, ModMask, Window};
use x11rb::protocol::{xkb, ErrorKind, Event};
use x11rb::rust_connection::RustConnection;

/// a grabbed hotkey's id and whether the event was a press (false: release)
pub type GrabEvent = (u32, bool);

static EVENTS: LazyLock<(Sender<GrabEvent>, Receiver<GrabEvent>)> =
    LazyLock::new(crossbeam_channel::unbounded);

/// every press and release of a grabbed hotkey, in order
pub fn receiver() -> &'static Receiver<GrabEvent> {
    &EVENTS.1
}

struct Grab {
    id: u32,
    mods: ModMask,
    pressed: bool,
}

type GrabTable = Arc<Mutex<BTreeMap<Keycode, Vec<Grab>>>>;

pub struct X11Grabs {
    conn: Arc<RustConnection>,
    root: Window,
    grabs: GrabTable,
}

// a grab matches only its exact modifier state, and x11 counts NumLock and
// CapsLock as modifiers while they're on, so each hotkey is grabbed with every
// combination of the two as well
fn ignored_mods() -> [ModMask; 4] {
    [
        ModMask::default(),
        ModMask::M2,
        ModMask::LOCK,
        ModMask::M2 | ModMask::LOCK,
    ]
}

impl X11Grabs {
    pub fn connect() -> Result<Self, String> {
        let (conn, screen) = RustConnection::connect(None)
            .map_err(|err| format!("Unable to open x11 connection: {err}"))?;
        xkb::ConnectionExt::xkb_use_extension(&conn, 1, 0)
            .map_err(|err| format!("xkb_use_extension: {err}"))?
            .reply()
            .map_err(|err| format!("xkb_use_extension: {err}"))?;
        // a held key sends one press and one release instead of
        // release/press pairs for every auto-repeat
        xkb::ConnectionExt::xkb_per_client_flags(
            &conn,
            xkb::ID::USE_CORE_KBD.into(),
            xkb::PerClientFlag::DETECTABLE_AUTO_REPEAT,
            xkb::PerClientFlag::DETECTABLE_AUTO_REPEAT,
            Default::default(),
            Default::default(),
            Default::default(),
        )
        .map_err(|err| format!("xkb_per_client_flags: {err}"))?
        .reply()
        .map_err(|err| format!("xkb_per_client_flags: {err}"))?;
        let root = conn.setup().roots[screen].root;
        let conn = Arc::new(conn);
        let grabs = GrabTable::default();
        let (reader, table) = (conn.clone(), grabs.clone());
        std::thread::Builder::new()
            .name("capscr-x11-hotkeys".into())
            .spawn(move || read_events(&reader, &table, &EVENTS.0))
            .map_err(|err| format!("hotkey thread: {err}"))?;
        Ok(Self { conn, root, grabs })
    }

    pub fn register(&self, hotkey: HotKey) -> Result<(), String> {
        let unable = |reason: String| format!("Unable to register hotkey: {reason}");
        let mods = x11_mods(hotkey.mods);
        let keysym = keysym(hotkey.key)
            .ok_or_else(|| unable(format!("Unknown scancode for key: {}", hotkey.key)))?;
        let keycode = keysym_to_keycode(&self.conn, keysym)
            .map_err(unable)?
            .ok_or_else(|| unable(format!("Unable to find keycode for key: {}", hotkey.key)))?;
        for extra in ignored_mods() {
            let cookie = self
                .conn
                .grab_key(
                    false,
                    self.root,
                    mods | extra,
                    keycode,
                    GrabMode::ASYNC,
                    GrabMode::ASYNC,
                )
                .map_err(|err| unable(err.to_string()))?;
            match cookie.check() {
                Ok(()) => {}
                Err(ReplyError::X11Error(err)) if err.error_kind == ErrorKind::Access => {
                    self.ungrab(keycode, mods);
                    return Err(format!("HotKey already registered: {hotkey:?}"));
                }
                Err(ReplyError::X11Error(err)) => return Err(unable(format!("{err:?}"))),
                Err(ReplyError::ConnectionError(err)) => return Err(unable(err.to_string())),
            }
        }
        let mut grabs = self.grabs.lock().unwrap();
        let entry = grabs.entry(keycode).or_default();
        if entry.iter().any(|grab| grab.mods == mods) {
            return Err(format!("HotKey already registered: {hotkey:?}"));
        }
        entry.push(Grab {
            id: hotkey.id(),
            mods,
            pressed: false,
        });
        Ok(())
    }

    pub fn unregister(&self, hotkey: HotKey) {
        let mods = x11_mods(hotkey.mods);
        let Some(keysym) = keysym(hotkey.key) else {
            return;
        };
        let Ok(Some(keycode)) = keysym_to_keycode(&self.conn, keysym) else {
            return;
        };
        self.ungrab(keycode, mods);
        if let Some(entry) = self.grabs.lock().unwrap().get_mut(&keycode) {
            entry.retain(|grab| grab.mods != mods);
        }
    }

    fn ungrab(&self, keycode: Keycode, mods: ModMask) {
        for extra in ignored_mods() {
            if let Ok(cookie) = self.conn.ungrab_key(keycode, self.root, mods | extra) {
                cookie.ignore_error();
            }
        }
        let _ = self.conn.flush();
    }
}

// blocks on the socket; returns when the connection fails
fn read_events(
    conn: &RustConnection,
    grabs: &Mutex<BTreeMap<Keycode, Vec<Grab>>>,
    tx: &Sender<GrabEvent>,
) {
    // the 4 modifiers a grab can name; lock keys are dropped from the state
    let full = KeyButMask::CONTROL | KeyButMask::SHIFT | KeyButMask::MOD4 | KeyButMask::MOD1;
    loop {
        let event = match conn.wait_for_event() {
            Ok(event) => event,
            Err(err) => {
                tracing::warn!("x11 hotkey connection closed: {err}");
                return;
            }
        };
        let mut grabs = grabs.lock().unwrap();
        match event {
            Event::KeyPress(event) => {
                let mods = ModMask::from((event.state & full).bits());
                for grab in grabs.get_mut(&event.detail).into_iter().flatten() {
                    if grab.mods == mods && !grab.pressed {
                        grab.pressed = true;
                        let _ = tx.send((grab.id, true));
                    }
                }
            }
            Event::KeyRelease(event) => {
                for grab in grabs.get_mut(&event.detail).into_iter().flatten() {
                    if grab.pressed {
                        grab.pressed = false;
                        let _ = tx.send((grab.id, false));
                    }
                }
            }
            _ => {}
        }
    }
}

fn x11_mods(modifiers: Modifiers) -> ModMask {
    let mut mods = ModMask::default();
    if modifiers.contains(Modifiers::SHIFT) {
        mods |= ModMask::SHIFT;
    }
    if modifiers.intersects(Modifiers::SUPER | Modifiers::META) {
        mods |= ModMask::M4;
    }
    if modifiers.contains(Modifiers::ALT) {
        mods |= ModMask::M1;
    }
    if modifiers.contains(Modifiers::CONTROL) {
        mods |= ModMask::CONTROL;
    }
    mods
}

fn keysym_to_keycode(conn: &RustConnection, keysym: u32) -> Result<Option<Keycode>, String> {
    let setup = conn.setup();
    let (min, max) = (setup.min_keycode, setup.max_keycode);
    let mapping = conn
        .get_keyboard_mapping(min, max - min + 1)
        .map_err(|err| err.to_string())?
        .reply()
        .map_err(|err| err.to_string())?;
    let per_keycode = usize::from(mapping.keysyms_per_keycode).max(1);
    Ok(mapping
        .keysyms
        .chunks(per_keycode)
        .position(|keysyms| keysyms.contains(&keysym))
        .map(|index| min + index as u8))
}

// the keysym each key capscr can bind is grabbed by; the same table
// global-hotkey's x11 backend used, so every binding resolves as before
fn keysym(code: Code) -> Option<u32> {
    use xkeysym::key;
    Some(match code {
        Code::KeyA => key::A,
        Code::KeyB => key::B,
        Code::KeyC => key::C,
        Code::KeyD => key::D,
        Code::KeyE => key::E,
        Code::KeyF => key::F,
        Code::KeyG => key::G,
        Code::KeyH => key::H,
        Code::KeyI => key::I,
        Code::KeyJ => key::J,
        Code::KeyK => key::K,
        Code::KeyL => key::L,
        Code::KeyM => key::M,
        Code::KeyN => key::N,
        Code::KeyO => key::O,
        Code::KeyP => key::P,
        Code::KeyQ => key::Q,
        Code::KeyR => key::R,
        Code::KeyS => key::S,
        Code::KeyT => key::T,
        Code::KeyU => key::U,
        Code::KeyV => key::V,
        Code::KeyW => key::W,
        Code::KeyX => key::X,
        Code::KeyY => key::Y,
        Code::KeyZ => key::Z,
        Code::Backslash => key::backslash,
        Code::BracketLeft => key::bracketleft,
        Code::BracketRight => key::bracketright,
        Code::Backquote => key::quoteleft,
        Code::Comma => key::comma,
        Code::Digit0 => key::_0,
        Code::Digit1 => key::_1,
        Code::Digit2 => key::_2,
        Code::Digit3 => key::_3,
        Code::Digit4 => key::_4,
        Code::Digit5 => key::_5,
        Code::Digit6 => key::_6,
        Code::Digit7 => key::_7,
        Code::Digit8 => key::_8,
        Code::Digit9 => key::_9,
        Code::Equal => key::equal,
        Code::Minus => key::minus,
        Code::Period => key::period,
        Code::Quote => key::leftsinglequotemark,
        Code::Semicolon => key::semicolon,
        Code::Slash => key::slash,
        Code::Backspace => key::BackSpace,
        Code::CapsLock => key::Caps_Lock,
        Code::Enter => key::Return,
        Code::Space => key::space,
        Code::Tab => key::Tab,
        Code::Delete => key::Delete,
        Code::End => key::End,
        Code::Home => key::Home,
        Code::Insert => key::Insert,
        Code::PageDown => key::Page_Down,
        Code::PageUp => key::Page_Up,
        Code::ArrowDown => key::Down,
        Code::ArrowLeft => key::Left,
        Code::ArrowRight => key::Right,
        Code::ArrowUp => key::Up,
        Code::Numpad0 => key::KP_0,
        Code::Numpad1 => key::KP_1,
        Code::Numpad2 => key::KP_2,
        Code::Numpad3 => key::KP_3,
        Code::Numpad4 => key::KP_4,
        Code::Numpad5 => key::KP_5,
        Code::Numpad6 => key::KP_6,
        Code::Numpad7 => key::KP_7,
        Code::Numpad8 => key::KP_8,
        Code::Numpad9 => key::KP_9,
        Code::NumpadAdd => key::KP_Add,
        Code::NumpadDecimal => key::KP_Decimal,
        Code::NumpadDivide => key::KP_Divide,
        Code::NumpadMultiply => key::KP_Multiply,
        Code::NumpadSubtract => key::KP_Subtract,
        Code::Escape => key::Escape,
        Code::PrintScreen => key::Print,
        Code::ScrollLock => key::Scroll_Lock,
        Code::F1 => key::F1,
        Code::F2 => key::F2,
        Code::F3 => key::F3,
        Code::F4 => key::F4,
        Code::F5 => key::F5,
        Code::F6 => key::F6,
        Code::F7 => key::F7,
        Code::F8 => key::F8,
        Code::F9 => key::F9,
        Code::F10 => key::F10,
        Code::F11 => key::F11,
        Code::F12 => key::F12,
        Code::F13 => key::F13,
        Code::F14 => key::F14,
        Code::F15 => key::F15,
        Code::F16 => key::F16,
        Code::F17 => key::F17,
        Code::F18 => key::F18,
        Code::F19 => key::F19,
        Code::F20 => key::F20,
        Code::F21 => key::F21,
        Code::F22 => key::F22,
        Code::F23 => key::F23,
        Code::F24 => key::F24,
        Code::AudioVolumeDown => key::XF86_AudioLowerVolume,
        Code::AudioVolumeMute => key::XF86_AudioMute,
        Code::AudioVolumeUp => key::XF86_AudioRaiseVolume,
        Code::MediaPlay => key::XF86_AudioPlay,
        Code::MediaPause => key::XF86_AudioPause,
        Code::MediaStop => key::XF86_AudioStop,
        Code::MediaTrackNext => key::XF86_AudioNext,
        Code::MediaTrackPrevious => key::XF86_AudioPrev,
        Code::Pause => key::Pause,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use x11rb::protocol::xtest::ConnectionExt as _;

    // presses (or releases) each keysym in order through XTEST, as a keyboard would
    fn fake_keys(conn: &RustConnection, keysyms: &[u32], press: bool) {
        // KeyPress and KeyRelease event codes
        let kind = if press { 2 } else { 3 };
        for &keysym in keysyms {
            let keycode = keysym_to_keycode(conn, keysym)
                .unwrap()
                .unwrap_or_else(|| panic!("no keycode for keysym {keysym:#x}"));
            conn.xtest_fake_input(kind, keycode, x11rb::CURRENT_TIME, x11rb::NONE, 0, 0, 0)
                .unwrap()
                .check()
                .unwrap();
        }
    }

    #[test]
    fn grabbed_hotkey_reports_press_and_release_without_polling() {
        let Ok((keyboard, _)) = RustConnection::connect(None) else {
            assert!(
                std::env::var_os("CAPSCR_REQUIRE_CAPTURE").is_none(),
                "capture CI has no X server for the hotkey grab test"
            );
            eprintln!("no X server for the hotkey grab test");
            return;
        };
        let grabs = X11Grabs::connect().expect("grab connection");
        let hotkey = HotKey::new(
            Some(Modifiers::CONTROL | Modifiers::ALT | Modifiers::SHIFT),
            Code::F12,
        );
        grabs.register(hotkey).expect("first grab");
        assert_eq!(
            grabs.register(hotkey).unwrap_err(),
            format!("HotKey already registered: {hotkey:?}")
        );
        let events = receiver();
        while events.try_recv().is_ok() {}
        use xkeysym::key;
        let chord = [key::Control_L, key::Alt_L, key::Shift_L, key::F12];
        let wait = Duration::from_secs(5);

        fake_keys(&keyboard, &chord, true);
        assert_eq!(events.recv_timeout(wait), Ok((hotkey.id(), true)));
        fake_keys(&keyboard, &[key::F12], false);
        assert_eq!(events.recv_timeout(wait), Ok((hotkey.id(), false)));

        // a second press after release fires again
        fake_keys(&keyboard, &[key::F12], true);
        assert_eq!(events.recv_timeout(wait), Ok((hotkey.id(), true)));
        fake_keys(&keyboard, &[key::F12], false);
        assert_eq!(events.recv_timeout(wait), Ok((hotkey.id(), false)));

        // released, the chord no longer reaches the grab
        grabs.unregister(hotkey);
        fake_keys(&keyboard, &[key::F12], true);
        fake_keys(&keyboard, &[key::F12], false);
        let mods = [key::Shift_L, key::Alt_L, key::Control_L];
        fake_keys(&keyboard, &mods, false);
        assert!(events.recv_timeout(Duration::from_millis(300)).is_err());

        // the same chord registers again once released
        grabs.register(hotkey).expect("grab after unregister");
        grabs.unregister(hotkey);
    }
}
