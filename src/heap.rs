// glibc keeps the pages a finished piece of work freed mapped in its arenas, and
// ceri hands memory back only for mimalloc and windows working sets, so a tray
// that once ran an encode, showed the hub, the editor or a selector, or compiled
// a plugin kept that peak heap resident: one JXL capture left about 69 MB, one
// AVIF capture about 40 MB and a 3.4 MB plugin module about 110 MB of freed heap
// at tray idle. trim_soon returns it 1.5 s after the work ends, when the worker
// threads have dropped what they held; requests in a burst share one trim.
// elsewhere it does nothing (windows working sets are ceri's, and other
// allocators trim themselves)
#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub fn trim_soon() {
    use std::sync::atomic::{AtomicBool, Ordering};
    static SCHEDULED: AtomicBool = AtomicBool::new(false);
    if SCHEDULED.swap(true, Ordering::AcqRel) {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("capscr-heap-trim".into())
        .stack_size(64 * 1024)
        .spawn(|| {
            std::thread::sleep(std::time::Duration::from_millis(1500));
            SCHEDULED.store(false, Ordering::Release);
            // safety: malloc_trim only returns free pages of every arena to the system
            unsafe {
                libc::malloc_trim(0);
            }
        });
    if spawned.is_err() {
        SCHEDULED.store(false, Ordering::Release);
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
pub fn trim_soon() {}
