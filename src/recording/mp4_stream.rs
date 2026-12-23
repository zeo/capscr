use anyhow::{anyhow, Result};
use image::RgbaImage;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Stdio};
use std::sync::Arc;
use std::time::Duration;

use super::gif_encoder::find_ffmpeg;
use crate::config::VideoEncoder;

// ffmpeg encodes a held frame's repeats when the next frame arrives, and capture
// waits on the pipe meanwhile, so a hold goes out in spans this short
const HOLD_SPAN: Duration = Duration::from_millis(150);

// encodes the recording as it happens: frames go straight into a live ffmpeg
// child, so an hour-long capture costs one frame of RAM and saving is a remux
// instead of a full re-encode. ffmpeg spawns lazily on the first frame because
// the pipe needs pixel dimensions up front
pub struct Mp4Streamer {
    fps: u32,
    crf: u8,
    encoder: VideoEncoder,
    temp_path: PathBuf,
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    width: u32,
    height: u32,
    emitted_ticks: u64,
    frames_written: u64,
    frames_pushed: u64,
    // the frame currently on screen; its tick count is only known once the
    // next frame's capture time arrives
    pending: Option<(Arc<RgbaImage>, Duration)>,
}

impl Mp4Streamer {
    pub fn new(fps: u32, crf: u8, encoder: VideoEncoder) -> Self {
        let temp_path = std::env::temp_dir().join(format!(
            "capscr_video_{}.mp4",
            uuid::Uuid::new_v4().as_simple()
        ));
        Self {
            fps: fps.clamp(1, 60),
            crf: crf.min(51),
            encoder: resolve_encoder(encoder),
            temp_path,
            child: None,
            stdin: None,
            width: 0,
            height: 0,
            emitted_ticks: 0,
            frames_written: 0,
            frames_pushed: 0,
            pending: None,
        }
    }

    pub fn frames_pushed(&self) -> u64 {
        self.frames_pushed
    }

    pub fn size(&self) -> Option<(u32, u32)> {
        (self.width > 0).then_some((self.width, self.height))
    }

    pub fn push(&mut self, image: Arc<RgbaImage>, at: Duration) -> Result<()> {
        if self.child.is_none() {
            self.spawn_encoder(image.width(), image.height())?;
        }
        if let Some((prev, prev_at)) = self.pending.take() {
            self.write_span(&prev, prev_at, at)?;
        }
        self.frames_pushed += 1;
        self.pending = Some((image, at));
        Ok(())
    }

    /// the last pushed frame is still on screen at this time
    pub fn hold(&mut self, at: Duration) -> Result<()> {
        if let Some((image, since)) = self.pending.take() {
            let due = at.saturating_sub(since) >= HOLD_SPAN;
            if due {
                self.write_span(&image, since, at)?;
            }
            self.pending = Some((image, if due { at } else { since }));
        }
        Ok(())
    }

    /// flushes the pending frame through capture_end and returns the video-only temp file
    pub fn finish(&mut self, capture_end: Option<Duration>) -> Result<PathBuf> {
        if let Some((img, at)) = self.pending.take() {
            let nominal = Duration::from_secs_f64(1.0 / self.fps as f64);
            let nominal_end = at.saturating_add(nominal);
            let end = capture_end.unwrap_or(nominal_end).max(nominal_end);
            self.write_span(&img, at, end)?;
            if self.frames_written == 0 {
                // sub-tick recording: still emit one frame so the file is valid
                self.write_frame(&img, 1)?;
            }
        }
        drop(self.stdin.take());
        let mut child = self
            .child
            .take()
            .ok_or_else(|| anyhow!("No frames captured"))?;
        let status = child
            .wait()
            .map_err(|e| anyhow!("Failed to wait for ffmpeg: {}", e))?;
        if !status.success() {
            return Err(anyhow!("ffmpeg exited with error status: {}", status));
        }
        Ok(self.temp_path.clone())
    }

