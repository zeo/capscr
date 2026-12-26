use anyhow::{anyhow, Result};
use gif::{Encoder, Frame, Repeat};
use image::RgbaImage;
use std::borrow::Cow;
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, sync_channel, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::capture::{MonitorInfo, Rectangle, ScreenCapture};

// the post-stop gif encode is cpu-bound; the saving thread drops below normal
// for its duration so the desktop stays responsive
#[cfg(windows)]
struct BelowNormalPriority(windows::Win32::System::Threading::THREAD_PRIORITY);

#[cfg(windows)]
impl BelowNormalPriority {
    fn enter() -> Self {
        use windows::Win32::System::Threading::{
            GetCurrentThread, GetThreadPriority, SetThreadPriority, THREAD_PRIORITY,
            THREAD_PRIORITY_BELOW_NORMAL,
        };
        unsafe {
            let thread = GetCurrentThread();
            let previous = THREAD_PRIORITY(GetThreadPriority(thread));
            let _ = SetThreadPriority(thread, THREAD_PRIORITY_BELOW_NORMAL);
            Self(previous)
        }
    }
}

#[cfg(windows)]
impl Drop for BelowNormalPriority {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::System::Threading::SetThreadPriority(
                windows::Win32::System::Threading::GetCurrentThread(),
                self.0,
            );
        }
    }
}

use crate::config::{GifEngine, GifOptions, GifPalette};

fn find_best_monitor(rect: Rectangle) -> Option<MonitorInfo> {
    let monitors = crate::capture::list_monitors().ok()?;
    let mut best_monitor: Option<MonitorInfo> = None;
    let mut max_overlap_area = 0i64;

    for m in monitors {
        let rx1 = rect.x;
        let rx2 = rect.x.checked_add(rect.width as i32).unwrap_or(rect.x);
        let ry1 = rect.y;
        let ry2 = rect.y.checked_add(rect.height as i32).unwrap_or(rect.y);

        let mx1 = m.x;
        let mx2 = m.x.checked_add(m.width as i32).unwrap_or(m.x);
        let my1 = m.y;
        let my2 = m.y.checked_add(m.height as i32).unwrap_or(m.y);

        let ox1 = rx1.max(mx1);
        let ox2 = rx2.min(mx2);
        let oy1 = ry1.max(my1);
        let oy2 = ry2.min(my2);

        if ox1 < ox2 && oy1 < oy2 {
            let area = (ox2 - ox1) as i64 * (oy2 - oy1) as i64;
            if area > max_overlap_area {
                max_overlap_area = area;
                best_monitor = Some(m);
            }
        }
    }

    best_monitor
}

fn region_within_monitor(rect: Rectangle, monitor: &MonitorInfo) -> bool {
    let (Ok(rect_width), Ok(rect_height), Ok(monitor_width), Ok(monitor_height)) = (
        i32::try_from(rect.width),
        i32::try_from(rect.height),
        i32::try_from(monitor.width),
        i32::try_from(monitor.height),
    ) else {
        return false;
    };
    let (Some(rect_right), Some(rect_bottom), Some(monitor_right), Some(monitor_bottom)) = (
        rect.x.checked_add(rect_width),
        rect.y.checked_add(rect_height),
        monitor.x.checked_add(monitor_width),
        monitor.y.checked_add(monitor_height),
    ) else {
        return false;
    };

    rect.x >= monitor.x
        && rect.y >= monitor.y
        && rect_right <= monitor_right
        && rect_bottom <= monitor_bottom
}

use super::lzw::Lzw;
use super::mp4_stream::{ffmpeg_command, Mp4Streamer};
use super::spool::FrameSpool;
use super::{RecordingFormat, RecordingSettings, RecordingState, StopReason};

// insanity backstop above the theoretical max of 300s * 60fps
const MAX_FRAMES: usize = 21600;
const MAX_GIF_DIMENSION: u32 = 4096;
const MAX_GIF_FILE_SIZE: u64 = 500 * 1024 * 1024;
const MIN_FRAME_INTERVAL_MS: u64 = 16;
#[cfg(windows)]
const DIRECT_BLACK_RECHECK_FRAMES: u32 = 30;

// where kept frames go during capture. RAM stays flat either way: gif frames
// spool to a temp file for the post-stop encode, mp4 frames stream into a
// live ffmpeg child as they arrive
enum FrameSink {
    Gif {
        spool: FrameSpool,
        capture_end: Option<Duration>,
    },
    Mp4 {
        streamer: Mp4Streamer,
        capture_end: Option<Duration>,
    },
}

// Own the stop sender and wake token together: even a worker parked for an
// indefinite pause must see shutdown when its owner goes away.
struct CaptureWorker {
    stop: Sender<()>,
    thread: thread::Thread,
}

impl Drop for CaptureWorker {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        self.thread.unpark();
    }
}

// Single monitor, multiple producers. A capture can finish even before its
// monitor starts, so retain a wake until the monitor checks the app state.
#[derive(Default)]
pub(crate) struct RecordingWake {
    pending: Mutex<bool>,
    ready: Condvar,
}

impl RecordingWake {
    pub(crate) fn notify(&self) {
        *self.pending.lock().unwrap_or_else(|e| e.into_inner()) = true;
        self.ready.notify_one();
    }

    pub(crate) fn wait(&self) {
        let pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let mut pending = self
            .ready
            .wait_while(pending, |ready| !*ready)
            .unwrap_or_else(|e| e.into_inner());
        *pending = false;
    }
}

// This identity survives moves out of and back into the app's slot on
// failed quit. Two starts of the same task never share recorder state.
pub(crate) struct RecordingSession(Arc<Mutex<RecordingState>>);

impl RecordingSession {
    pub(crate) fn owns(&self, recorder: &GifRecorder) -> bool {
        Arc::ptr_eq(&self.0, &recorder.state)
    }
}

pub struct GifRecorder {
    state: Arc<Mutex<RecordingState>>,
    settings: RecordingSettings,
    sink: Arc<Mutex<Option<FrameSink>>>,
    stop_reason: Arc<Mutex<Option<StopReason>>>,
    worker: Option<CaptureWorker>,
    monitor: Option<Arc<RecordingWake>>,
    // read every tick so the frame can be moved and resized mid-recording
    region: Arc<Mutex<Option<Rectangle>>>,
    paused: Arc<AtomicBool>,
    audio_tracks: Vec<AudioTrack>,
    audio_started: Option<Instant>,
    // paused stretches of the audio clock, cut from the track at mux time
    audio_pauses: Mutex<Vec<(Duration, Option<Duration>)>>,
}

// map capture timestamps and the final horizon onto a discrete output clock.
// Rounding every frame independently drifts by up to one unit per frame — a 15fps gif loses
// 6.7ms each frame and plays ~11% fast — so the schedule tracks the cumulative
// target instead, keeping total drift under one unit for any length. A frame
// whose slot lands below `min_units` gets 0 (the caller drops it and its time
// folds into the next frame); a hold beyond `max_units` is cut there and the
// clock resyncs, so one bad gap can't freeze playback
fn schedule_frames(
    times: &[Duration],
    nominal: Duration,
    capture_end: Option<Duration>,
    units_per_sec: f64,
    min_units: u64,
    max_units: u64,
) -> Vec<u64> {
    let mut emitted: u64 = 0;
    let mut schedule: Vec<u64> = times
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let nominal_end = t.saturating_add(nominal);
            let end = match times.get(i + 1) {
                Some(next) => *next.max(t),
                None => capture_end.unwrap_or(nominal_end).max(nominal_end),
            };
            let target = (end.as_secs_f64() * units_per_sec).round() as u64;
            let slot = target.saturating_sub(emitted);
            if slot < min_units {
                0
            } else if slot > max_units {
                emitted = target;
                max_units
            } else {
                emitted += slot;
                slot
            }
        })
        .collect();

    // never emit an empty recording: if every frame rounded away, keep the
    // last one for the minimum visible hold
    if !schedule.is_empty() && schedule.iter().all(|&u| u == 0) {
        *schedule.last_mut().unwrap() = min_units;
    }
    schedule
}

// gif delays count in hundredths of a second; players treat <2cs as a slow
// 10cs default, so that's the drop threshold. 6000cs caps a single hold at 60s
fn gif_delay_schedule(
    times: &[Duration],
    nominal: Duration,
    capture_end: Option<Duration>,
) -> Vec<u16> {
    schedule_frames(times, nominal, capture_end, 100.0, 2, 6000)
        .into_iter()
        .map(|u| u as u16)
        .collect()
}

// ffmpeg consumes rawvideo at a constant input rate; each frame is written
// once per tick of its slot so wall-clock timing survives dedup and slow
// captures. 0 means the frame is skipped entirely
#[cfg(test)]
fn mp4_repeat_schedule(times: &[Duration], nominal: Duration, fps: u32) -> Vec<u64> {
    schedule_frames(times, nominal, None, fps as f64, 1, 60 * fps.max(1) as u64)
}

// recorded time with every pause cut out, so the output plays straight
// through a pause and max duration counts only what was captured
#[derive(Default)]
pub(crate) struct PauseClock {
    paused_total: Duration,
    paused_since: Option<Instant>,
}

impl PauseClock {
    pub(crate) fn update(&mut self, paused: bool, now: Instant) {
        match (paused, self.paused_since) {
            (true, None) => self.paused_since = Some(now),
            (false, Some(since)) => {
                self.paused_total += now.saturating_duration_since(since);
                self.paused_since = None;
            }
            _ => {}
        }
    }

    pub(crate) fn is_paused(&self) -> bool {
        self.paused_since.is_some()
    }

    pub(crate) fn active(&self, start: Instant, now: Instant) -> Duration {
        let pausing = self
            .paused_since
            .map_or(Duration::ZERO, |since| now.saturating_duration_since(since));
        now.saturating_duration_since(start)
            .saturating_sub(self.paused_total + pausing)
    }
}

fn frames_match(previous: Option<&RgbaImage>, current: &RgbaImage) -> bool {
    previous.is_some_and(|previous| {
        previous.dimensions() == current.dimensions() && previous.as_raw() == current.as_raw()
    })
}

#[cfg(windows)]
fn should_probe_direct_black(cooldown: &mut u32, is_black: bool) -> bool {
    if !is_black {
        *cooldown = 0;
        return false;
    }
    if *cooldown == 0 {
        return true;
    }
    *cooldown -= 1;
    false
}

#[cfg(windows)]
fn is_exact_black(image: &RgbaImage) -> bool {
    image
        .as_raw()
        .as_chunks::<4>()
        .0
        .iter()
        .all(|pixel| pixel[0] == 0 && pixel[1] == 0 && pixel[2] == 0)
}

fn gif_output_dims(width: u32, height: u32, opts: &GifOptions) -> (u32, u32) {
    let mut scale = opts.scale_percent.clamp(10, 100) as f64 / 100.0;
    if opts.max_width > 0 && width as f64 * scale > opts.max_width as f64 {
        scale = opts.max_width as f64 / width as f64;
    }
    let dim = |v: u32| ((v as f64 * scale).round() as u32).max(1);
    (dim(width), dim(height))
}

// ~10k pixels per frame is plenty for the palette network to learn from
fn sample_pixels(rgba: &[u8], samples: &mut Vec<u8>) {
    let pixels = rgba.as_chunks::<4>().0;
    let step = (pixels.len() / 10_000).max(1);
    for pixel in pixels.iter().step_by(step) {
        samples.extend_from_slice(pixel);
    }
    if samples.is_empty() {
        samples.extend_from_slice(&[0, 0, 0, 255]);
    }
}

