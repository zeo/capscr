#[cfg(any(windows, target_os = "linux"))]
const SCREENSHOT_WAV: &[u8] = include_bytes!("../assets/screenshot.wav");
#[cfg(any(windows, target_os = "linux"))]
const UPLOAD_WAV: &[u8] = include_bytes!("../assets/upload.wav");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sound {
    Screenshot,
    Upload,
}

impl Sound {
    pub fn play_if_enabled(self, enabled: bool) {
        if enabled {
            self.play();
        }
    }

    pub fn play(self) {
        #[cfg(windows)]
        {
            engine::play(self);
        }
        #[cfg(target_os = "linux")]
        {
            linux_player::play(self);
        }
    }
}

// Publish in settings-save order, then spawn the returned work outside the
// config lock. Windows also needs the falling edge: while enabled a silent
// loop keeps the output device awake for low-latency cues.
pub fn audio_change(was_enabled: bool, enabled: bool) -> Option<fn()> {
    if was_enabled == enabled {
        return None;
    }
    #[cfg(windows)]
    {
        engine::set_enabled(enabled);
        Some(engine::refresh)
    }
    #[cfg(not(windows))]
    {
        #[cfg(target_os = "linux")]
        if enabled {
            return Some(linux_player::warm);
        }
        None
    }
}

// linux cue playback: the bundled wavs are written once into the app cache
// dir, then played through the first CLI player that works — paplay covers
// pulseaudio and pipewire-pulse, aplay is the bare-alsa fallback, ffplay the
// ffmpeg-only case. the working player is remembered after the first probe.
#[cfg(target_os = "linux")]
mod linux_player {
    use super::Sound;
    use std::path::PathBuf;
    use std::sync::OnceLock;

    static CUE_DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    static PLAYER: OnceLock<Option<&'static str>> = OnceLock::new();

    fn cue_path(sound: Sound) -> Option<PathBuf> {
        let dir = CUE_DIR
            .get_or_init(|| {
                let dirs = crate::config::project_dirs()?;
                let dir = dirs.cache_dir().join("cues");
                std::fs::create_dir_all(&dir).ok()?;
                Some(dir)
            })
            .clone()?;
        let (name, bytes) = match sound {
            Sound::Screenshot => ("screenshot.wav", super::SCREENSHOT_WAV),
            Sound::Upload => ("upload.wav", super::UPLOAD_WAV),
        };
        let path = dir.join(name);
        let current_len = std::fs::metadata(&path).map(|m| m.len() as usize).ok();
        if current_len != Some(bytes.len()) {
            std::fs::write(&path, bytes).ok()?;
        }
        Some(path)
    }

    fn player() -> Option<&'static str> {
        *PLAYER.get_or_init(|| {
            for candidate in ["paplay", "pw-play", "aplay", "ffplay"] {
                let probe = std::process::Command::new(candidate)
                    .arg("--version")
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status();
                if probe.is_ok() {
                    return Some(candidate);
                }
            }
            tracing::info!("no audio cue player found (tried paplay/pw-play/aplay/ffplay)");
            None
        })
    }

    pub fn warm() {
        let _ = cue_path(Sound::Screenshot);
        let _ = cue_path(Sound::Upload);
        let _ = player();
    }

    pub fn play(sound: Sound) {
        std::thread::spawn(move || {
            let (Some(player), Some(path)) = (player(), cue_path(sound)) else {
                return;
            };
            let mut cmd = std::process::Command::new(player);
            if player == "ffplay" {
                cmd.args(["-nodisp", "-autoexit", "-loglevel", "quiet"]);
            }
            let _ = cmd
                .arg(&path)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        });
    }
}

