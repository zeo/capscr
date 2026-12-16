use crate::config::{CaptureTask, Config};
use crate::plugin::PluginManager;
use crate::recording::{GifRecorder, RecordingState};
use crate::upload::records::UploadRecords;
use crossbeam_channel::Sender;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, RwLock};

const RECENT_UPLOADS_CAP: usize = 5;
const THUMBNAIL_DECODE_LIMIT: usize = 2;

pub(crate) type ThumbnailResult = std::result::Result<String, String>;
pub(crate) type ThumbnailReceiver =
    tokio::sync::watch::Receiver<Option<ThumbnailResult>>;

// the pause hotkey rides the task binding table under a reserved id
pub const PAUSE_BINDING_ID: &str = "__pause_recording";

pub fn pause_binding(config: &crate::config::Config) -> Option<CaptureTask> {
    let hotkey = config.hotkeys.pause_recording.trim();
    (!hotkey.is_empty()).then(|| CaptureTask {
        id: PAUSE_BINDING_ID.to_string(),
        name: "Pause recording".to_string(),
        hotkey: hotkey.to_string(),
        ..Default::default()
    })
}

pub enum HotkeyCommand {
    Reload { tasks: Vec<CaptureTask> },
}

// per-task hotkey registration status, surfaced in the hub Tasks view + the
// hotkey_diagnostics command. populated by record_hotkey_status() each time
// the hotkey thread flushes a new binding set.
#[derive(Debug, Clone)]
pub enum HotkeyStatus {
    Live,
    Failed { reason: String },
}

// The loader holds this gate only while publishing readiness, never
// during plugin compilation or the manager swap. Taking the same gate
// around the wait predicate prevents losing a notification at startup.
#[derive(Default)]
struct PluginReadiness {
    ready: AtomicBool,
    gate: Mutex<()>,
    loaded: Condvar,
}

impl PluginReadiness {
    fn signal(&self) {
        let _guard = self.gate.lock().unwrap();
        self.ready.store(true, Ordering::SeqCst);
        self.loaded.notify_all();
    }

    #[inline]
    fn wait(&self, max: std::time::Duration) {
        if !self.ready.load(Ordering::SeqCst) {
            self.wait_for_loader(max);
        }
    }

    #[cold]
    fn wait_for_loader(&self, max: std::time::Duration) {
        let start = std::time::Instant::now();
        let guard = self.gate.lock().unwrap();
        let remaining = max.saturating_sub(start.elapsed());
        drop(
            self.loaded
                .wait_timeout_while(guard, remaining, |_| !self.ready.load(Ordering::SeqCst))
                .unwrap(),
        );
    }
}

pub struct AppState {
    pub config: Mutex<Config>,
    // RwLock (not Mutex): dispatch takes &self and only reads, so concurrent
    // dispatches share a read lock — a slow hook can't block another event's
    // dispatch. load_all runs once at startup before this lock is constructed.
    pub plugin_manager: RwLock<PluginManager>,
    // human-readable failures from the latest load_plugins pass, surfaced to the
    // plugins tab via the plugin_load_errors command so a broken plugin isn't a
    // silent no-op
    pub plugin_load_errors: Mutex<Vec<String>>,
    // one load at a time, so the last swap always reflects the newest disk state
    plugin_load: Mutex<()>,
    // flipped true once the background plugin load (load_plugins) finishes its
    // swap. capture dispatch briefly waits on this so a capture fired right
    // after launch (e.g. a jump-list/hotkey shot) still runs on_capture hooks
    // instead of racing the load and silently skipping every plugin.
    plugins_ready: PluginReadiness,
    pub hotkey_tx: Mutex<Option<Sender<HotkeyCommand>>>,
    pub gif_recorder: Mutex<Option<GifRecorder>>,
    pub recording_state: Mutex<RecordingState>,
    pub recording_task_id: Mutex<Option<String>>,
    pub last_save: Mutex<Option<PathBuf>>,
    pub last_upload: Mutex<Option<UploadRecord>>,
    pub recent_uploads: Mutex<VecDeque<UploadRecord>>,
    upload_records: Mutex<Option<UploadRecords>>,
    pub editor_image_path: Mutex<Option<String>>,
    pub capture_in_progress: AtomicBool,
    pub pending_file_mutations: AtomicUsize,
    pub shutdown_in_progress: AtomicBool,
    pub exit_worker_running: AtomicBool,
    pub(crate) thumbnail_decode_gate: Arc<tokio::sync::Semaphore>,
    pub(crate) thumbnail_jobs: Mutex<HashMap<PathBuf, ThumbnailReceiver>>,
    pub pending_hub_close_requests: Mutex<HashSet<String>>,
    // set for the one close of the hub that the close hook lets through
    pub hub_close_approved: AtomicBool,
    // on while the editor page wants to be asked before its window closes
    pub editor_close_guarded: AtomicBool,
    // user-toggled global kill switch. mirrors config.hotkeys.disabled_globally
    // for in-memory speed; AppState::new restores it from disk so the toggle
    // survives restart.
    pub hotkeys_disabled: AtomicBool,
    // task_id → live/failed status. updated by the hotkey thread after every
    // register/reload pass.
    pub hotkey_status: Mutex<HashMap<String, HotkeyStatus>>,
    pub pinned_images: Mutex<HashMap<String, String>>,
    // last committed region selection, so a "region (last)" task can re-fire the
    // same rectangle without showing the selector. None until the first drag.
    pub last_region: Mutex<Option<crate::capture::Rectangle>>,
    // canonical paths the OS delivered via window drag-drop. upload_file trusts a
    // path only if the user actually dropped it (or it's one of capscr's own
    // files), so a webview-supplied arbitrary path can't be uploaded off disk.
    pub dropped_paths: Mutex<HashSet<PathBuf>>,
    // one-time messages from config load, drained by the hub once it can toast
    pub startup_notices: Mutex<Vec<String>>,
}