// nearest-color lookups go through a 6-bit-per-channel cache: 262k slots,
// at most 3 levels off per channel, far below the palette's own error
struct Quantizer {
    nq: color_quant::NeuQuant,
    palette: Vec<u8>,
    cache: Vec<u16>,
}

impl Quantizer {
    fn new(samples: &[u8], colors: usize) -> Self {
        let nq = color_quant::NeuQuant::new(10, colors, samples);
        let palette = nq.color_map_rgb();
        Self {
            nq,
            palette,
            cache: vec![u16::MAX; 1 << 18],
        }
    }

    fn index(&mut self, r: u8, g: u8, b: u8) -> u8 {
        let key = ((r as usize >> 2) << 12) | ((g as usize >> 2) << 6) | (b as usize >> 2);
        if self.cache[key] == u16::MAX {
            self.cache[key] = self.nq.index_of(&[r, g, b, 255]) as u16;
        }
        self.cache[key] as u8
    }
}

// Compare in RGBA space before allocating indexes. The transparent index is
// reserved for unchanged pixels, so this is the same rectangle as cropping
// afterward. Slice comparisons let whole unchanged rows skip per-pixel work.
fn changed_bounds(
    pixels: &[[u8; 4]],
    previous: &[[u8; 4]],
    width: usize,
) -> Option<(usize, usize, usize, usize)> {
    debug_assert_eq!(pixels.len(), previous.len());
    let rows = pixels.chunks_exact(width).zip(previous.chunks_exact(width));
    let top = rows.clone().position(|(a, b)| a != b)?;
    let bottom = rows.clone().rposition(|(a, b)| a != b)? + 1;
    let (mut left, mut right) = (width, 0);
    for (row, old) in rows.skip(top).take(bottom - top) {
        if row[..left] != old[..left] {
            left = row.iter().zip(old).position(|(a, b)| a != b).unwrap();
        }
        if row[right..] != old[right..] {
            right = row.iter().zip(old).rposition(|(a, b)| a != b).unwrap() + 1;
        }
        if left == 0 && right == width {
            break;
        }
    }
    Some((left, top, right - left, bottom - top))
}

// Unchanged pixels never consume or propagate Floyd-Steinberg error. The
// empty margins can therefore be dropped before dithering; keep the two
// padding cells and the original row-major order inside the rectangle.
fn quantize_frame(
    rgba: &[u8],
    width: usize,
    quantizer: &mut Quantizer,
    dither: bool,
    keep: Option<(&[u8], u8)>,
) -> (u32, u32, u32, u32, Vec<u8>) {
    let pixels = rgba.as_chunks::<4>().0;
    let previous = keep.map(|(prev, _)| prev.as_chunks::<4>().0);
    let skip = keep.map_or(0, |(_, skip)| skip);
    let (left, top, w, h) = if let Some(prev) = previous {
        let Some(bounds) = changed_bounds(pixels, prev, width) else {
            // An unchanged frame still needs one transparent pixel for its delay.
            return (0, 0, 1, 1, vec![skip]);
        };
        bounds
    } else {
        (0, 0, width, pixels.len() / width)
    };
    let stride = w + 2;
    let mut error = vec![[0i16; 3]; if dither { stride * 2 } else { 0 }];
    let mut out = vec![skip; w * h];
    for (y, dest) in out.chunks_exact_mut(w).enumerate() {
        let start = (top + y) * width + left;
        let row = &pixels[start..start + w];
        let old = previous.map(|p| &p[start..start + w]);
        let cur = (y & 1) * stride + 1;
        let next = ((y & 1) ^ 1) * stride + 1;
        if dither {
            error[next - 1..next - 1 + stride].fill([0; 3]);
        }
        if old == Some(row) {
            continue;
        }
        for (x, (px, index)) in row.iter().zip(dest).enumerate() {
            if old.is_some_and(|prev| prev[x] == *px) {
                continue;
            }
            if !dither {
                *index = quantizer.index(px[0], px[1], px[2]);
                continue;
            }
            let e = error[cur + x];
            let c = |k: usize| (px[k] as i16 + e[k]).clamp(0, 255);
            let (r, g, b) = (c(0), c(1), c(2));
            let idx = quantizer.index(r as u8, g as u8, b as u8);
            *index = idx;
            let p = &quantizer.palette[idx as usize * 3..idx as usize * 3 + 3];
            for (k, v) in [r, g, b].into_iter().enumerate() {
                let d = v - p[k] as i16;
                error[cur + x + 1][k] += d * 7 / 16;
                error[next + x - 1][k] += d * 3 / 16;
                error[next + x][k] += d * 5 / 16;
                error[next + x + 1][k] += d / 16;
            }
        }
    }
    (left as u32, top as u32, w as u32, h as u32, out)
}

fn write_frames(
    mut encoder: Encoder<BufWriter<File>>,
    frames: Receiver<Frame<'static>>,
) -> Result<()> {
    let mut lzw = Lzw::new();
    let mut compressed = Vec::new();
    for frame in frames {
        lzw.compress(&frame.buffer, &mut compressed);
        encoder.write_lzw_pre_encoded_frame(&Frame {
            buffer: Cow::Borrowed(&compressed),
            ..frame
        })?;
    }
    // Report trailer and final write errors before the size check;
    // dropping either writer would silently ignore them.
    encoder.into_inner()?.flush()?;
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioSource {
    System,
    Mic,
}

struct AudioTrack {
    source: AudioSource,
    path: std::path::PathBuf,
    stop_tx: Sender<()>,
    thread: Mutex<Option<thread::JoinHandle<()>>>,
}

impl AudioTrack {
    fn start(source: AudioSource) -> Self {
        let path = std::env::temp_dir().join(format!(
            "capscr_audio_{}.wav",
            uuid::Uuid::new_v4().as_simple()
        ));
        let (stop_tx, stop_rx) = channel();
        let wav = path.clone();
        let thread = thread::spawn(move || {
            if let Err(e) = record_audio_source(&wav, stop_rx, source) {
                tracing::error!("{source:?} audio capture failed: {e}");
            }
        });
        Self {
            source,
            path,
            stop_tx,
            thread: Mutex::new(Some(thread)),
        }
    }

    /// stops the tap and waits until its wav header is final
    fn finish(&self) {
        let _ = self.stop_tx.send(());
        let handle = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take();
        if handle.is_some_and(|handle| handle.join().is_err()) {
            tracing::error!("{:?} audio capture thread panicked", self.source);
        }
    }

    fn has_samples(&self) -> bool {
        std::fs::metadata(&self.path).is_ok_and(|m| m.len() > 44)
    }
}

impl Drop for AudioTrack {
    fn drop(&mut self) {
        self.finish();
        let _ = std::fs::remove_file(&self.path);
    }
}

/// ffmpeg arguments that mux `tracks` under the encoded `video`. several
/// tracks are summed by amix without normalizing, so adding narration doesn't
/// halve the system audio
fn mux_args(
    video: &Path,
    tracks: &[&Path],
    pauses: &[(Duration, Option<Duration>)],
    out: &Path,
) -> Vec<String> {
    let mut args = vec!["-i".to_string(), video.to_string_lossy().into_owned()];
    for track in tracks {
        args.push("-i".into());
        args.push(track.to_string_lossy().into_owned());
    }
    let pause = audio_pause_filter(pauses);
    if tracks.len() > 1 {
        let mut graph = String::new();
        let mut labels = String::new();
        for i in 1..=tracks.len() {
            match &pause {
                Some(filter) => {
                    graph += &format!("[{i}:a]{filter}[a{i}];");
                    labels += &format!("[a{i}]");
                }
                None => labels += &format!("[{i}:a]"),
            }
        }
        graph += &format!(
            "{labels}amix=inputs={}:duration=longest:normalize=0[a]",
            tracks.len()
        );
        args.extend(["-filter_complex".into(), graph]);
        args.extend(["-map", "0:v", "-map", "[a]"].map(String::from));
    } else if let Some(filter) = pause {
        args.extend(["-af".into(), filter]);
    }
    args.extend(["-c:v", "copy", "-c:a", "aac", "-shortest", "-y"].map(String::from));
    args.push(out.to_string_lossy().into_owned());
    args
}

// the video skips paused time, so every audio track drops it too
fn audio_pause_filter(pauses: &[(Duration, Option<Duration>)]) -> Option<String> {
    if pauses.is_empty() {
        return None;
    }
    let spans: Vec<String> = pauses
        .iter()
        .map(|(from, to)| {
            let to = to.map_or(1e9, |to| to.as_secs_f64());
            format!("between(t,{:.3},{to:.3})", from.as_secs_f64())
        })
        .collect();
    Some(format!("aselect='not({})',asetpts=N/SR/TB", spans.join("+")))
}

// ffmpeg's gif muxer rounds each frame to whole centiseconds, so frames go in
// at a rate that divides 100 and every tick lands exactly
fn ffmpeg_gif_rate(fps: u32) -> u32 {
    [1, 2, 4, 5, 10, 20, 25, 50]
        .into_iter()
        .find(|&r| r >= fps)
        .unwrap_or(50)
}

#[allow(clippy::too_many_arguments)]
fn save_gif_ffmpeg(
    spool: &mut FrameSpool,
    times: &[Duration],
    nominal: Duration,
    capture_end: Option<Duration>,
    (in_width, in_height): (u32, u32),
    (out_width, out_height): (u32, u32),
    opts: &GifOptions,
    path: &Path,
) -> Result<()> {
    let rate = ffmpeg_gif_rate((1.0 / nominal.as_secs_f64()).round() as u32);
    let repeats = schedule_frames(
        times,
        nominal,
        capture_end,
        rate as f64,
        1,
        60 * rate as u64,
    );
    let dither = if opts.dither { "sierra2_4a" } else { "none" };
    let diff = if opts.diff_frames {
        "rectangle"
    } else {
        "none"
    };
    let scale = format!("scale={out_width}:{out_height}:flags=lanczos");
    let colors = opts.colors.clamp(2, 256);
    let size = format!("{in_width}x{in_height}");
    let rate_arg = rate.to_string();
    let input = [
        "-f", "rawvideo", "-pix_fmt", "rgba", "-s", &size, "-r", &rate_arg, "-i", "-",
    ];

    let mut run = |extra: &[&str]| -> Result<()> {
        let mut command = ffmpeg_command();
        // CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS: the encode runs after
        // stop and should not compete with whatever the user does next
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_4000);
        let mut child = command
            .args(input)
            .args(extra)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| anyhow!("Failed to spawn ffmpeg: {e}"))?;
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| anyhow!("ffmpeg stdin closed"))?;
        let mut written = Ok(());
        'frames: for (i, &count) in repeats.iter().enumerate() {
            if count == 0 {
                continue;
            }
            let frame = match spool.read_frame(i) {
                Ok(frame) => frame,
                Err(e) => {
                    written = Err(e);
                    break;
                }
            };
            let frame = if frame.dimensions() != (in_width, in_height) {
                Cow::Owned(image::imageops::resize(
                    frame,
                    in_width,
                    in_height,
                    image::imageops::FilterType::Triangle,
                ))
            } else {
                Cow::Borrowed(frame)
            };
            for _ in 0..count {
                if let Err(e) = std::io::Write::write_all(&mut stdin, frame.as_raw()) {
                    written = Err(e.into());
                    break 'frames;
                }
            }
        }
        drop(stdin);
        let status = child.wait()?;
        written?;
        if !status.success() {
            return Err(anyhow!("ffmpeg exited with {status}"));
        }
        Ok(())
    };

    let out = path.to_string_lossy().into_owned();
    let result = if opts.palette == GifPalette::PerFrame {
        // diff_mode keeps the previous frame's indexes outside the changed
        // rectangle, which point at the wrong colors once each frame has its own palette
        let graph = format!(
            "{scale},split[a][b];[a]palettegen=max_colors={colors}:stats_mode=single[p];[b][p]paletteuse=new=1:dither={dither}"
        );
        run(&["-filter_complex", &graph, "-y", &out])
    } else {
        // a global palette needs every frame first; two passes over the on-disk
        // spool keep ffmpeg from buffering the whole recording in memory
        let palette_path = std::env::temp_dir().join(format!(
            "capscr_palette_{}.png",
            uuid::Uuid::new_v4().as_simple()
        ));
        let palette = palette_path.to_string_lossy().into_owned();
        let pass_one = format!("{scale},palettegen=max_colors={colors}:stats_mode=diff");
        let result = run(&["-vf", &pass_one, "-y", &palette]).and_then(|()| {
            let graph =
                format!("[0:v]{scale}[x];[x][1:v]paletteuse=dither={dither}:diff_mode={diff}");
            run(&["-i", &palette, "-filter_complex", &graph, "-y", &out])
        });
        let _ = std::fs::remove_file(&palette_path);
        result
    };
    if result.is_err() {
        let _ = std::fs::remove_file(path);
    }
    result
}