    fn spawn_encoder(&mut self, width: u32, height: u32) -> Result<()> {
        (self.width, self.height) = even_dims(width, height);
        if self.encoder != VideoEncoder::Software && !hardware_fits(self.width, self.height) {
            tracing::info!(
                "{}x{} is outside hardware encoder limits; recording with libx264",
                self.width,
                self.height
            );
            self.encoder = VideoEncoder::Software;
        }

        let pix_fmt = match self.encoder {
            VideoEncoder::Qsv | VideoEncoder::Amf => "nv12",
            _ => "yuv420p",
        };
        let mut child = ffmpeg_command()
            .args(["-f", "matroska", "-i", "-"])
            // convert before repeating, so a held frame is converted once
            .args(["-vf", &format!("format={pix_fmt},fps={}", self.fps)])
            .args(encoder_args(self.encoder, self.crf))
            .arg("-y")
            .arg(&self.temp_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| anyhow!("Failed to spawn ffmpeg: {}", e))?;
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| anyhow!("Failed to open ffmpeg stdin"))?;
        self.child = Some(child);
        stdin.write_all(&stream_header(self.width, self.height))?;
        self.stdin = Some(stdin);
        Ok(())
    }

    // same cumulative schedule as the offline gif path: the frame occupies
    // ticks up to round(end * fps), so rounding error never accumulates. a
    // span past 60s is cut and the clock resyncs; a sub-tick span writes
    // nothing and folds into the next frame
    fn write_span(&mut self, image: &RgbaImage, start: Duration, end: Duration) -> Result<()> {
        let target = (end.max(start).as_secs_f64() * self.fps as f64).round() as u64;
        let max_ticks = 60 * self.fps as u64;
        let mut slot = target.saturating_sub(self.emitted_ticks);
        if slot > max_ticks {
            slot = max_ticks;
            self.emitted_ticks = target;
        } else {
            self.emitted_ticks += slot;
        }
        if slot == 0 {
            return Ok(());
        }
        self.write_frame(image, slot)
    }

    // the block carries its own duration, so a frame held for many ticks is
    // piped once and repeated inside ffmpeg
    fn write_frame(&mut self, image: &RgbaImage, ticks: u64) -> Result<()> {
        // only allocate when the frame actually needs resizing; the common case
        // (region already at the encoder's even-adjusted size) writes the frame's
        // own bytes instead of cloning a full width*height*4 buffer per frame
        let resized;
        let raw: &[u8] = if image.width() != self.width || image.height() != self.height {
            resized = image::imageops::resize(
                image,
                self.width,
                self.height,
                image::imageops::FilterType::Triangle,
            );
            resized.as_raw()
        } else {
            image.as_raw()
        };
        let micros = |tick: u64| tick * 1_000_000 / self.fps as u64;
        let (start, end) = (
            micros(self.frames_written),
            micros(self.frames_written + ticks),
        );
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| anyhow!("ffmpeg stdin closed"))?;
        stdin
            .write_all(&frame_header(start, end - start, raw.len()))
            .and_then(|()| stdin.write_all(raw))
            .map_err(|e| anyhow!("Failed to write to ffmpeg stdin: {}", e))?;
        self.frames_written += ticks;
        Ok(())
    }
}

impl Drop for Mp4Streamer {
    fn drop(&mut self) {
        // abandoned mid-recording (reset / app exit): close the pipe, reap the
        // child, and remove the partial file
        drop(self.stdin.take());
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = std::fs::remove_file(&self.temp_path);
    }
}

fn ebml_head(id: &[u8], len: usize) -> Vec<u8> {
    [id, &((1 << 56) | len as u64).to_be_bytes()].concat()
}

fn ebml(id: &[u8], body: &[u8]) -> Vec<u8> {
    [&ebml_head(id, body.len()), body].concat()
}

fn ebml_uint(id: &[u8], value: u64) -> Vec<u8> {
    ebml(id, &value.to_be_bytes())
}

