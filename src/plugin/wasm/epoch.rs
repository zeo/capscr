// One 10 ms clock per engine. No guest can run without a guard, and a
// background plugin in an otherwise idle tray needs no ticking at all.
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{sync_channel, SyncSender, TrySendError};
use std::sync::Arc;
use std::time::{Duration, Instant};

const TICK: Duration = Duration::from_millis(10);

// Preserve the shared clock's phase across idle gaps. A new hook can
// start anywhere within a tick; restarting a full period each time would
// silently extend the shortest deadlines. No idle ticks are replayed.
fn until_next_tick(elapsed: Duration) -> Duration {
    let fraction = elapsed.as_nanos() % TICK.as_nanos();
    TICK - Duration::from_nanos(fraction as u64)
}

#[derive(Clone)]
pub(super) struct EpochClock {
    active: Arc<AtomicUsize>,
    wake: SyncSender<()>,
}

pub(super) struct Executing<'a>(&'a AtomicUsize);

impl Drop for Executing<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl EpochClock {
    pub(super) fn start(tick: impl Fn() + Send + 'static) -> std::io::Result<Self> {
        let active = Arc::new(AtomicUsize::new(0));
        let running = active.clone();
        let (wake, idle) = sync_channel(1);
        std::thread::Builder::new()
            .name("capscr-wasm-epoch".into())
            .spawn(move || {
                // Dropping the last host/plugin disconnects even a parked worker.
                let mut phase = Instant::now();
                while idle.recv().is_ok() {
                    let mut wait = until_next_tick(phase.elapsed());
                    while running.load(Ordering::SeqCst) != 0 {
                        std::thread::sleep(wait);
                        tick();
                        phase = Instant::now();
                        wait = TICK;
                    }
                }
            })?;
        Ok(Self { active, wake })
    }

    pub(super) fn enter(&self) -> std::io::Result<Executing<'_>> {
        self.active.fetch_add(1, Ordering::SeqCst);
        let guard = Executing(&self.active);
        // A full channel already guarantees a wake. Overlapping hooks never
        // reset the timer or wait for the worker to finish its current tick.
        if let Err(TrySendError::Disconnected(())) = self.wake.try_send(()) {
            return Err(std::io::Error::other("plugin epoch clock stopped"));
        }
        Ok(guard)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{channel, RecvTimeoutError};

    #[test]
    fn idle_preserves_phase_without_replaying_ticks() {
        assert_eq!(until_next_tick(Duration::ZERO), TICK);
        assert_eq!(until_next_tick(TICK), TICK);
        assert_eq!(
            until_next_tick(Duration::from_millis(503)),
            Duration::from_millis(7)
        );
        assert_eq!(
            until_next_tick(Duration::from_micros(59_999)),
            Duration::from_micros(1)
        );
    }

    #[test]
    fn idle_overlap_resume_and_reload() {
        let (tx, pulses) = channel();
        let clock = EpochClock::start(move || {
            let _ = tx.send(());
        })
        .unwrap();
        let limit = Duration::from_secs(3);
        let first = clock.enter().unwrap();
        let plugin = clock.clone();
        let second = plugin.enter().unwrap();
        drop(first);
        drop(clock);
        pulses.recv_timeout(limit).unwrap();
        drop(second);
        assert_eq!(plugin.active.load(Ordering::SeqCst), 0);
        // A tick in flight can finish after the final call returns.
        let start = std::time::Instant::now();
        while pulses.recv_timeout(Duration::from_millis(60)).is_ok() {
            assert!(start.elapsed() < limit, "idle clock kept ticking");
        }
        let again = plugin.enter().unwrap();
        pulses.recv_timeout(limit).unwrap();
        drop(again);
        drop(plugin);
        let start = std::time::Instant::now();
        loop {
            match pulses.recv_timeout(limit) {
                Ok(()) => assert!(start.elapsed() < limit, "worker did not stop"),
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => panic!("worker did not stop"),
            }
        }
    }

    #[test]
    fn disconnected_worker_refuses_execution() {
        let (wake, idle) = sync_channel(1);
        drop(idle);
        let clock = EpochClock {
            active: Arc::new(AtomicUsize::new(0)),
            wake,
        };
        assert!(clock.enter().is_err());
        assert_eq!(clock.active.load(Ordering::SeqCst), 0);
    }
}