impl GifRecorder {
    pub fn new(settings: RecordingSettings) -> Self {
        // On automatic stops, finalization stops the audio taps. Keep the
        // existing cadence for these recordings: a shorter track can trim the
        // video too when ffmpeg muxes with -shortest.
        let has_audio = settings.format == RecordingFormat::Mp4
            && (settings.record_audio || settings.record_mic);
        Self {
            monitor: (!has_audio).then(Arc::default),
            state: Arc::new(Mutex::new(RecordingState::Idle)),
            settings,
            sink: Arc::new(Mutex::new(None)),
            stop_reason: Arc::new(Mutex::new(None)),
            worker: None,
            region: Arc::new(Mutex::new(None)),
            paused: Arc::new(AtomicBool::new(false)),
            audio_tracks: Vec::new(),
            audio_started: None,
            audio_pauses: Mutex::new(Vec::new()),
        }
    }

    pub fn with_region(self, region: Rectangle) -> Self {
        self.set_region(region);
        self
    }

    pub fn set_region(&self, region: Rectangle) {
        if region.width > 0 && region.height > 0 {
            *self.region.lock().unwrap_or_else(|e| e.into_inner()) = Some(region);
        }
    }

    pub fn set_paused(&self, paused: bool) {
        if self.paused.swap(paused, Ordering::SeqCst) == paused {
            return;
        }
        if let Some(started) = self.audio_started {
            let at = started.elapsed();
            let mut pauses = self.audio_pauses.lock().unwrap_or_else(|e| e.into_inner());
            if paused {
                pauses.push((at, None));
            } else if let Some(last) = pauses.last_mut() {
                last.1 = Some(at);
            }
        }
        if !paused {
            if let Some(worker) = &self.worker {
                worker.thread.unpark();
            }
        }
    }

    pub(crate) fn session(&self) -> RecordingSession {
        RecordingSession(Arc::clone(&self.state))
    }

    pub(crate) fn monitor(&self) -> Option<Arc<RecordingWake>> {
        self.monitor.clone()
    }

    #[allow(dead_code)]
    pub fn state(&self) -> RecordingState {
        *self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// why the capture loop ended; None while it is still running
    pub fn stop_reason(&self) -> Option<StopReason> {
        *self.stop_reason.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn format(&self) -> RecordingFormat {
        self.settings.format
    }

    /// capture length without pauses and the encoded mp4 size, read after a save
    pub fn saved_details(&self) -> (Option<Duration>, Option<(u32, u32)>) {
        match self.sink.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            Some(FrameSink::Gif { capture_end, .. }) => (*capture_end, None),
            Some(FrameSink::Mp4 {
                streamer,
                capture_end,
            }) => (*capture_end, streamer.size()),
            None => (None, None),
        }
    }

    pub fn start(&mut self) -> Result<()> {
        {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if *state != RecordingState::Idle {
                return Ok(());
            }
            *state = RecordingState::Recording;
        }

        let new_sink = match self.settings.format {
            RecordingFormat::Gif => match FrameSpool::create() {
                Ok(spool) => FrameSink::Gif {
                    spool,
                    capture_end: None,
                },
                Err(e) => {
                    *self.state.lock().unwrap_or_else(|p| p.into_inner()) = RecordingState::Idle;
                    return Err(e);
                }
            },
            RecordingFormat::Mp4 => FrameSink::Mp4 {
                streamer: Mp4Streamer::new(
                    self.settings.fps,
                    self.settings.video_crf,
                    self.settings.video_encoder,
                ),
                capture_end: None,
            },
        };
        *self.sink.lock().unwrap_or_else(|e| e.into_inner()) = Some(new_sink);
        *self.stop_reason.lock().unwrap_or_else(|e| e.into_inner()) = None;

        let (tx, rx): (Sender<()>, Receiver<()>) = channel();

        // gifs have no audio track; only mp4 recordings pay for the audio taps
        if self.settings.format == RecordingFormat::Mp4 {
            let sources = [
                (self.settings.record_audio, AudioSource::System),
                (self.settings.record_mic, AudioSource::Mic),
            ];
            for (_, source) in sources.into_iter().filter(|(wanted, _)| *wanted) {
                self.audio_started.get_or_insert_with(Instant::now);
                self.audio_tracks.push(AudioTrack::start(source));
            }
        }

        let state = Arc::clone(&self.state);
        let monitor = self.monitor();
        let sink = Arc::clone(&self.sink);
        let stop_reason = Arc::clone(&self.stop_reason);
        let fps = self.settings.fps.max(1);
        let max_duration = self.settings.max_duration;
        let live_region = Arc::clone(&self.region);
        let paused = Arc::clone(&self.paused);
        let mut region = *live_region.lock().unwrap_or_else(|e| e.into_inner());
        let mut best_monitor = region.and_then(find_best_monitor);
        let virtual_origin = crate::capture::list_monitors()
            .ok()
            .and_then(|monitors| {
                Some((
                    monitors.iter().map(|monitor| monitor.x).min()?,
                    monitors.iter().map(|monitor| monitor.y).min()?,
                ))
            })
            .unwrap_or((0, 0));
        let show_cursor = self.settings.show_cursor;

        let worker = thread::spawn(move || {
            #[cfg(windows)]
            struct TimerGuard;
            #[cfg(windows)]
            impl Drop for TimerGuard {
                fn drop(&mut self) {
                    unsafe {
                        let _ = windows::Win32::Media::timeEndPeriod(1);
                    }
                }
            }
            #[cfg(windows)]
            let _timer_guard = unsafe {
                let _ = windows::Win32::Media::timeBeginPeriod(1);
                TimerGuard
            };

            // one persistent region source per recording: reusable GDI on
            // windows, or the compositor and x11 source chain on linux
            // failures fall back to the generic monitor capture path
            #[cfg(target_os = "linux")]
            let mut direct_source = match region {
                Some(rect) => match crate::capture::RecordingSource::new(rect, show_cursor) {
                    Ok(source) => Some(source),
                    Err(e) => {
                        tracing::warn!(
                            "direct region source unavailable ({e:#}); using generic path"
                        );
                        None
                    }
                },
                None => None,
            };

            #[cfg(windows)]
            let open_direct = |rect: Rectangle, monitor: Option<&MonitorInfo>| {
                if !region_within_monitor(rect, monitor?) {
                    return None;
                }
                match crate::capture::GdiRegionGrabber::new(
                    rect.x,
                    rect.y,
                    rect.width.min(MAX_GIF_DIMENSION),
                    rect.height.min(MAX_GIF_DIMENSION),
                ) {
                    Ok(source) => Some(source),
                    Err(error) => {
                        tracing::warn!(
                            "direct Windows region source unavailable ({error:#}); using generic path"
                        );
                        None
                    }
                }
            };
            #[cfg(windows)]
            let mut direct_source =
                region.and_then(|rect| open_direct(rect, best_monitor.as_ref()));
            #[cfg(windows)]
            let mut direct_black_probe_cooldown = 0;

            let min_frame_duration = Duration::from_millis(MIN_FRAME_INTERVAL_MS);
            let frame_duration = Duration::from_secs_f64(1.0 / fps as f64).max(min_frame_duration);
            let start_time = Instant::now();
            let mut clock = PauseClock::default();
            let mut frames_kept: usize = 0;
            let mut last_frame: Option<Arc<RgbaImage>> = None;
            let mut consecutive_dupes: u32 = 0;

            let reason = loop {
                if stop_requested(&rx) {
                    break StopReason::Requested;
                }
                #[cfg(target_os = "linux")]
                if direct_source
                    .as_ref()
                    .is_some_and(crate::capture::RecordingSource::ended)
                {
                    break StopReason::SourceLost;
                }

                clock.update(paused.load(Ordering::SeqCst), Instant::now());
                if clock.is_paused() {
                    // A portal share can end externally even while paused. Keep
                    // checking PipeWire at the old cadence until it can signal us.
                    #[cfg(target_os = "linux")]
                    if matches!(
                        &direct_source,
                        Some(crate::capture::RecordingSource::PipeWire(_))
                    ) {
                        thread::park_timeout(Duration::from_millis(20));
                        continue;
                    }
                    // unpark leaves a token if resume or stop raced this check.
                    // Always recheck the flags, including after a spurious wake.
                    thread::park();
                    continue;
                }

                if clock.active(start_time, Instant::now()) >= max_duration {
                    break StopReason::MaxDuration;
                }

                let latest = *live_region.lock().unwrap_or_else(|e| e.into_inner());
                if latest != region {
                    region = latest;
                    best_monitor = region.and_then(find_best_monitor);
                    #[cfg(windows)]
                    {
                        direct_source =
                            region.and_then(|rect| open_direct(rect, best_monitor.as_ref()));
                    }
                }

                let frame_start = Instant::now();

                let capture_result = if let Some(rect) = region {
                    // fast path: direct region grab from the persistent
                    // source; any failure falls through to the generic path
                    #[cfg(target_os = "linux")]
                    let direct = direct_source.as_mut().and_then(|source| {
                        source
                            .grab(
                                rect.x,
                                rect.y,
                                rect.width.min(MAX_GIF_DIMENSION),
                                rect.height.min(MAX_GIF_DIMENSION),
                                show_cursor,
                            )
                            .ok()
                    });

                    #[cfg(windows)]
                    let direct_result = direct_source.as_mut().map(|source| source.grab());
                    #[cfg(windows)]
                    let direct = match direct_result {
                        Some(Ok(image)) => Some(image),
                        Some(Err(error)) => {
                            tracing::warn!(
                                "direct Windows region source failed ({error:#}); using generic path"
                            );
                            direct_source = None;
                            None
                        }
                        None => None,
                    };

                    #[cfg(not(any(windows, target_os = "linux")))]
                    let direct: Option<RgbaImage> = None;

                    let capture_fallback = || -> Result<RgbaImage> {
                        let width = rect.width.min(MAX_GIF_DIMENSION);
                        let height = rect.height.min(MAX_GIF_DIMENSION);
                        if width == 0 || height == 0 {
                            return Err(anyhow!("Invalid region"));
                        }

                        if let Some(monitor) = best_monitor
                            .as_ref()
                            .filter(|monitor| region_within_monitor(rect, monitor))
                        {
                            if let Ok(image) = crate::capture::capture_one_monitor(monitor) {
                                let local_x = (rect.x - monitor.x) as u32;
                                let local_y = (rect.y - monitor.y) as u32;
                                let fits = local_x
                                    .checked_add(width)
                                    .is_some_and(|right| right <= image.width())
                                    && local_y
                                        .checked_add(height)
                                        .is_some_and(|bottom| bottom <= image.height());
                                if fits {
                                    return Ok(crate::capture::crop_rgba(
                                        &image, local_x, local_y, width, height,
                                    ));
                                }
                            }
                        }

                        let full = ScreenCapture::all_monitors()?;
                        let x = rect.x.saturating_sub(virtual_origin.0).max(0) as u32;
                        let y = rect.y.saturating_sub(virtual_origin.1).max(0) as u32;
                        let fits = x
                            .checked_add(width)
                            .is_some_and(|right| right <= full.width())
                            && y.checked_add(height)
                                .is_some_and(|bottom| bottom <= full.height());
                        if !fits {
                            return Err(anyhow!("Region extends beyond the captured desktop"));
                        }
                        Ok(crate::capture::crop_rgba(&full, x, y, width, height))
                    };

                    if let Some(img) = direct {
                        #[cfg(windows)]
                        {
                            let probe_black = should_probe_direct_black(
                                &mut direct_black_probe_cooldown,
                                crate::capture::is_black_frame(&img) && is_exact_black(&img),
                            );
                            if probe_black {
                                match capture_fallback() {
                                    Ok(fallback) if !is_exact_black(&fallback) => {
                                        tracing::warn!(
                                            "direct Windows region source returned black; using monitor fallback"
                                        );
                                        direct_source = None;
                                        Ok(fallback)
                                    }
                                    Ok(_) => {
                                        direct_black_probe_cooldown = DIRECT_BLACK_RECHECK_FRAMES;
                                        Ok(img)
                                    }
                                    Err(_) => {
                                        direct_black_probe_cooldown = DIRECT_BLACK_RECHECK_FRAMES;
                                        Ok(img)
                                    }
                                }
                            } else {
                                Ok(img)
                            }
                        }
                        #[cfg(not(windows))]
                        Ok(img)
                    } else {
                        capture_fallback()
                    }
                } else {
                    ScreenCapture::all_monitors().map(|img| {
                        if img.width() > MAX_GIF_DIMENSION || img.height() > MAX_GIF_DIMENSION {
                            let scale_w = MAX_GIF_DIMENSION as f32 / img.width() as f32;
                            let scale_h = MAX_GIF_DIMENSION as f32 / img.height() as f32;
                            let scale = scale_w.min(scale_h);
                            let new_w = ((img.width() as f32) * scale) as u32;
                            let new_h = ((img.height() as f32) * scale) as u32;
                            image::imageops::resize(
                                &img,
                                new_w.max(1),
                                new_h.max(1),
                                image::imageops::FilterType::Triangle,
                            )
                        } else {
                            img
                        }
                    })
                };

                tracing::debug!(
                    "recording frame capture took {}ms (ok={})",
                    frame_start.elapsed().as_millis(),
                    capture_result.is_ok(),
                );

                if let Ok(mut image) = capture_result {
                    if image.width() <= MAX_GIF_DIMENSION && image.height() <= MAX_GIF_DIMENSION {
                        // grab the cursor once so the same snapshot drives both the
                        // frame comparison and the composite below
                        let cursor_shot = if show_cursor && region.is_some() {
                            crate::capture::capture_cursor_shot()
                        } else {
                            None
                        };

                        if let (Some(shot), Some(rect)) = (&cursor_shot, region) {
                            crate::capture::composite_cursor_shot(
                                &mut image,
                                shot,
                                (rect.x, rect.y),
                            );
                        }

                        let unchanged = frames_match(last_frame.as_deref(), &image);
                        if unchanged {
                            consecutive_dupes += 1;
                            if consecutive_dupes < 30 {
                                if let Some(FrameSink::Mp4 { streamer, .. }) =
                                    sink.lock().unwrap_or_else(|e| e.into_inner()).as_mut()
                                {
                                    let at = clock.active(start_time, frame_start);
                                    if let Err(e) = streamer.hold(at) {
                                        tracing::error!("mp4 stream write failed: {e}");
                                        break StopReason::EncoderFailed;
                                    }
                                }
                                let elapsed = frame_start.elapsed();
                                if elapsed < frame_duration {
                                    thread::sleep(frame_duration - elapsed);
                                }
                                continue;
                            }
                        }
                        consecutive_dupes = 0;

                        if frames_kept >= MAX_FRAMES {
                            break StopReason::FrameCap;
                        }

                        let at = clock.active(start_time, frame_start);
                        let image = Arc::new(image);
                        let mut sink_guard = sink.lock().unwrap_or_else(|e| e.into_inner());
                        match sink_guard.as_mut() {
                            Some(FrameSink::Gif { spool, .. }) => {
                                // Every 30th duplicate still carries timing.
                                let result = match &last_frame {
                                    Some(_) if unchanged => spool.repeat_last(at),
                                    Some(last) => spool.push_after(last, &image, at),
                                    None => spool.push(&image, at),
                                };
                                match result {
                                    Ok(true) => frames_kept += 1,
                                    Ok(false) => break StopReason::DiskFull,
                                    Err(e) => {
                                        tracing::error!("frame spool write failed: {e}");
                                        break StopReason::EncoderFailed;
                                    }
                                }
                            }
                            Some(FrameSink::Mp4 { streamer, .. }) => {
                                if let Err(e) = streamer.push(Arc::clone(&image), at) {
                                    tracing::error!("mp4 stream write failed: {e}");
                                    break StopReason::EncoderFailed;
                                }
                                frames_kept += 1;
                            }
                            // reset() cleared the sink under us — just end
                            None => break StopReason::Requested,
                        }
                        last_frame = Some(image);
                    }
                }

                let elapsed = frame_start.elapsed();
                if elapsed < frame_duration {
                    thread::sleep(frame_duration - elapsed);
                }
            };

            let capture_stopped_at = clock.active(start_time, Instant::now());
            let mut sink_guard = sink.lock().unwrap_or_else(|e| e.into_inner());
            match sink_guard.as_mut() {
                Some(FrameSink::Gif { capture_end, .. })
                | Some(FrameSink::Mp4 { capture_end, .. }) => {
                    *capture_end = Some(capture_stopped_at);
                }
                None => {}
            }
            drop(sink_guard);

            *stop_reason.lock().unwrap_or_else(|e| e.into_inner()) = Some(reason);
            if let Ok(mut state_lock) = state.lock() {
                *state_lock = RecordingState::Processing;
            }
            if let Some(wake) = monitor {
                wake.notify();
            }
        });
        self.worker = Some(CaptureWorker {
            stop: tx,
            thread: worker.thread().clone(),
        });

        Ok(())
    }

    pub fn stop(&mut self) {
        drop(self.worker.take());
        for track in &self.audio_tracks {
            let _ = track.stop_tx.send(());
        }
    }

    fn finish_audio(&self) {
        for track in &self.audio_tracks {
            track.finish();
        }
    }

    #[allow(dead_code)]
    pub fn frame_count(&self) -> usize {
        match self.sink.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            Some(FrameSink::Gif { spool, .. }) => spool.len(),
            Some(FrameSink::Mp4 { streamer, .. }) => streamer.frames_pushed() as usize,
            None => 0,
        }
    }