// a session's dropped-path set won't grow past a real user's drags, but cap it
// so a pathological stream of distinct drops can't accumulate unboundedly
const DROPPED_PATHS_CAP: usize = 4096;

static APP_STATE: OnceLock<AppState> = OnceLock::new();

/// keeps the state for the life of the process; the first call wins
pub fn manage(state: AppState) {
    let _ = APP_STATE.set(state);
}

pub fn app_state() -> &'static AppState {
    APP_STATE
        .get()
        .expect("the app state is managed before the app runs")
}

#[derive(Clone, Debug)]
pub struct UploadRecord {
    pub url: String,
}

impl AppState {
    pub fn new(config: Config) -> Self {
        // plugins are loaded off-thread after construction (see load_plugins),
        // so the tray icon appears immediately instead of waiting on the
        // cranelift JIT compile of every enabled WASM plugin. until the
        // background load swaps the manager in, dispatch sees zero plugins,
        // which matches the existing no-plugin behaviour.
        let plugin_manager = PluginManager::new();

        let disabled = config.hotkeys.disabled_globally;
        Self {
            config: Mutex::new(config),
            plugin_manager: RwLock::new(plugin_manager),
            plugin_load_errors: Mutex::new(Vec::new()),
            plugin_load: Mutex::new(()),
            plugins_ready: PluginReadiness::default(),
            hotkey_tx: Mutex::new(None),
            gif_recorder: Mutex::new(None),
            recording_state: Mutex::new(RecordingState::Idle),
            recording_task_id: Mutex::new(None),
            last_save: Mutex::new(None),
            last_upload: Mutex::new(None),
            recent_uploads: Mutex::new(VecDeque::with_capacity(RECENT_UPLOADS_CAP)),
            upload_records: Mutex::new(None),
            editor_image_path: Mutex::new(None),
            capture_in_progress: AtomicBool::new(false),
            pending_file_mutations: AtomicUsize::new(0),
            shutdown_in_progress: AtomicBool::new(false),
            exit_worker_running: AtomicBool::new(false),
            thumbnail_decode_gate: Arc::new(tokio::sync::Semaphore::new(
                THUMBNAIL_DECODE_LIMIT,
            )),
            thumbnail_jobs: Mutex::new(HashMap::new()),
            pending_hub_close_requests: Mutex::new(HashSet::new()),
            hub_close_approved: AtomicBool::new(false),
            editor_close_guarded: AtomicBool::new(false),
            hotkeys_disabled: AtomicBool::new(disabled),
            hotkey_status: Mutex::new(HashMap::new()),
            pinned_images: Mutex::new(HashMap::new()),
            last_region: Mutex::new(None),
            dropped_paths: Mutex::new(HashSet::new()),
            startup_notices: Mutex::new(Vec::new()),
        }
    }

