// from a pressed hotkey until the pixels are taken, all of capscr runs ahead of
// ordinary programs. at normal priority the selector opened seconds late or not at
// all while something else held every core. it is the process that is raised because
// threads don't pass their own priority on to the ones they start

use std::sync::Mutex;

struct State {
    holders: usize,
    before: u32,
}

static STATE: Mutex<State> = Mutex::new(State {
    holders: 0,
    before: 0,
});

pub struct Hurry(());

impl Hurry {
    pub fn new() -> Self {
        undisturbed(|| {
            let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
            if state.holders == 0 {
                state.before = raise();
            }
            state.holders += 1;
        });
        Self(())
    }
}

impl Drop for Hurry {
    fn drop(&mut self) {
        undisturbed(|| {
            let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
            state.holders -= 1;
            if state.holders == 0 {
                restore(state.before);
            }
        });
    }
}

// on a full cpu a thread can lose its core the moment the process is back to normal. it
// must not hold the lock by then, or the next press waits seconds for it
#[cfg(windows)]
fn undisturbed(work: impl FnOnce()) {
    use windows::Win32::System::Threading::{
        GetCurrentThread, GetThreadPriority, SetThreadPriority, THREAD_PRIORITY,
        THREAD_PRIORITY_TIME_CRITICAL,
    };
    unsafe {
        let thread = GetCurrentThread();
        let before = THREAD_PRIORITY(GetThreadPriority(thread));
        let _ = SetThreadPriority(thread, THREAD_PRIORITY_TIME_CRITICAL);
        work();
        let _ = SetThreadPriority(thread, before);
    }
}

#[cfg(not(windows))]
fn undisturbed(work: impl FnOnce()) {
    work();
}

// for the two threads that wait for hotkeys: above every ordinary thread, and only
// awake for the microseconds a key event takes
#[cfg(windows)]
pub fn answer_keys_first() {
    use windows::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL,
    };
    if let Err(e) = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL) }
    {
        tracing::warn!("raising the priority of a hotkey thread failed: {e}");
    }
}

// returns the class to go back to, or 0 when nothing changed
#[cfg(windows)]
fn raise() -> u32 {
    use windows::Win32::System::Threading::{
        GetCurrentProcess, GetPriorityClass, SetPriorityClass, HIGH_PRIORITY_CLASS,
        REALTIME_PRIORITY_CLASS,
    };
    unsafe {
        let process = GetCurrentProcess();
        let before = GetPriorityClass(process);
        if before == HIGH_PRIORITY_CLASS.0 || before == REALTIME_PRIORITY_CLASS.0 {
            return 0;
        }
        match SetPriorityClass(process, HIGH_PRIORITY_CLASS) {
            Ok(()) => before,
            Err(_) => 0,
        }
    }
}

#[cfg(windows)]
fn restore(before: u32) {
    use windows::Win32::System::Threading::{
        GetCurrentProcess, SetPriorityClass, PROCESS_CREATION_FLAGS,
    };
    if before != 0 {
        let _ = unsafe { SetPriorityClass(GetCurrentProcess(), PROCESS_CREATION_FLAGS(before)) };
    }
}

#[cfg(not(windows))]
fn raise() -> u32 {
    0
}

#[cfg(not(windows))]
fn restore(_before: u32) {}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use windows::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentThread, GetPriorityClass, GetThreadPriority,
        HIGH_PRIORITY_CLASS, THREAD_PRIORITY_NORMAL,
    };

    #[test]
    fn the_last_capture_to_finish_puts_the_priority_back() {
        let class = || unsafe { GetPriorityClass(GetCurrentProcess()) };
        let before = class();
        assert_ne!(before, HIGH_PRIORITY_CLASS.0);
        let first = Hurry::new();
        assert_eq!(class(), HIGH_PRIORITY_CLASS.0);
        let second = Hurry::new();
        drop(first);
        assert_eq!(class(), HIGH_PRIORITY_CLASS.0);
        drop(second);
        assert_eq!(class(), before);
        let thread = unsafe { GetThreadPriority(GetCurrentThread()) };
        assert_eq!(
            thread, THREAD_PRIORITY_NORMAL.0,
            "its own priority is back too"
        );
    }
}