    pub fn save<P: AsRef<Path>>(&self, path: P) -> Result<()> {
        let path = path.as_ref();

        let path_str = path.to_string_lossy();
        if path_str.contains("..") {
            return Err(anyhow!("Path contains directory traversal"));
        }
        #[cfg(windows)]
        if path_str.starts_with("\\\\") {
            return Err(anyhow!("Network paths not allowed"));
        }

        let mut sink_guard = self.sink.lock().unwrap_or_else(|e| e.into_inner());
        let (spool, capture_end) = match sink_guard.as_mut() {
            Some(FrameSink::Gif { spool, capture_end }) => (spool, *capture_end),
            _ => return Err(anyhow!("No frames captured")),
        };

        if spool.is_empty() {
            return Err(anyhow!("No frames captured"));
        }
        #[cfg(windows)]
        let _priority = BelowNormalPriority::enter();

        let orig_width = spool.metas()[0].width;
        let orig_height = spool.metas()[0].height;

        if orig_width > MAX_GIF_DIMENSION || orig_height > MAX_GIF_DIMENSION {
            return Err(anyhow!("Image dimensions exceed GIF safety limit"));
        }
        if orig_width > u16::MAX as u32 || orig_height > u16::MAX as u32 {
            return Err(anyhow!("Image dimensions too large for GIF format"));
        }
        if orig_width == 0 || orig_height == 0 {
            return Err(anyhow!("Image has zero dimension"));
        }

        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }

        let fps = self.settings.fps.clamp(1, 60);
        let nominal = Duration::from_secs_f64(1.0 / fps as f64);
        let times: Vec<Duration> = spool.metas().iter().map(|m| m.at).collect();
        let opts = &self.settings.gif;
        let (out_width, out_height) = gif_output_dims(orig_width, orig_height, opts);

        if opts.engine == GifEngine::Ffmpeg {
            if !is_ffmpeg_available() {
                tracing::warn!("ffmpeg gif engine selected but ffmpeg is missing; using built-in");
            } else {
                match save_gif_ffmpeg(
                    spool,
                    &times,
                    nominal,
                    capture_end,
                    (orig_width, orig_height),
                    (out_width, out_height),
                    opts,
                    path,
                ) {
                    Ok(()) => return self.finish_gif(path),
                    Err(e) => tracing::warn!("ffmpeg gif encode failed ({e:#}); using built-in"),
                }
            }
        }

        let delays = gif_delay_schedule(&times, nominal, capture_end);
        let filter = if self.settings.quality >= 80 {
            image::imageops::FilterType::Lanczos3
        } else if self.settings.quality >= 50 {
            image::imageops::FilterType::Triangle
        } else {
            image::imageops::FilterType::Nearest
        };

        // diff mode reserves the last palette slot for "keep what's on screen"
        let colors = (opts.colors.clamp(2, 256) as usize - opts.diff_frames as usize).max(2);
        let skip = colors as u8;
        let with_skip = |mut palette: Vec<u8>| {
            if opts.diff_frames {
                palette.extend_from_slice(&[0, 0, 0]);
            }
            palette
        };

        let mut global = None;
        if opts.palette == GifPalette::Global {
            let num_frames = spool.len();
            let mut samples = Vec::new();
            // Duplicate samples keep their weight in the palette.
            for i in (0..num_frames).step_by((num_frames / 15).max(1)) {
                sample_pixels(spool.read_frame(i)?.as_raw(), &mut samples);
            }
            global = Some(Quantizer::new(&samples, colors));
        }
        let global_palette = global
            .as_ref()
            .map(|q| with_skip(q.palette.clone()))
            .unwrap_or_default();