// rawvideo carries no timestamps, so frames travel in a minimal matroska
// stream: one uncompressed track with a microsecond clock
fn stream_header(width: u32, height: u32) -> Vec<u8> {
    let video = [
        ebml_uint(&[0xb0], width.into()),
        ebml_uint(&[0xba], height.into()),
        // display unit "unknown" keeps ffmpeg from writing an aspect ratio
        ebml_uint(&[0x54, 0xb2], 4),
        ebml(&[0x2e, 0xb5, 0x24], b"RGBA"),
    ]
    .concat();
    let track = [
        ebml_uint(&[0xd7], 1),
        ebml_uint(&[0x73, 0xc5], 1),
        ebml_uint(&[0x83], 1),
        ebml(&[0x22, 0xb5, 0x9c], b"und"),
        ebml(&[0x86], b"V_UNCOMPRESSED"),
        ebml(&[0xe0], &video),
    ]
    .concat();
    [
        ebml(&[0x1a, 0x45, 0xdf, 0xa3], &ebml(&[0x42, 0x82], b"matroska")),
        // the segment size is all ones, meaning unknown
        vec![
            0x18, 0x53, 0x80, 0x67, 0x01, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
        ],
        ebml(
            &[0x15, 0x49, 0xa9, 0x66],
            &ebml_uint(&[0x2a, 0xd7, 0xb1], 1000),
        ),
        ebml(&[0x16, 0x54, 0xae, 0x6b], &ebml(&[0xae], &track)),
    ]
    .concat()
}

// opens a cluster with a single block; the pixels follow it
fn frame_header(start: u64, duration: u64, len: usize) -> Vec<u8> {
    let time = ebml_uint(&[0xe7], start);
    let duration = ebml_uint(&[0x9b], duration);
    // track 1, no offset from the cluster time, no flags
    let block = [ebml_head(&[0xa1], 4 + len), vec![0x81, 0, 0, 0]].concat();
    let group_len = duration.len() + block.len() + len;
    let group = ebml_head(&[0xa0], group_len);
    let cluster_len = time.len() + group.len() + group_len;
    let cluster = ebml_head(&[0x1f, 0x43, 0xb6, 0x75], cluster_len);
    [cluster, time, group, duration, block].concat()
}

// constant-quality output args per encoder; the crf scale maps onto each
// encoder's own 0-51 quantizer
fn encoder_args(encoder: VideoEncoder, crf: u8) -> Vec<String> {
    let q = crf.to_string();
    let args: &[&str] = match encoder {
        VideoEncoder::Nvenc => &[
            "-c:v",
            "h264_nvenc",
            "-preset",
            "p4",
            "-rc",
            "vbr",
            "-cq",
            &q,
            "-b:v",
            "0",
            "-pix_fmt",
            "yuv420p",
        ],
        VideoEncoder::Qsv => &[
            "-c:v",
            "h264_qsv",
            "-preset",
            "veryfast",
            "-global_quality",
            &q,
            "-pix_fmt",
            "nv12",
        ],
        VideoEncoder::Amf => &[
            "-c:v", "h264_amf", "-rc", "cqp", "-qp_i", &q, "-qp_p", &q, "-pix_fmt", "nv12",
        ],
        // realtime encode must keep up with capture or the pipe stalls
        VideoEncoder::Auto | VideoEncoder::Software => &[
            "-c:v", "libx264", "-preset", "veryfast", "-crf", &q, "-pix_fmt", "yuv420p",
        ],
    };
    args.iter().map(|arg| arg.to_string()).collect()
}