    /// record canonicalized paths the OS delivered to a window drag-drop, so
    /// upload_file can later confirm the user really dropped a given file
    pub fn remember_dropped_paths<I: IntoIterator<Item = PathBuf>>(&self, paths: I) {
        let mut set = self.dropped_paths.lock().unwrap();
        for p in paths {
            if let Ok(canonical) = std::fs::canonicalize(&p) {
                if set.len() >= DROPPED_PATHS_CAP {
                    set.clear();
                }
                set.insert(canonical);
            }
        }
    }

    pub fn was_dropped(&self, canonical: &Path) -> bool {
        self.dropped_paths.lock().unwrap().contains(canonical)
    }

    /// load and instantiate plugins, then atomically swap them into the live
    /// manager. Built off-lock so the (potentially slow) cranelift compile of
    /// each WASM plugin never holds the dispatch read-lock; only the final swap
    /// takes the write lock and it's instant. Intended to run on a background
    /// thread spawned at startup so the tray isn't blocked.
    pub fn load_plugins(&self) {
        let _loading = self.plugin_load.lock().unwrap();
        let mut pm = PluginManager::new();
        let errors = pm.load_all();
        for err in &errors {
            tracing::warn!("Plugin load error: {}", err);
        }
        *self.plugin_load_errors.lock().unwrap() = errors;
        *self.plugin_manager.write().unwrap() = pm;
        self.plugins_ready.signal();
        // cranelift's compile scratch is freed by now, but glibc keeps it mapped
        crate::heap::trim_soon();
    }

    /// block up to `max` for the background plugin load to finish so a capture
    /// dispatched right after launch still sees the loaded plugins. interactive
    /// captures effectively never wait — the user's region/window selection time
    /// already covers the sub-second load — so this only costs anything for an
    /// instant capture fired during the load window, and it's bounded so a slow
    /// or stuck load can never hang the capture.
    pub fn await_plugins_ready(&self, max: std::time::Duration) {
        self.plugins_ready.wait(max);
    }

    pub fn send_hotkey_reload(&self, mut tasks: Vec<CaptureTask>) {
        if !self.hotkeys_disabled.load(Ordering::SeqCst) {
            tasks.extend(pause_binding(&self.config.lock().unwrap()));
        }
        if let Some(tx) = self.hotkey_tx.lock().unwrap().as_ref() {
            let _ = tx.send(HotkeyCommand::Reload { tasks });
        }
    }

    /// push a new upload onto the recent-uploads ring (most-recent-first, cap 5)
    /// and also set last_upload for back-compat with the existing copy-last-url
    /// tray path
    pub fn record_upload(&self, record: UploadRecord) {
        *self.last_upload.lock().unwrap() = Some(record.clone());
        let mut recent = self.recent_uploads.lock().unwrap();
        // drop any existing entry with the same url so the new one bubbles to
        // the front without duplicates
        recent.retain(|r| r.url != record.url);
        recent.push_front(record);
        while recent.len() > RECENT_UPLOADS_CAP {
            recent.pop_back();
        }
    }

    /// the per-capture upload records, read from disk on first use. None when
    /// the platform has no app data dir
    pub fn with_upload_records<T>(&self, f: impl FnOnce(&mut UploadRecords) -> T) -> Option<T> {
        let mut records = self.upload_records.lock().unwrap();
        if records.is_none() {
            let file = crate::config::project_dirs()?
                .data_dir()
                .join("uploads.json");
            *records = Some(UploadRecords::load(file));
        }
        records.as_mut().map(f)
    }
}

#[cfg(test)]
mod readiness_tests {
    use super::*;
    use std::sync::Barrier;
    use std::time::Duration;

    #[test]
    fn timing_out_does_not_mark_plugins_ready() {
        let readiness = PluginReadiness::default();
        readiness.wait(Duration::ZERO);
        assert!(!readiness.ready.load(Ordering::SeqCst));
        readiness.signal();
        readiness.wait(Duration::ZERO);
        assert!(readiness.ready.load(Ordering::SeqCst));
    }

    #[test]
    fn readiness_survives_racing_waits_and_reloads() {
        let readiness = PluginReadiness::default();
        let start = Barrier::new(5);
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    start.wait();
                    readiness.wait(Duration::from_secs(3));
                    assert!(readiness.ready.load(Ordering::SeqCst));
                });
            }
            start.wait();
            readiness.signal();
        });
        readiness.signal();
        assert!(readiness.ready.load(Ordering::SeqCst));
    }
}