        // compressing runs beside quantizing, which takes about twice as long
        thread::scope(|scope| -> Result<()> {
            let file = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(path)?;
            // The GIF encoder emits each 255-byte block and its length
            // separately. Coalesce them before hitting the file.
            let mut encoder = Encoder::new(
                BufWriter::new(file),
                out_width as u16,
                out_height as u16,
                &global_palette,
            )?;
            encoder.set_repeat(Repeat::Infinite)?;
            let (frames, queue) = sync_channel(0);
            let writer = scope.spawn(move || {
                #[cfg(windows)]
                let _priority = BelowNormalPriority::enter();
                write_frames(encoder, queue)
            });

            let mut previous: Option<RgbaImage> = None;
            let mut previous_idx = 0;
            for (frame_idx, &delay) in delays.iter().enumerate() {
                // 0-delay frames were folded into a neighbour by the schedule;
                // skipping them here also skips their quantize cost
                if delay == 0 {
                    continue;
                }
                // A timing-only repeat of the last *emitted* payload
                // quantizes to a single transparent pixel. A dropped slot
                // must not advance this reference; local palettes still
                // need their normal training and output.
                if global.is_some()
                    && previous.is_some()
                    && spool.shares_payload(previous_idx, frame_idx)
                {
                    let repeat = Frame {
                        width: 1,
                        height: 1,
                        delay,
                        dispose: gif::DisposalMethod::Keep,
                        transparent: Some(skip),
                        buffer: Cow::Owned(vec![skip]),
                        ..Default::default()
                    };
                    if frames.send(repeat).is_err() {
                        break;
                    }
                    continue;
                }
                previous_idx = frame_idx;
                let frame = spool.read_frame(frame_idx)?;
                let frame = if frame.dimensions() != (out_width, out_height) {
                    Cow::Owned(image::imageops::resize(frame, out_width, out_height, filter))
                } else {
                    Cow::Borrowed(frame)
                };

                let mut local = None;
                let quantizer = match global.as_mut() {
                    Some(q) => q,
                    None => {
                        let mut samples = Vec::new();
                        sample_pixels(frame.as_raw(), &mut samples);
                        local.insert(Quantizer::new(&samples, colors))
                    }
                };
                let keep = previous.as_ref().map(|p| (p.as_raw().as_slice(), skip));
                let (left, top, width, height, buffer) = quantize_frame(
                    frame.as_raw(),
                    out_width as usize,
                    quantizer,
                    opts.dither,
                    keep,
                );

                let indexed = Frame {
                    width: width as u16,
                    height: height as u16,
                    left: left as u16,
                    top: top as u16,
                    delay,
                    dispose: gif::DisposalMethod::Keep,
                    transparent: opts.diff_frames.then_some(skip),
                    palette: local.map(|q| with_skip(q.palette)),
                    buffer: Cow::Owned(buffer),
                    ..Default::default()
                };
                // the writer only hangs up early on an error, which it returns below
                if frames.send(indexed).is_err() {
                    break;
                }
                if opts.diff_frames {
                    match (frame, &mut previous) {
                        // only the rows quantize_frame found changed differ
                        (Cow::Borrowed(frame), Some(previous)) => {
                            let stride = out_width as usize * 4;
                            let rows = top as usize * stride..(top + height) as usize * stride;
                            previous.as_mut()[rows.clone()].copy_from_slice(&frame.as_raw()[rows]);
                        }
                        (frame, previous) => *previous = Some(frame.into_owned()),
                    }
                }
            }
            drop(frames);
            writer
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
        })?;

        self.finish_gif(path)
    }

    fn finish_gif(&self, path: &Path) -> Result<()> {
        if let Ok(metadata) = std::fs::metadata(path) {
            if metadata.len() > MAX_GIF_FILE_SIZE {
                let _ = std::fs::remove_file(path);
                return Err(anyhow!("Generated GIF exceeds maximum file size"));
            }
        }

        for track in &self.audio_tracks {
            let _ = std::fs::remove_file(&track.path);
        }

        Ok(())
    }

    /// saves the recording and returns the requested audio sources that
    /// didn't make it into the file (nothing usable was captured, or the mux
    /// failed), so the caller can say what's missing
    pub fn save_mp4<P: AsRef<Path>>(&self, path: P) -> Result<Vec<AudioSource>> {
        let path = path.as_ref();

        let path_str = path.to_string_lossy();
        if path_str.contains("..") {
            return Err(anyhow!("Path contains directory traversal"));
        }
        #[cfg(windows)]
        if path_str.starts_with("\\\\") {
            return Err(anyhow!("Network paths not allowed"));
        }

        // frames were encoded live during capture; all that's left is closing
        // the stream and muxing in the audio track (or moving the file)
        let temp_video = {
            let mut sink_guard = self.sink.lock().unwrap_or_else(|e| e.into_inner());
            match sink_guard.as_mut() {
                Some(FrameSink::Mp4 {
                    streamer,
                    capture_end,
                }) => {
                    if streamer.frames_pushed() == 0 {
                        return Err(anyhow!("No frames captured"));
                    }
                    streamer.finish(*capture_end)?
                }
                _ => return Err(anyhow!("No frames captured")),
            }
        };

        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }

        self.finish_audio();
        let usable: Vec<&AudioTrack> = self
            .audio_tracks
            .iter()
            .filter(|t| t.has_samples())
            .collect();
        // the full mix first, then each track alone, so a broken wav costs only
        // its own track and never the video
        let mut attempts = vec![usable.clone()];
        if usable.len() > 1 {
            attempts.extend(usable.iter().map(|track| vec![*track]));
        }
        let pauses = self
            .audio_pauses
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let muxed = attempts
            .into_iter()
            .filter(|tracks| !tracks.is_empty())
            .find(|tracks| {
                let wavs: Vec<&Path> = tracks.iter().map(|t| t.path.as_path()).collect();
                let ok = ffmpeg_command()
                    .args(mux_args(&temp_video, &wavs, &pauses, path))
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status()
                    .is_ok_and(|s| s.success());
                if !ok {
                    let sources: Vec<AudioSource> = tracks.iter().map(|t| t.source).collect();
                    tracing::warn!("audio mux failed for {sources:?}");
                }
                ok
            });
        for track in &self.audio_tracks {
            let _ = std::fs::remove_file(&track.path);
        }
        let kept: Vec<AudioSource> = muxed
            .as_deref()
            .unwrap_or_default()
            .iter()
            .map(|t| t.source)
            .collect();
        let lost = self
            .audio_tracks
            .iter()
            .map(|t| t.source)
            .filter(|source| !kept.contains(source))
            .collect();
        if muxed.is_some() {
            let _ = std::fs::remove_file(&temp_video);
            return Ok(lost);
        }

        if std::fs::rename(&temp_video, path).is_err() {
            // temp dir and output dir may sit on different volumes
            std::fs::copy(&temp_video, path)
                .map_err(|e| anyhow!("Failed to move recording into place: {}", e))?;
            let _ = std::fs::remove_file(&temp_video);
        }

        Ok(lost)
    }
}

impl Drop for GifRecorder {
    fn drop(&mut self) {
        // the capture thread is only signalled since a grab can take a frame
        // interval; each audio track joins its writer and removes its wav when
        // dropped, which covers save_mp4's early error returns too
        self.stop();
        // Quit can take and save the recorder itself, even when the last
        // frame did not drain before its deadline.
        if let Some(wake) = &self.monitor {
            wake.notify();
        }
    }
}

/// a dropped sender counts as a stop so an abandoned recorder ends its threads
fn stop_requested(rx: &Receiver<()>) -> bool {
    !matches!(rx.try_recv(), Err(TryRecvError::Empty))
}

pub fn find_ffmpeg() -> std::path::PathBuf {
    // on linux a distro-installed ffmpeg on PATH wins over any copy capscr
    // downloaded, so a later `apt/dnf install ffmpeg` takes over and stays
    // security-updated. on windows there is no system ffmpeg, so the bundled
    // and downloaded copies come first.
    #[cfg(target_os = "linux")]
    if system_ffmpeg_runnable() {
        return std::path::PathBuf::from("ffmpeg");
    }

    if let Ok(exe_path) = std::env::current_exe() {
        if let Some(parent) = exe_path.parent() {
            let local_ffmpeg = parent.join("ffmpeg.exe");
            if local_ffmpeg.exists() {
                return local_ffmpeg;
            }
            let local_ffmpeg_no_ext = parent.join("ffmpeg");
            if local_ffmpeg_no_ext.exists() {
                return local_ffmpeg_no_ext;
            }
        }
    }

    if let Some(proj_dirs) = crate::config::project_dirs() {
        let app_data_ffmpeg = proj_dirs.data_dir().join("ffmpeg.exe");
        if app_data_ffmpeg.exists() {
            return app_data_ffmpeg;
        }
        let app_data_ffmpeg_no_ext = proj_dirs.data_dir().join("ffmpeg");
        if app_data_ffmpeg_no_ext.exists() {
            return app_data_ffmpeg_no_ext;
        }
    }

    std::path::PathBuf::from("ffmpeg")
}

// probe the literal `ffmpeg` on PATH directly (not through ffmpeg_command,
// which would recurse into find_ffmpeg). the result is cached: find_ffmpeg
// runs several times per recording (availability check, encoder, audio, mux)
// and a spawn-per-call would add avoidable latency to recording start.
// caching false is safe — a later `apt install ffmpeg` is picked up on the
// next process, and the data_dir download path still resolves within a run.
#[cfg(target_os = "linux")]
fn system_ffmpeg_runnable() -> bool {
    use std::sync::OnceLock;
    static PRESENT: OnceLock<bool> = OnceLock::new();
    *PRESENT.get_or_init(|| {
        std::process::Command::new("ffmpeg")
            .arg("-version")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .and_then(|mut child| child.wait())
            .map(|status| status.success())
            .unwrap_or(false)
    })
}