// a listed hardware encoder can still fail on a machine without that gpu or
// driver, so each one gets a one-frame trial encode
fn encoder_works(encoder: VideoEncoder) -> bool {
    let child = ffmpeg_command()
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=black:s=256x256:r=30",
            "-frames:v",
            "1",
        ])
        .args(encoder_args(encoder, 23))
        .args(["-f", "null", "-"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let Ok(mut child) = child else {
        return false;
    };
    // a wedged gpu driver can stall the trial encode forever, and every
    // mp4 recording start waits on this probe
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50))
            }
            _ => {
                tracing::warn!("{encoder:?} trial encode did not finish, skipping it");
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

/// hardware h264 encoders that passed a trial encode, probed once per run;
/// empty without ffmpeg, and not cached then so a later download is seen
pub fn hardware_encoders() -> Vec<VideoEncoder> {
    static PROBED: std::sync::OnceLock<Vec<VideoEncoder>> = std::sync::OnceLock::new();
    if let Some(found) = PROBED.get() {
        return found.clone();
    }
    if !super::is_ffmpeg_available() {
        return Vec::new();
    }
    PROBED
        .get_or_init(|| {
            [VideoEncoder::Nvenc, VideoEncoder::Qsv, VideoEncoder::Amf]
                .into_iter()
                .filter(|&encoder| encoder_works(encoder))
                .collect()
        })
        .clone()
}

fn resolve_encoder(choice: VideoEncoder) -> VideoEncoder {
    if choice == VideoEncoder::Software {
        return choice;
    }
    let hardware = hardware_encoders();
    let picked = match choice {
        VideoEncoder::Auto => hardware.first().copied().unwrap_or(VideoEncoder::Software),
        hw if hardware.contains(&hw) => hw,
        hw => {
            tracing::warn!("{hw:?} failed its trial encode; recording with libx264");
            VideoEncoder::Software
        }
    };
    tracing::info!("mp4 encoder: {picked:?}");
    picked
}

// nvenc and amf reject frames under about 256x128 or over 4096 on a side
fn hardware_fits(width: u32, height: u32) -> bool {
    width.min(height) >= 128 && (256..=4096).contains(&width.max(height))
}

// libx264 needs even dimensions for yuv420p
fn even_dims(width: u32, height: u32) -> (u32, u32) {
    (width.max(2) & !1, height.max(2) & !1)
}

pub fn ffmpeg_command() -> std::process::Command {
    let cmd = std::process::Command::new(find_ffmpeg());
    #[cfg(windows)]
    let cmd = {
        use std::os::windows::process::CommandExt;
        let mut cmd = cmd;
        // CREATE_NO_WINDOW — the app runs with windows_subsystem = "windows",
        // so a console child would otherwise flash a console window
        cmd.creation_flags(0x0800_0000);
        cmd
    };
    cmd
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn even_dimension_rounding() {
        assert_eq!(even_dims(101, 55), (100, 54));
        assert_eq!(even_dims(1920, 1080), (1920, 1080));
        assert_eq!(even_dims(1, 1), (2, 2));
    }

    #[test]
    fn hardware_size_limits() {
        assert!(hardware_fits(256, 128));
        assert!(hardware_fits(128, 1000));
        assert!(hardware_fits(4096, 2160));
        assert!(!hardware_fits(224, 126));
        assert!(!hardware_fits(256, 100));
        assert!(!hardware_fits(5120, 1440));
    }

    #[test]
    fn abandoned_streamer_leaves_no_temp_file() {
        let path;
        {
            let s = Mp4Streamer::new(15, 23, VideoEncoder::Software);
            path = s.temp_path.clone();
        }
        assert!(!path.exists());
    }

    // duration from the mvhd box: version byte decides 32- vs 64-bit fields
    fn mp4_duration_secs(bytes: &[u8]) -> Option<f64> {
        let pos = bytes.windows(4).position(|w| w == b"mvhd")?;
        let body = &bytes[pos + 4..];
        let (timescale, duration) = if body.first()? == &1 {
            (
                u32::from_be_bytes(body.get(20..24)?.try_into().ok()?),
                u64::from_be_bytes(body.get(24..32)?.try_into().ok()?),
            )
        } else {
            (
                u32::from_be_bytes(body.get(12..16)?.try_into().ok()?),
                u32::from_be_bytes(body.get(16..20)?.try_into().ok()?) as u64,
            )
        };
        if timescale == 0 {
            return None;
        }
        Some(duration as f64 / timescale as f64)
    }

    #[test]
    fn stream_preserves_wall_clock_duration() {
        if !crate::recording::ffmpeg_or_skip("stream_preserves_wall_clock_duration") {
            return;
        }
        // 40 frames every 100ms: per-frame rounding at 15fps used to stretch
        // this to 5.3s; the cumulative schedule must land on 4.0s
        let mut streamer = Mp4Streamer::new(15, 23, VideoEncoder::Software);
        for i in 0..40u32 {
            let shade = (i * 6) as u8;
            let img = RgbaImage::from_pixel(64, 48, image::Rgba([shade, 30, 60, 255]));
            streamer
                .push(Arc::new(img), Duration::from_millis(i as u64 * 100))
                .unwrap();
        }
        let path = streamer.finish(None).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        let secs = mp4_duration_secs(&bytes).expect("mvhd box present");
        assert!((3.8..=4.2).contains(&secs), "duration {secs}s, want ~4.0");
    }

    #[test]
    fn hardware_encoders_stream_valid_files() {
        for encoder in hardware_encoders() {
            let mut streamer = Mp4Streamer::new(15, 23, encoder);
            for i in 0..30u32 {
                let shade = (i * 8) as u8;
                let img = RgbaImage::from_pixel(320, 180, image::Rgba([shade, 30, 60, 255]));
                streamer
                    .push(Arc::new(img), Duration::from_millis(i as u64 * 100))
                    .unwrap();
            }
            assert_eq!(streamer.encoder, encoder);
            let path = streamer.finish(None).unwrap();
            let bytes = std::fs::read(&path).unwrap();
            let _ = std::fs::remove_file(&path);
            let secs = mp4_duration_secs(&bytes).expect("mvhd box present");
            assert!((2.8..=3.2).contains(&secs), "{encoder:?}: {secs}s, want ~3.0");
        }
    }

    #[test]
    fn small_region_falls_back_to_software() {
        let mut streamer = Mp4Streamer::new(15, 23, VideoEncoder::Software);
        streamer.encoder = VideoEncoder::Nvenc;
        if !crate::recording::ffmpeg_or_skip("small_region_falls_back_to_software") {
            return;
        }
        let img = RgbaImage::from_pixel(64, 48, image::Rgba([0, 0, 0, 255]));
        streamer.push(Arc::new(img), Duration::ZERO).unwrap();
        assert_eq!(streamer.encoder, VideoEncoder::Software);
        let path = streamer.finish(None).unwrap();
        let _ = std::fs::remove_file(&path);
    }

    // average gray level of every frame in a video
    fn frame_shades(path: &std::path::Path) -> Vec<u8> {
        let output = ffmpeg_command()
            .args(["-v", "error", "-i"])
            .arg(path)
            .args([
                "-vf",
                "scale=1:1:flags=area,format=gray",
                "-f",
                "rawvideo",
                "-",
            ])
            .output()
            .unwrap();
        assert!(output.status.success());
        output.stdout
    }

    #[test]
    fn held_frames_repeat_until_the_next_change() {
        if !crate::recording::ffmpeg_or_skip("held_frames_repeat_until_the_next_change") {
            return;
        }
        for fps in [7, 30, 60] {
            // ticks each shade stays up; the last one ends the recording
            let spans = [
                (20u8, 1u64),
                (120, 45),
                (220, 2),
                (60, 1),
                (180, 13),
                (100, 1),
            ];
            let mut streamer = Mp4Streamer::new(fps, 18, VideoEncoder::Software);
            let at = |tick: u64| Duration::from_secs_f64(tick as f64 / fps as f64);
            let mut tick = 0;
            let mut expected = Vec::new();
            for (shade, ticks) in spans {
                let image = RgbaImage::from_pixel(64, 48, image::Rgba([shade, shade, shade, 255]));
                streamer.push(Arc::new(image), at(tick)).unwrap();
                for held in tick + 1..tick + ticks {
                    streamer.hold(at(held)).unwrap();
                }
                tick += ticks;
                expected.extend(std::iter::repeat_n(shade, ticks as usize));
            }
            let path = streamer.finish(Some(at(tick))).unwrap();
            let shades = frame_shades(&path);
            let _ = std::fs::remove_file(&path);
            assert_eq!(shades.len(), expected.len(), "{fps} fps");
            for (i, (got, want)) in shades.iter().zip(&expected).enumerate() {
                assert!(
                    got.abs_diff(*want) <= 6,
                    "{fps} fps frame {i}: {got}, want {want}"
                );
            }
        }
    }

    #[test]
    fn static_stream_uses_capture_end() {

        if !crate::recording::ffmpeg_or_skip("static_stream_uses_capture_end") {
            return;
        }
        let mut streamer = Mp4Streamer::new(15, 23, VideoEncoder::Software);
        let image = RgbaImage::from_pixel(64, 48, image::Rgba([40, 80, 120, 255]));
        streamer.push(Arc::new(image), Duration::ZERO).unwrap();

        let path = streamer.finish(Some(Duration::from_secs(1))).unwrap();
        assert_eq!(streamer.frames_written, 15);
        let bytes = std::fs::read(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        let secs = mp4_duration_secs(&bytes).expect("mvhd box present");
        assert!((0.9..=1.1).contains(&secs), "duration {secs}s, want ~1.0");
    }
}