#[cfg(windows)]
mod engine {
    use super::Sound;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Mutex, OnceLock, RwLock};
    use windows::Win32::Foundation::{RPC_E_CHANGED_MODE, S_FALSE};
    use windows::Win32::Media::Audio::XAudio2::{
        IXAudio2, IXAudio2MasteringVoice, IXAudio2SourceVoice, IXAudio2VoiceCallback,
        XAudio2CreateWithVersionInfo, XAUDIO2_BUFFER, XAUDIO2_COMMIT_NOW,
        XAUDIO2_DEFAULT_PROCESSOR, XAUDIO2_END_OF_STREAM, XAUDIO2_LOOP_INFINITE,
        XAUDIO2_VOICE_STATE,
    };
    use windows::Win32::Media::Audio::{AudioCategory_SoundEffects, WAVEFORMATEX, WAVE_FORMAT_PCM};
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

    // NTDDI_WIN8 = 0x06020000 — XAudio2 ships in Windows 8+, and the
    // 2.8 DLL (xaudio2_8.dll) is the one bound by the windows crate.
    const NTDDI_WIN8: u32 = 0x06020000;

    struct PreparedSound {
        pcm: &'static [u8],
        voice: IXAudio2SourceVoice,
    }

    struct Engine {
        xaudio2: IXAudio2,
        _mastering_voice: IXAudio2MasteringVoice,
        screenshot: Mutex<PreparedSound>,
        upload: Mutex<PreparedSound>,
        // held to keep the infinite-loop silence playing on the WASAPI
        // output endpoint — dropping these would stop the keep-alive and
        // re-introduce the 50-200 ms device-wake penalty on the first
        // capture cue after the OS lets the endpoint idle.
        _keepalive_voice: IXAudio2SourceVoice,
        _keepalive_silence: &'static [u8],
    }

    // SAFETY: IXAudio2 + voices are COM objects documented to be safe to
    // call from any thread once the engine is initialized. Voice methods
    // (Start, Stop, SubmitSourceBuffer, GetState) are explicitly thread-safe
    // per MSDN's XAudio2 threading model.
    unsafe impl Send for Engine {}
    unsafe impl Sync for Engine {}

    static ENGINE: OnceLock<Option<Engine>> = OnceLock::new();

    static ENABLED: AtomicBool = AtomicBool::new(false);
    // Serialise settings workers, not normal playback. The voices and their
    // permanent buffers stay alive across StopEngine/StartEngine.
    static PAUSED: RwLock<bool> = RwLock::new(false);

    pub fn set_enabled(enabled: bool) {
        ENABLED.store(enabled, Ordering::Release);
    }

    pub fn refresh() {
        if refresh_once() {
            // StopEngine freezes queued buffers, which would otherwise replay
            // on unmute. Let the existing cues finish as before, then recheck
            // once. Both bundled sounds are shorter than 300 ms.
            std::thread::sleep(std::time::Duration::from_millis(500));
            refresh_once();
        }
    }

    // True only when a mute has to wait for an in-flight cue. A stale
    // worker always follows the latest committed preference.
    fn refresh_once() -> bool {
        let mut paused = PAUSED.write().unwrap();
        if ENABLED.load(Ordering::Acquire) {
            ensure_initialized();
        }
        let Some(Some(engine)) = ENGINE.get() else {
            return false;
        };
        // Recheck after the potentially slow device startup. Exclusive access
        // prevents a submission between the last queue check and StopEngine.
        match action(ENABLED.load(Ordering::Acquire), *paused, || {
            engine.screenshot.lock().unwrap().queued() || engine.upload.lock().unwrap().queued()
        }) {
            Action::Wait => return true,
            Action::Pause => {
                unsafe { engine.xaudio2.StopEngine() };
                *paused = true;
            }
            Action::Resume => match unsafe { engine.xaudio2.StartEngine() } {
                Ok(()) => *paused = false,
                Err(err) => tracing::warn!("could not resume audio: {err}"),
            },
            Action::None => {}
        }
        false
    }

    #[derive(Debug, PartialEq, Eq)]
    enum Action {
        None,
        Wait,
        Pause,
        Resume,
    }

    fn action(enabled: bool, paused: bool, queued: impl FnOnce() -> bool) -> Action {
        match (enabled, paused) {
            (true, true) => Action::Resume,
            (false, false) if queued() => Action::Wait,
            (false, false) => Action::Pause,
            _ => Action::None,
        }
    }

    #[cfg(test)]
    #[test]
    fn drain_before_pause_and_ignore_late_mute_after_reenable() {
        assert_eq!(action(false, false, || true), Action::Wait);
        assert_eq!(action(true, false, || unreachable!()), Action::None);
        assert_eq!(action(false, false, || false), Action::Pause);
        assert_eq!(action(false, true, || unreachable!()), Action::None);
        assert_eq!(action(true, true, || unreachable!()), Action::Resume);
    }

    impl PreparedSound {
        fn queued(&self) -> bool {
            let mut state = XAUDIO2_VOICE_STATE::default();
            unsafe { self.voice.GetState(&mut state, 0) };
            state.BuffersQueued > 0
        }
    }

    #[cfg(test)]
    #[test]
    fn bundled_cues_fit_the_drain_window() {
        for bytes in [super::SCREENSHOT_WAV, super::UPLOAD_WAV] {
            let (fmt, pcm) = parse_wav(bytes).unwrap();
            assert!(pcm.len() * 2 < fmt.nAvgBytesPerSec as usize);
        }
    }

    fn ensure_initialized() {
        ENGINE.get_or_init(|| {
            let started = std::time::Instant::now();
            let result = init();
            let elapsed_ms = started.elapsed().as_millis();
            match &result {
                Some(_) => tracing::info!("xaudio2 engine init ok in {elapsed_ms}ms"),
                None => tracing::warn!(
                    "xaudio2 engine init FAILED after {elapsed_ms}ms — sounds will be dropped"
                ),
            }
            result
        });
    }

    pub fn play(sound: Sound) {
        let start = std::time::Instant::now();
        // An older upload or capture may still have the pre-mute config.
        if !ENABLED.load(Ordering::Acquire) {
            return;
        }
        // Keep the normal screenshot and upload paths concurrent, but do
        // not queue into a paused mixer even if a hotkey beats the worker.
        let mut paused = PAUSED.read().unwrap();
        if *paused || ENGINE.get().is_none() {
            drop(paused);
            refresh_once();
            paused = PAUSED.read().unwrap();
            if *paused {
                return;
            }
        }
        let Some(Some(engine)) = ENGINE.get() else {
            tracing::warn!("xaudio2 engine not initialized; dropping sound {sound:?}");
            return;
        };
        let prepared_lock = match sound {
            Sound::Screenshot => &engine.screenshot,
            Sound::Upload => &engine.upload,
        };
        let prepared = match prepared_lock.lock() {
            Ok(g) if ENABLED.load(Ordering::Acquire) => g,
            _ => return,
        };

        // pessimistic: if a previous fire is still in flight, drop this
        // trigger rather than queueing. matches the prior behavior and
        // prevents back-to-back hotkey hammering from stuttering audio.
        if prepared.queued() {
            return;
        }

        let buffer = XAUDIO2_BUFFER {
            Flags: XAUDIO2_END_OF_STREAM,
            AudioBytes: prepared.pcm.len() as u32,
            pAudioData: prepared.pcm.as_ptr(),
            PlayBegin: 0,
            PlayLength: 0,
            LoopBegin: 0,
            LoopLength: 0,
            LoopCount: 0,
            pContext: std::ptr::null_mut(),
        };

        if let Err(e) = unsafe { prepared.voice.SubmitSourceBuffer(&buffer, None) } {
            let elapsed_us = start.elapsed().as_micros();
            tracing::warn!("SubmitSourceBuffer failed for {sound:?} after {elapsed_us}us: {e}");
            return;
        }
        if let Err(e) = unsafe { prepared.voice.Start(0, XAUDIO2_COMMIT_NOW) } {
            tracing::warn!("SourceVoice::Start failed for {sound:?}: {e}");
            return;
        }
        let elapsed_us = start.elapsed().as_micros();
        tracing::info!("Sound::play({sound:?}) submitted in {elapsed_us}us");
    }

    fn init() -> Option<Engine> {
        let (fmt, screenshot_pcm) = parse_wav(super::SCREENSHOT_WAV)?;
        let (fmt2, upload_pcm) = parse_wav(super::UPLOAD_WAV)?;
        if fmt.nChannels != fmt2.nChannels
            || fmt.nSamplesPerSec != fmt2.nSamplesPerSec
            || fmt.wBitsPerSample != fmt2.wBitsPerSample
        {
            tracing::warn!("screenshot.wav and upload.wav formats diverge — sound engine disabled");
            return None;
        }

        unsafe {
            // XAudio2's CreateMasteringVoice internally uses WASAPI, which
            // requires the calling thread to have COM initialized. our warm-up
            // thread is fresh, so initialise here with MTA so subsequent voice
            // calls from any thread succeed. RPC_E_CHANGED_MODE / S_FALSE mean
            // COM is already initialised in a different/same mode, both fine
            let co = CoInitializeEx(None, COINIT_MULTITHREADED);
            if co.is_err() && co != RPC_E_CHANGED_MODE && co != S_FALSE {
                tracing::warn!("CoInitializeEx failed: {co:?}");
                return None;
            }

            let mut xaudio2_opt: Option<IXAudio2> = None;
            if let Err(e) = XAudio2CreateWithVersionInfo(
                &mut xaudio2_opt,
                0,
                XAUDIO2_DEFAULT_PROCESSOR,
                NTDDI_WIN8,
            ) {
                tracing::warn!("XAudio2CreateWithVersionInfo failed: {e}");
                return None;
            }
            let xaudio2 = xaudio2_opt?;

            // mastering voice: input-channels=0 and input-rate=0 mean
            // "match the default device", letting XAudio2 pick whatever the
            // OS-selected output endpoint runs at. category is SoundEffects
            // (UI feedback) so we skip xbox game-bar's game-stream pipeline
            // that GameEffects routes through — that pipeline adds noticeable
            // latency to short cues on Win10/Win11.
            let mut mastering_opt: Option<IXAudio2MasteringVoice> = None;
            if let Err(e) = xaudio2.CreateMasteringVoice(
                &mut mastering_opt,
                0,
                0,
                0,
                windows::core::PCWSTR::null(),
                None,
                AudioCategory_SoundEffects,
            ) {
                tracing::warn!("CreateMasteringVoice failed: {e}");
                return None;
            }
            let mastering_voice = mastering_opt?;

            let screenshot_voice = create_source_voice(&xaudio2, &fmt)?;
            let upload_voice = create_source_voice(&xaudio2, &fmt)?;
            let keepalive_voice = create_source_voice(&xaudio2, &fmt)?;

            if let Err(e) = screenshot_voice.Start(0, XAUDIO2_COMMIT_NOW) {
                tracing::warn!("screenshot SourceVoice::Start failed: {e}");
                return None;
            }
            if let Err(e) = upload_voice.Start(0, XAUDIO2_COMMIT_NOW) {
                tracing::warn!("upload SourceVoice::Start failed: {e}");
                return None;
            }
            if let Err(e) = keepalive_voice.Start(0, XAUDIO2_COMMIT_NOW) {
                tracing::warn!("keepalive SourceVoice::Start failed: {e}");
                return None;
            }

            // a small slab of zeros (one WASAPI quantum's worth) queued on
            // an XAUDIO2_LOOP_INFINITE loop keeps the shared-mode output
            // device permanently scheduled — no idle, no wake penalty, no
            // periodic heartbeat thread. ~10 ms at the default device rate
            // is plenty. leak the boxed slice so the pointer we hand
            // XAUDIO2_BUFFER stays valid for the engine's lifetime
            // (process lifetime).
            let quantum_frames = ((fmt.nSamplesPerSec as usize) / 100).max(64);
            let silence_bytes = quantum_frames * (fmt.nBlockAlign as usize);
            let keepalive_silence: &'static [u8] =
                Box::leak(vec![0u8; silence_bytes].into_boxed_slice());

            let keepalive_buffer = XAUDIO2_BUFFER {
                Flags: 0,
                AudioBytes: keepalive_silence.len() as u32,
                pAudioData: keepalive_silence.as_ptr(),
                PlayBegin: 0,
                PlayLength: 0,
                LoopBegin: 0,
                LoopLength: 0,
                LoopCount: XAUDIO2_LOOP_INFINITE,
                pContext: std::ptr::null_mut(),
            };
            if let Err(e) = keepalive_voice.SubmitSourceBuffer(&keepalive_buffer, None) {
                tracing::warn!("keepalive infinite-loop submit failed: {e}");
            }

            Some(Engine {
                xaudio2,
                _mastering_voice: mastering_voice,
                screenshot: Mutex::new(PreparedSound {
                    pcm: screenshot_pcm,
                    voice: screenshot_voice,
                }),
                upload: Mutex::new(PreparedSound {
                    pcm: upload_pcm,
                    voice: upload_voice,
                }),
                _keepalive_voice: keepalive_voice,
                _keepalive_silence: keepalive_silence,
            })
        }
    }

    unsafe fn create_source_voice(
        xaudio2: &IXAudio2,
        fmt: &WAVEFORMATEX,
    ) -> Option<IXAudio2SourceVoice> {
        let mut voice_opt: Option<IXAudio2SourceVoice> = None;
        if let Err(e) = xaudio2.CreateSourceVoice(
            &mut voice_opt,
            fmt as *const WAVEFORMATEX,
            0,
            1.0,
            None::<&IXAudio2VoiceCallback>,
            None,
            None,
        ) {
            tracing::warn!("CreateSourceVoice failed: {e}");
            return None;
        }
        voice_opt
    }

    fn parse_wav(bytes: &'static [u8]) -> Option<(WAVEFORMATEX, &'static [u8])> {
        if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
            return None;
        }
        let mut fmt: Option<WAVEFORMATEX> = None;
        let mut pcm: Option<&'static [u8]> = None;
        let mut cursor = 12usize;
        while cursor + 8 <= bytes.len() {
            let id = &bytes[cursor..cursor + 4];
            let size = u32::from_le_bytes(bytes[cursor + 4..cursor + 8].try_into().ok()?) as usize;
            let payload = &bytes[cursor + 8..(cursor + 8 + size).min(bytes.len())];
            match id {
                b"fmt " if payload.len() >= 16 => {
                    let format_tag = u16::from_le_bytes(payload[0..2].try_into().ok()?);
                    if format_tag != WAVE_FORMAT_PCM as u16 {
                        return None;
                    }
                    fmt = Some(WAVEFORMATEX {
                        wFormatTag: format_tag,
                        nChannels: u16::from_le_bytes(payload[2..4].try_into().ok()?),
                        nSamplesPerSec: u32::from_le_bytes(payload[4..8].try_into().ok()?),
                        nAvgBytesPerSec: u32::from_le_bytes(payload[8..12].try_into().ok()?),
                        nBlockAlign: u16::from_le_bytes(payload[12..14].try_into().ok()?),
                        wBitsPerSample: u16::from_le_bytes(payload[14..16].try_into().ok()?),
                        cbSize: 0,
                    });
                }
                b"data" => {
                    // trim leading near-silence so the cue is audible
                    // immediately after SubmitSourceBuffer. both bundled WAVs
                    // ship with ~35-60ms of dead air at the start, which on
                    // top of WASAPI shared-mode quantum is the entire
                    // perceptible "sound is delayed" lag the user reports.
                    // assumption: 16-bit PCM (asserted at engine init).
                    if let Some(f) = fmt.as_ref() {
                        let bytes_per_frame =
                            (f.nChannels as usize) * (f.wBitsPerSample as usize / 8);
                        if bytes_per_frame > 0 && f.wBitsPerSample == 16 {
                            const SILENCE_THRESHOLD_I16: i16 = 200; // ~ -44 dBFS
                            let mut offset = 0usize;
                            while offset + bytes_per_frame <= payload.len() {
                                let mut any_loud = false;
                                for ch in 0..f.nChannels as usize {
                                    let so = offset + ch * 2;
                                    let s = i16::from_le_bytes([payload[so], payload[so + 1]]);
                                    if s.unsigned_abs() > SILENCE_THRESHOLD_I16 as u16 {
                                        any_loud = true;
                                        break;
                                    }
                                }
                                if any_loud {
                                    break;
                                }
                                offset += bytes_per_frame;
                            }
                            pcm = Some(&payload[offset..]);
                        } else {
                            pcm = Some(payload);
                        }
                    } else {
                        pcm = Some(payload);
                    }
                }
                _ => {}
            }
            cursor += 8 + size + (size & 1);
        }
        match (fmt, pcm) {
            (Some(f), Some(p)) => Some((f, p)),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn unchanged_settings_do_not_touch_audio() {
        assert!(super::audio_change(false, false).is_none());
        assert!(super::audio_change(true, true).is_none());
    }
}