pub fn is_ffmpeg_available() -> bool {
    let path = find_ffmpeg();
    if path != std::path::Path::new("ffmpeg") {
        return path.exists();
    }
    // check if system ffmpeg is runnable
    ffmpeg_command()
        .arg("-version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|mut child| child.wait().is_ok())
        .unwrap_or(false)
}

#[cfg(windows)]
fn write_wav_header(
    writer: &mut std::fs::File,
    data_size: u32,
    sample_rate: u32,
    channels: u16,
    bits_per_sample: u16,
) -> std::io::Result<()> {
    use std::io::Write;
    writer.write_all(b"RIFF")?;
    writer.write_all(&(data_size + 36).to_le_bytes())?;
    writer.write_all(b"WAVE")?;
    writer.write_all(b"fmt ")?;
    writer.write_all(&16u32.to_le_bytes())?;
    let audio_format: u16 = if bits_per_sample == 32 { 3 } else { 1 };
    writer.write_all(&audio_format.to_le_bytes())?;
    writer.write_all(&channels.to_le_bytes())?;
    writer.write_all(&sample_rate.to_le_bytes())?;
    let block_align = channels * (bits_per_sample / 8);
    let byte_rate = sample_rate * block_align as u32;
    writer.write_all(&byte_rate.to_le_bytes())?;
    writer.write_all(&block_align.to_le_bytes())?;
    writer.write_all(&bits_per_sample.to_le_bytes())?;
    writer.write_all(b"data")?;
    writer.write_all(&data_size.to_le_bytes())?;
    Ok(())
}

#[cfg(windows)]
fn record_audio_source(wav_path: &Path, stop_rx: Receiver<()>, source: AudioSource) -> Result<()> {
    use std::io::{Seek, Write};

    let _ = wasapi::initialize_mta();

    // opening a render device for capture is wasapi's loopback tap
    let device_direction = match source {
        AudioSource::System => wasapi::Direction::Render,
        AudioSource::Mic => wasapi::Direction::Capture,
    };
    let device = wasapi::get_default_device(&device_direction)
        .map_err(|e| anyhow!("failed to get default {device_direction:?} device: {e:?}"))?;

    let mut client = device
        .get_iaudioclient()
        .map_err(|e| anyhow!("failed to get audio client: {e:?}"))?;

    let format = client
        .get_mixformat()
        .map_err(|e| anyhow!("failed to get mix format: {e:?}"))?;

    let sample_rate = format.get_samplespersec();
    let channels = format.get_nchannels() as u16;
    let bits_per_sample = format.get_bitspersample() as u16;
    let block_align = format.get_blockalign() as usize;

    // 200ms of device buffer: the polling thread shares a core with capture
    // and encoding, and a 10ms buffer overruns whenever it gets descheduled
    let mode = wasapi::StreamMode::PollingShared {
        autoconvert: true,
        buffer_duration_hns: 2_000_000,
    };
    client
        .initialize_client(&format, &wasapi::Direction::Capture, &mode)
        .map_err(|e| anyhow!("failed to initialize audio client: {e:?}"))?;

    let capture_client = client
        .get_audiocaptureclient()
        .map_err(|e| anyhow!("failed to get audio capture client: {e:?}"))?;

    let mut temp_file = std::fs::File::create(wav_path)?;
    temp_file.write_all(&[0u8; 44])?;

    let mut bytes_written: u32 = 0;

    client
        .start_stream()
        .map_err(|e| anyhow!("failed to start audio stream: {e:?}"))?;

    let started = std::time::Instant::now();
    // half a wall-clock second of slack before padding first kicks in: real
    // packets lag the clock by device latency, and padding must never race a
    // stream that is merely delayed. once a silent stretch is confirmed the
    // pad tracks the clock every poll so resumed audio lands on time
    let pad_threshold_frames = sample_rate as u64 / 2;
    let mut padding_active = false;

    while !stop_requested(&stop_rx) {
        std::thread::sleep(std::time::Duration::from_millis(10));

        while let Ok(Some(packet_size)) = capture_client.get_next_packet_size() {
            if packet_size == 0 {
                break;
            }
            let mut chunk = vec![0u8; packet_size as usize * block_align];
            if let Ok((frames, _info)) = capture_client.read_from_device(&mut chunk) {
                if frames > 0 {
                    let size = frames as usize * block_align;
                    temp_file.write_all(&chunk[..size])?;
                    bytes_written = bytes_written.saturating_add(size as u32);
                    padding_active = false;
                }
            } else {
                break;
            }
        }

        // wasapi loopback stops delivering packets while the system is silent;
        // without zero-fill the gaps collapse, the wav runs short, the
        // -shortest mux truncates the video, and audio after the gap plays
        // early. zeros keep the track wall-clock aligned
        let expected_frames = (started.elapsed().as_secs_f64() * sample_rate as f64) as u64;
        let written_frames = bytes_written as u64 / block_align as u64;
        let gap = expected_frames.saturating_sub(written_frames);
        if gap > 0 && (padding_active || gap > pad_threshold_frames) {
            padding_active = true;
            let silence = vec![0u8; gap as usize * block_align];
            temp_file.write_all(&silence)?;
            bytes_written = bytes_written.saturating_add(silence.len() as u32);
        }
    }

    let _ = client.stop_stream();

    temp_file.seek(std::io::SeekFrom::Start(0))?;
    write_wav_header(
        &mut temp_file,
        bytes_written,
        sample_rate,
        channels,
        bits_per_sample,
    )?;

    Ok(())
}

// linux: pulseaudio (or pipewire-pulse) exposes the default output's monitor
// as @DEFAULT_MONITOR@ and the default input as @DEFAULT_SOURCE@; both deliver
// continuous samples, silence included, so the wall-clock alignment the
// wasapi path zero-fills for comes free. an ffmpeg child records each to a wav
#[cfg(target_os = "linux")]
fn record_audio_source(wav_path: &Path, stop_rx: Receiver<()>, source: AudioSource) -> Result<()> {
    use std::io::Write;

    let input = match source {
        AudioSource::System => "@DEFAULT_MONITOR@",
        AudioSource::Mic => "@DEFAULT_SOURCE@",
    };
    let mut child = ffmpeg_command()
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "pulse",
            "-i",
            input,
            "-ac",
            "2",
            "-ar",
            "48000",
            "-c:a",
            "pcm_s16le",
            "-y",
        ])
        .arg(wav_path)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| anyhow!("audio ffmpeg spawn failed: {e}"))?;

    // block until the recording stops (signal or sender drop), then ask
    // ffmpeg to finish cleanly so the wav header gets finalized
    let _ = stop_rx.recv();
    if let Some(stdin) = child.stdin.as_mut() {
        let _ = stdin.write_all(b"q");
        let _ = stdin.flush();
    }
    // bounded wait so a wedged ffmpeg can't outlive the recording
    for _ in 0..40 {
        if let Ok(Some(_)) = child.try_wait() {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    let _ = child.wait();
    Ok(())
}

#[cfg(not(any(windows, target_os = "linux")))]
fn record_audio_source(
    _wav_path: &Path,
    _stop_rx: Receiver<()>,
    _source: AudioSource,
) -> Result<()> {
    Err(anyhow!("audio capture is not supported on this platform"))
}

impl Default for GifRecorder {
    fn default() -> Self {
        Self::new(RecordingSettings::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stop_is_requested_by_a_signal_or_a_dropped_sender() {
        let (tx, rx) = channel();
        assert!(!stop_requested(&rx));
        tx.send(()).unwrap();
        assert!(stop_requested(&rx));
        drop(tx);
        assert!(stop_requested(&rx));
    }

    #[test]
    #[cfg(windows)]
    fn test_write_wav_header_structure() {
        let mut buffer = tempfile::tempfile().unwrap();
        let res = write_wav_header(&mut buffer, 1000, 44100, 2, 16);
        assert!(res.is_ok());

        use std::io::{Read, Seek};
        buffer.seek(std::io::SeekFrom::Start(0)).unwrap();
        let mut header = [0u8; 44];
        buffer.read_exact(&mut header).unwrap();

        assert_eq!(&header[0..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(header[4..8].try_into().unwrap()), 1036);
        assert_eq!(&header[8..12], b"WAVE");
        assert_eq!(&header[12..16], b"fmt ");
        assert_eq!(u32::from_le_bytes(header[16..20].try_into().unwrap()), 16);
        assert_eq!(u16::from_le_bytes(header[20..22].try_into().unwrap()), 1);
        assert_eq!(u16::from_le_bytes(header[22..24].try_into().unwrap()), 2);
        assert_eq!(
            u32::from_le_bytes(header[24..28].try_into().unwrap()),
            44100
        );
        assert_eq!(
            u32::from_le_bytes(header[28..32].try_into().unwrap()),
            176400
        );
        assert_eq!(u16::from_le_bytes(header[32..34].try_into().unwrap()), 4);
        assert_eq!(u16::from_le_bytes(header[34..36].try_into().unwrap()), 16);
        assert_eq!(&header[36..40], b"data");
        assert_eq!(u32::from_le_bytes(header[40..44].try_into().unwrap()), 1000);
    }

    #[test]
    fn format_reports_configured_sink() {
        // exit_app and finalize branch save() vs save_mp4() on this; if it ever
        // stops reflecting the configured format, mp4 recordings get lost on quit
        let gif = GifRecorder::new(RecordingSettings::default());
        assert_eq!(gif.format(), RecordingFormat::Gif);
        let mp4 = GifRecorder::new(RecordingSettings {
            format: RecordingFormat::Mp4,
            ..Default::default()
        });
        assert_eq!(mp4.format(), RecordingFormat::Mp4);
    }

    fn times_at_interval(count: usize, interval_ms: f64) -> Vec<Duration> {
        (0..count)
            .map(|i| Duration::from_secs_f64(i as f64 * interval_ms / 1000.0))
            .collect()
    }

    #[test]
    fn frame_comparison_detects_a_localized_change() {
        let base = RgbaImage::from_pixel(320, 180, image::Rgba([20, 30, 40, 255]));
        let mut changed = base.clone();
        for y in 2..10 {
            for x in 2..10 {
                changed.put_pixel(x, y, image::Rgba([220, 40, 30, 255]));
            }
        }

        assert!(frames_match(Some(&base), &base));
        assert!(!frames_match(Some(&base), &changed));
    }

    #[test]
    #[cfg(windows)]
    fn black_source_confirmation_expires_after_nonblack_frame() {
        let mut cooldown = 0;

        assert!(should_probe_direct_black(&mut cooldown, true));
        cooldown = DIRECT_BLACK_RECHECK_FRAMES;
        assert!(!should_probe_direct_black(&mut cooldown, true));
        assert!(!should_probe_direct_black(&mut cooldown, false));
        assert_eq!(cooldown, 0);
        assert!(should_probe_direct_black(&mut cooldown, true));
    }

    #[test]
    #[cfg(windows)]
    fn exact_black_check_detects_sparse_content() {
        let mut image = RgbaImage::from_pixel(8, 8, image::Rgba([0, 0, 0, 255]));
        image.put_pixel(3, 1, image::Rgba([0, 0, 1, 255]));

        assert!(crate::capture::is_black_frame(&image));
        assert!(!is_exact_black(&image));
    }

    #[test]
    fn monitor_containment_rejects_spanning_region() {
        let monitor = MonitorInfo {
            id: 1,
            name: "left".to_string(),
            x: -1080,
            y: 0,
            width: 1080,
            height: 1920,
            is_primary: false,
        };

        assert!(region_within_monitor(
            Rectangle {
                x: -1000,
                y: 100,
                width: 800,
                height: 600,
            },
            &monitor,
        ));
        assert!(!region_within_monitor(
            Rectangle {
                x: -100,
                y: 100,
                width: 200,
                height: 600,
            },
            &monitor,
        ));
    }

    #[test]
    #[ignore = "performance probe"]
    fn full_frame_comparison_fits_a_fifteen_fps_tick() {
        let previous = RgbaImage::from_pixel(4096, 4096, image::Rgba([20, 30, 40, 255]));
        let current = previous.clone();
        let started = Instant::now();
        for _ in 0..10 {
            assert!(frames_match(
                Some(std::hint::black_box(&previous)),
                std::hint::black_box(&current),
            ));
        }
        let per_frame = started.elapsed() / 10;
        eprintln!("4096x4096 full-frame comparison: {per_frame:?}/frame");
        assert!(per_frame < Duration::from_millis(66));
    }

    #[test]
    fn gif_schedule_uses_real_gaps() {
        let times = vec![
            Duration::from_millis(0),
            Duration::from_millis(100),
            Duration::from_millis(600),
        ];
        let nominal = Duration::from_millis(66);
        let delays = gif_delay_schedule(&times, nominal, None);
        assert_eq!(delays, vec![10, 50, 7]);
    }

    #[test]
    fn gif_schedule_total_matches_wall_clock_at_15fps() {
        // 15fps captures are 66.7ms apart; per-frame truncation used to emit
        // 6cs each (10% fast). the cumulative schedule must land on ~667cs
        let times = times_at_interval(100, 1000.0 / 15.0);
        let delays = gif_delay_schedule(&times, Duration::from_secs_f64(1.0 / 15.0), None);
        let total: u64 = delays.iter().map(|&d| d as u64).sum();
        assert!((666..=668).contains(&total), "total {total}cs, want ~667");
        assert!(delays.iter().all(|&d| d == 0 || d >= 2));
    }

    #[test]
    fn gif_schedule_drops_frames_below_player_floor() {
        // 60fps capture: 16.7ms/frame is under the 2cs player floor, so some
        // frames must be dropped rather than padding the gif 20% slower
        let times = times_at_interval(120, 1000.0 / 60.0);
        let delays = gif_delay_schedule(&times, Duration::from_secs_f64(1.0 / 60.0), None);
        let total: u64 = delays.iter().map(|&d| d as u64).sum();
        assert!((199..=201).contains(&total), "total {total}cs, want ~200");
        assert!(delays.contains(&0), "expected dropped frames");
        assert!(delays.iter().all(|&d| d == 0 || d >= 2));
    }

    #[test]
    fn gif_schedule_caps_single_hold() {
        let times = vec![Duration::from_millis(0), Duration::from_secs(120)];
        let delays = gif_delay_schedule(&times, Duration::from_millis(66), None);
        assert_eq!(delays[0], 6000);
    }

    #[test]
    fn gif_schedule_keeps_at_least_one_frame() {
        let times = vec![Duration::from_millis(0), Duration::from_millis(5)];
        let delays = gif_delay_schedule(&times, Duration::from_millis(5), None);
        assert_eq!(delays.iter().filter(|&&d| d > 0).count(), 1);
        assert!(delays.iter().all(|&d| d == 0 || d >= 2));
    }

    #[test]
    fn mp4_schedule_preserves_wall_clock() {
        // 100ms captures at a 15fps output used to round to 2 ticks each
        // (33% slow); cumulative mapping alternates 1 and 2 for 1.5 average
        let times = times_at_interval(100, 100.0);
        let repeats = mp4_repeat_schedule(&times, Duration::from_millis(100), 15);
        let total: u64 = repeats.iter().sum();
        assert!(
            (149..=151).contains(&total),
            "total {total} ticks, want ~150"
        );
    }

    #[test]
    fn mp4_schedule_holds_through_gaps() {
        // a 10s static span keeps its duration through dedup
        let times = vec![Duration::from_millis(0), Duration::from_secs(10)];
        let repeats = mp4_repeat_schedule(&times, Duration::from_secs_f64(1.0 / 15.0), 15);
        assert_eq!(repeats[0], 150);
    }

    #[test]
    fn mp4_schedule_skips_subtick_frames() {
        // two frames inside one tick: only one may be written
        let times = vec![
            Duration::from_millis(0),
            Duration::from_millis(10),
            Duration::from_millis(1000),
        ];
        let repeats = mp4_repeat_schedule(&times, Duration::from_millis(66), 15);
        let total: u64 = repeats.iter().sum();
        assert!(repeats.contains(&0), "expected a skipped frame");
        assert!((15..=17).contains(&total), "total {total} ticks");
    }

    #[test]
    fn gif_save_preserves_wall_clock_duration() {
        // 45 frames arriving every 222ms — slower than the 15fps nominal,
        // the exact shape that used to compress playback time
        let recorder = GifRecorder::new(RecordingSettings::default());
        {
            let mut spool = FrameSpool::create().unwrap();
            for i in 0..45u32 {
                let shade = (i * 5) as u8;
                let img = RgbaImage::from_pixel(32, 24, image::Rgba([shade, 0, 255 - shade, 255]));
                spool
                    .push(&img, Duration::from_millis(i as u64 * 222))
                    .unwrap();
            }
            *recorder.sink.lock().unwrap() = Some(FrameSink::Gif {
                spool,
                capture_end: None,
            });
        }

        let path = std::env::temp_dir().join(format!(
            "capscr_test_{}.gif",
            uuid::Uuid::new_v4().as_simple()
        ));
        recorder.save(&path).unwrap();

        let mut options = gif::DecodeOptions::new();
        options.set_color_output(gif::ColorOutput::Indexed);
        let mut decoder = options
            .read_info(std::fs::File::open(&path).unwrap())
            .unwrap();
        let mut total_cs: u64 = 0;
        let mut frames = 0;
        while let Some(frame) = decoder.read_next_frame().unwrap() {
            total_cs += frame.delay as u64;
            frames += 1;
        }
        let _ = std::fs::remove_file(&path);

        assert_eq!(frames, 45);
        // 44 gaps * 222ms + one nominal 66.7ms hold = 9834.7ms
        assert!(
            (982..=985).contains(&total_cs),
            "total {total_cs}cs, want ~983"
        );
    }

    #[test]
    fn gif_save_preserves_static_tail_until_capture_end() {
        let recorder = GifRecorder::new(RecordingSettings::default());
        {
            let mut spool = FrameSpool::create().unwrap();
            let image = RgbaImage::from_pixel(32, 24, image::Rgba([40, 80, 120, 255]));
            spool.push(&image, Duration::ZERO).unwrap();
            *recorder.sink.lock().unwrap() = Some(FrameSink::Gif {
                spool,
                capture_end: Some(Duration::from_secs(1)),
            });
        }

        let path = std::env::temp_dir().join(format!(
            "capscr_static_test_{}.gif",
            uuid::Uuid::new_v4().as_simple()
        ));
        recorder.save(&path).unwrap();

        let mut decoder = gif::DecodeOptions::new()
            .read_info(std::fs::File::open(&path).unwrap())
            .unwrap();
        let mut total_cs = 0u64;
        let mut frames = 0;
        while let Some(frame) = decoder.read_next_frame().unwrap() {
            total_cs += frame.delay as u64;
            frames += 1;
        }
        let _ = std::fs::remove_file(&path);

        assert_eq!(frames, 1);
        assert_eq!(total_cs, 100);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn gif_save_reports_a_full_disk() {
        let recorder = GifRecorder::new(RecordingSettings::default());
        {
            let mut spool = FrameSpool::create().unwrap();
            for i in 0..20u32 {
                let image = RgbaImage::from_fn(320, 200, |x, y| {
                    let noise = (x * 31 + y * 17 + i * 101).wrapping_mul(0x9E37_79B1);
                    image::Rgba([(noise >> 24) as u8, (noise >> 16) as u8, 90, 255])
                });
                spool
                    .push(&image, Duration::from_millis(i as u64 * 66))
                    .unwrap();
            }
            *recorder.sink.lock().unwrap() = Some(FrameSink::Gif {
                spool,
                capture_end: None,
            });
        }
        let error = format!("{:#}", recorder.save("/dev/full").unwrap_err());
        assert!(error.contains("No space left"), "{error}");
    }

    #[test]
    fn silent_monitor_retains_early_and_coalesced_wakes() {
        let recorder = GifRecorder::default();
        let wake = recorder.monitor().unwrap();
        wake.notify();
        wake.notify();
        let (done, finished) = channel();
        let monitor = thread::spawn(move || {
            wake.wait();
            done.send(()).unwrap();
            wake.wait();
            done.send(()).unwrap();
        });
        let timeout = Duration::from_secs(3);
        finished.recv_timeout(timeout).unwrap();
        assert_eq!(finished.try_recv(), Err(TryRecvError::Empty));
        drop(recorder);
        finished.recv_timeout(timeout).unwrap();
        monitor.join().unwrap();
    }

    #[test]
    fn monitor_owns_a_restored_recorder_but_not_its_replacement() {
        let mut slot = Some(GifRecorder::default());
        let session = slot.as_ref().unwrap().session();
        let recorder = slot.take().unwrap();
        assert!(session.owns(&recorder));
        slot = Some(recorder);
        assert!(session.owns(slot.as_ref().unwrap()));
        slot = Some(GifRecorder::default());
        assert!(!session.owns(slot.as_ref().unwrap()));
    }

    #[test]
    fn mp4_audio_keeps_its_existing_monitor_cadence() {
        for format in [RecordingFormat::Gif, RecordingFormat::Mp4] {
            for (record_audio, record_mic) in
                [(false, false), (true, false), (false, true), (true, true)]
            {
                let recorder = GifRecorder::new(RecordingSettings {
                    format,
                    record_audio,
                    record_mic,
                    ..RecordingSettings::default()
                });
                assert_eq!(
                    recorder.monitor().is_some(),
                    format == RecordingFormat::Gif || (!record_audio && !record_mic)
                );
            }
        }
    }

    #[test]
    fn paused_capture_wakes_on_resume_stop_and_drop() {
        for action in ["resume", "stop", "drop"] {
            let mut recorder = GifRecorder::default();
            recorder.set_paused(true);
            let paused = Arc::clone(&recorder.paused);
            let (stop, rx) = channel();
            let (ready, started) = channel();
            let (done, finished) = channel();
            let worker = thread::spawn(move || {
                ready.send(()).unwrap();
                loop {
                    thread::park();
                    let stopped = stop_requested(&rx);
                    if stopped || !paused.load(Ordering::SeqCst) {
                        done.send(stopped).unwrap();
                        break;
                    }
                }
            });
            recorder.worker = Some(CaptureWorker {
                stop,
                thread: worker.thread().clone(),
            });
            let timeout = Duration::from_secs(3);
            started.recv_timeout(timeout).unwrap();
            match action {
                "resume" => recorder.set_paused(false),
                "stop" => recorder.stop(),
                _ => drop(recorder),
            }
            assert_eq!(finished.recv_timeout(timeout).unwrap(), action != "resume");
            worker.join().unwrap();
        }
    }

    #[test]
    fn pause_clock_cuts_paused_time() {
        let start = Instant::now();
        let mut clock = PauseClock::default();
        clock.update(true, start + Duration::from_secs(2));
        assert!(clock.is_paused());
        assert_eq!(
            clock.active(start, start + Duration::from_secs(5)),
            Duration::from_secs(2)
        );
        clock.update(false, start + Duration::from_secs(5));
        assert_eq!(
            clock.active(start, start + Duration::from_secs(6)),
            Duration::from_secs(3)
        );
    }

    #[test]
    fn output_dims_follow_scale_and_max_width() {
        let mut opts = GifOptions::default();
        assert_eq!(gif_output_dims(800, 600, &opts), (800, 600));
        opts.scale_percent = 50;
        assert_eq!(gif_output_dims(800, 600, &opts), (400, 300));
        opts.max_width = 200;
        assert_eq!(gif_output_dims(800, 600, &opts), (200, 150));
    }

    #[test]
    fn crop_covers_only_changed_pixels() {
        let previous = [[0u8; 4]; 24];
        let mut current = previous;
        assert_eq!(changed_bounds(&current, &previous, 6), None);
        current[6 + 2][3] = 1; // alpha alone is a change too
        current[2 * 6 + 4][0] = 2;
        assert_eq!(changed_bounds(&current, &previous, 6), Some((2, 1, 3, 2)));
        current[0][1] = 3;
        current[23][2] = 4;
        assert_eq!(changed_bounds(&current, &previous, 6), Some((0, 0, 6, 4)));
    }

    #[test]
    fn cropped_dither_keeps_holes_and_unchanged_delays() {
        let previous = vec![0u8; 13 * 9 * 4];
        let mut current = previous.clone();
        let samples: Vec<_> = (0..=255u8).flat_map(|v| [v, v / 2, 255 - v, 255]).collect();
        let mut q = Quantizer::new(&samples, 32);
        let keep = Some((previous.as_slice(), 32));
        assert_eq!(
            quantize_frame(&current, 13, &mut q, true, keep),
            (0, 0, 1, 1, vec![32])
        );
        // Odd starting row, a completely unchanged row in the middle, and
        // changes at both boundaries of the crop.
        for (x, y) in [(5, 3), (6, 3), (6, 4), (7, 6)] {
            let at = (y * 13 + x) * 4;
            current[at..at + 4].copy_from_slice(&[80, 57, 159, 255]);
        }
        for dither in [false, true] {
            let (x, y, w, h, out) = quantize_frame(&current, 13, &mut q, dither, keep);
            assert_eq!((x, y, w, h), (5, 3, 3, 4));
            assert_eq!(out.len(), 12);
            for (i, &v) in out.iter().enumerate() {
                assert_eq!(v != 32, matches!(i, 0 | 1 | 4 | 11));
            }
        }
    }

    #[test]
    fn cropped_dither_preserves_color_order_at_edges() {
        let samples: Vec<_> = (0..=255u8).flat_map(|v| [v, v / 2, 255 - v, 255]).collect();
        let tile = &samples[..7 * 5 * 4];
        let previous = [0; 11 * 7 * 4];
        let mut current = previous;
        for (i, row) in tile.as_chunks::<{ 7 * 4 }>().0.iter().enumerate() {
            let at = ((1 + i) * 11 + 2) * 4;
            current[at..at + row.len()].copy_from_slice(row);
        }
        let mut q = Quantizer::new(&samples, 8);
        let mut reference = Quantizer::new(&samples, 8);
        let crop = quantize_frame(&current, 11, &mut q, true, Some((&previous, 8)));
        let indexes = quantize_frame(tile, 7, &mut reference, true, None).4;
        assert_eq!(crop, (2, 1, 7, 5, indexes));
        assert_eq!(q.cache, reference.cache);
    }

    fn moving_square(i: u32, width: u32, height: u32) -> RgbaImage {
        RgbaImage::from_fn(width, height, |x, y| {
            let sx = (i * 2) % (width - 6);
            if (sx..sx + 6).contains(&x) && (8..14).contains(&y) {
                image::Rgba([250, 250, 250, 255])
            } else {
                image::Rgba([(x * 8) as u8, (y * 10) as u8, 90, 255])
            }
        })
    }

    fn recorder_with(frames: &[RgbaImage], gif: GifOptions) -> GifRecorder {
        let recorder = GifRecorder::new(RecordingSettings {
            gif,
            ..Default::default()
        });
        let mut spool = FrameSpool::create().unwrap();
        for (i, frame) in frames.iter().enumerate() {
            let at = Duration::from_millis(i as u64 * 100);
            match i.checked_sub(1) {
                Some(last) => spool.push_after(&frames[last], frame, at).unwrap(),
                None => spool.push(frame, at).unwrap(),
            };
        }
        *recorder.sink.lock().unwrap() = Some(FrameSink::Gif {
            spool,
            capture_end: Some(Duration::from_millis(frames.len() as u64 * 100)),
        });
        recorder
    }

    // composited frames plus total delay in centiseconds
    fn decode_composited(recorder: &GifRecorder) -> (Vec<RgbaImage>, u64) {
        use image::AnimationDecoder;
        let path = std::env::temp_dir().join(format!(
            "capscr_test_{}.gif",
            uuid::Uuid::new_v4().as_simple()
        ));
        recorder.save(&path).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        let decoder = image::codecs::gif::GifDecoder::new(std::io::Cursor::new(bytes)).unwrap();
        let mut total_cs = 0;
        let frames = decoder
            .into_frames()
            .map(|frame| {
                let frame = frame.unwrap();
                let (num, den) = frame.delay().numer_denom_ms();
                total_cs += (num / den / 10) as u64;
                frame.into_buffer()
            })
            .collect();
        (frames, total_cs)
    }

    fn mean_error(a: &RgbaImage, b: &RgbaImage) -> f64 {
        let sum: u64 = a
            .as_raw()
            .iter()
            .zip(b.as_raw())
            .map(|(x, y)| x.abs_diff(*y) as u64)
            .sum();
        sum as f64 / a.as_raw().len() as f64
    }

    #[test]
    fn timing_repeats_follow_the_last_emitted_frame_not_a_dropped_slot() {
        let recorder = GifRecorder::new(RecordingSettings::default());
        let mut spool = FrameSpool::create().unwrap();
        let first = moving_square(0, 32, 24);
        let second = moving_square(6, 32, 24);
        assert!(spool.push(&first, Duration::ZERO).unwrap());
        // The first appearance of the new payload is a sub-2cs slot.
        assert!(spool.push(&second, Duration::from_millis(100)).unwrap());
        assert!(spool.repeat_last(Duration::from_millis(101)).unwrap());
        assert!(spool.repeat_last(Duration::from_millis(200)).unwrap());
        *recorder.sink.lock().unwrap() = Some(FrameSink::Gif {
            spool,
            capture_end: Some(Duration::from_millis(300)),
        });
        let (frames, total_cs) = decode_composited(&recorder);
        assert_eq!(total_cs, 30);
        assert_eq!(frames.len(), 3);
        assert_ne!(frames[0], frames[1]);
        assert_eq!(frames[1], frames[2]);
    }

    #[test]
    fn every_builtin_mode_round_trips() {
        let frames: Vec<_> = (0..12).map(|i| moving_square(i, 32, 24)).collect();
        for dither in [false, true] {
            for palette in [GifPalette::Global, GifPalette::PerFrame] {
                for diff_frames in [false, true] {
                    let opts = GifOptions {
                        dither,
                        palette,
                        diff_frames,
                        ..Default::default()
                    };
                    let label = format!("{opts:?}");
                    let (decoded, total_cs) = decode_composited(&recorder_with(&frames, opts));
                    assert_eq!(decoded.len(), frames.len(), "{label}");
                    assert_eq!(total_cs, 120, "{label}");
                    for (got, want) in decoded.iter().zip(&frames) {
                        assert_eq!(got.dimensions(), (32, 24), "{label}");
                        let err = mean_error(got, want);
                        assert!(err < 12.0, "{label}: mean error {err}");
                    }
                }
            }
        }
    }

    #[test]
    fn few_colors_and_scaling_still_encode() {
        let frames: Vec<_> = (0..4).map(|i| moving_square(i, 32, 24)).collect();
        let opts = GifOptions {
            colors: 2,
            scale_percent: 50,
            ..Default::default()
        };
        let (decoded, _) = decode_composited(&recorder_with(&frames, opts));
        assert_eq!(decoded.len(), 4);
        assert_eq!(decoded[0].dimensions(), (16, 12));
    }

    #[test]
    fn resized_region_keeps_the_first_canvas() {
        let frames = vec![
            moving_square(0, 32, 24),
            moving_square(1, 32, 24),
            moving_square(2, 48, 36),
            moving_square(3, 20, 30),
        ];
        let (decoded, _) = decode_composited(&recorder_with(&frames, GifOptions::default()));
        assert_eq!(decoded.len(), 4);
        assert!(decoded.iter().all(|f| f.dimensions() == (32, 24)));
    }

    #[test]
    fn ffmpeg_engine_matches_builtin_timing() {
        if !crate::recording::ffmpeg_or_skip("ffmpeg_engine_matches_builtin_timing") {
            return;
        }
        let frames: Vec<_> = (0..12).map(|i| moving_square(i, 32, 24)).collect();
        for palette in [GifPalette::Global, GifPalette::PerFrame] {
            let opts = GifOptions {
                engine: GifEngine::Ffmpeg,
                palette,
                ..Default::default()
            };
            let (decoded, total_cs) = decode_composited(&recorder_with(&frames, opts));
            assert!(!decoded.is_empty());
            assert_eq!(decoded[0].dimensions(), (32, 24));
            assert!((115..=125).contains(&total_cs), "{palette:?}: {total_cs}cs");
            let err = mean_error(decoded.last().unwrap(), frames.last().unwrap());
            assert!(err < 12.0, "{palette:?}: mean error {err}");
        }
    }

    #[test]
    fn audio_filter_cuts_each_pause() {
        assert_eq!(audio_pause_filter(&[]), None);
        let pauses = [
            (Duration::from_millis(1000), Some(Duration::from_millis(2500))),
            (Duration::from_secs(4), None),
        ];
        assert_eq!(
            audio_pause_filter(&pauses).unwrap(),
            "aselect='not(between(t,1.000,2.500)+between(t,4.000,1000000000.000))',asetpts=N/SR/TB"
        );
    }

    #[test]
    fn mux_args_mix_every_track() {
        let (video, out) = (Path::new("v.mp4"), Path::new("out.mp4"));
        let (system, mic) = (Path::new("s.wav"), Path::new("m.wav"));
        let tail = ["-c:v", "copy", "-c:a", "aac", "-shortest", "-y", "out.mp4"];
        assert_eq!(mux_args(video, &[], &[], out)[2..], tail);
        assert_eq!(
            mux_args(video, &[system], &[], out),
            [&["-i", "v.mp4", "-i", "s.wav"][..], &tail].concat()
        );
        let pauses = [(Duration::from_secs(1), Some(Duration::from_secs(2)))];
        let cut = audio_pause_filter(&pauses).unwrap();
        assert_eq!(
            mux_args(video, &[system], &pauses, out)[4..6],
            ["-af", cut.as_str()]
        );

        let mixed = mux_args(video, &[system, mic], &[], out);
        assert_eq!(
            mixed[..8],
            [
                "-i",
                "v.mp4",
                "-i",
                "s.wav",
                "-i",
                "m.wav",
                "-filter_complex",
                "[1:a][2:a]amix=inputs=2:duration=longest:normalize=0[a]"
            ]
        );
        assert_eq!(mixed[8..12], ["-map", "0:v", "-map", "[a]"]);
        assert_eq!(mixed[12..], tail);

        let mixed = mux_args(video, &[system, mic], &pauses, out);
        assert_eq!(
            mixed[7],
            format!("[1:a]{cut}[a1];[2:a]{cut}[a2];[a1][a2]amix=inputs=2:duration=longest:normalize=0[a]")
        );
        assert!(!mixed.contains(&"-af".to_string()));
    }

    #[test]
    fn ffmpeg_rate_divides_centiseconds() {
        assert_eq!(ffmpeg_gif_rate(15), 20);
        assert_eq!(ffmpeg_gif_rate(30), 50);
        assert_eq!(ffmpeg_gif_rate(60), 50);
        assert_eq!(ffmpeg_gif_rate(10), 10);
    }

    #[test]
    fn test_find_best_monitor_overlap() {
        let required = std::env::var_os("CAPSCR_REQUIRE_CAPTURE").is_some();
        let monitors = match crate::capture::list_monitors() {
            Ok(m) => m,
            Err(e) => {
                assert!(!required, "monitor enumeration failed in capture CI: {e:#}");
                eprintln!("skipped test_find_best_monitor_overlap: {e:#}");
                return;
            }
        };
        let Some(m) = monitors.first() else {
            assert!(!required, "capture CI found no monitors");
            return;
        };
        let rect = Rectangle {
            x: m.x + 10,
            y: m.y + 10,
            width: 100,
            height: 100,
        };
        assert_eq!(find_best_monitor(rect).map(|b| b.id), Some(m.id));
    }
}
