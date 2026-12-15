use anyhow::{anyhow, Result};
use image::RgbaImage;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::time::Duration;

// keep at least this much of the volume free for the rest of the system
const DISK_RESERVE_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const MAX_SPOOL_BYTES: u64 = 16 * 1024 * 1024 * 1024;
const MIN_SPOOL_BYTES: u64 = 64 * 1024 * 1024;
// re-probe after this much output so large frames cannot outrun the reserve
// when another process consumes the remaining space mid-recording
const REPROBE_INTERVAL_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, Copy)]
pub struct FrameMeta {
    pub at: Duration,
    pub width: u32,
    pub height: u32,
    offset: u64,
}

// disk-backed frame store: recording RAM stays flat no matter how long the
// capture runs. Each changed frame costs one raw RGBA write. Identical
// timing frames share an offset but count fully toward the recording budget.
// The file lives in the temp dir and is removed on drop.
pub struct FrameSpool {
    file: File,
    path: PathBuf,
    metas: Vec<FrameMeta>,
    bytes_written: u64,
    logical_bytes: u64,
    last_space_probe_at: u64,
    byte_budget: u64,
}

impl FrameSpool {
    pub fn create() -> Result<Self> {
        let path = std::env::temp_dir().join(format!(
            "capscr_frames_{}.rgba",
            uuid::Uuid::new_v4().as_simple()
        ));
        let byte_budget = spool_budget(free_disk_space(&path));
        require_recording_headroom(byte_budget)?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)?;
        Ok(Self {
            file,
            path,
            metas: Vec::new(),
            bytes_written: 0,
            logical_bytes: 0,
            last_space_probe_at: 0,
            byte_budget,
        })
    }

    fn has_room(&mut self, len: u64) -> bool {
        if self.logical_bytes.saturating_add(len) > self.byte_budget {
            return false;
        }
        if self
            .logical_bytes
            .saturating_sub(self.last_space_probe_at)
            .saturating_add(len)
            >= REPROBE_INTERVAL_BYTES
        {
            // Charge and probe at the same logical frame boundaries.
            // Only restore bytes actually consumed when estimating free space.
            let live = spool_budget(
                free_disk_space(&self.path).map(|free| free.saturating_add(self.bytes_written)),
            );
            self.byte_budget = self.byte_budget.min(live);
            self.last_space_probe_at = self.logical_bytes;
            if self.logical_bytes.saturating_add(len) > self.byte_budget {
                return false;
            }
        }
        true
    }

    /// The recorder has already compared the full pixels and dimensions.
    /// Keep a distinct timestamp, but reference the last stored payload.
    pub(super) fn repeat_last(&mut self, at: Duration) -> Result<bool> {
        let last = *self
            .metas
            .last()
            .ok_or_else(|| anyhow!("cannot repeat a frame before the first write"))?;
        let len = self.bytes_written - last.offset;
        if !self.has_room(len) {
            return Ok(false);
        }
        self.metas.push(FrameMeta { at, ..last });
        self.logical_bytes += len;
        Ok(true)
    }

    /// appends a frame. Ok(false) means the disk budget is exhausted and the
    /// frame was not written — the recording should stop gracefully
    pub fn push(&mut self, image: &RgbaImage, at: Duration) -> Result<bool> {
        let len = image.as_raw().len() as u64;
        if !self.has_room(len) {
            return Ok(false);
        }
        self.file.write_all(image.as_raw())?;
        self.metas.push(FrameMeta {
            at,
            width: image.width(),
            height: image.height(),
            offset: self.bytes_written,
        });
        self.bytes_written += len;
        self.logical_bytes += len;
        Ok(true)
    }

    pub fn len(&self) -> usize {
        self.metas.len()
    }

    pub fn is_empty(&self) -> bool {
        self.metas.is_empty()
    }

    pub fn metas(&self) -> &[FrameMeta] {
        &self.metas
    }

    // Only repeat_last aliases a nonempty payload. Compare within this
    // spool; an offset alone is not meaningful across recordings.
    pub(super) fn shares_payload(&self, a: usize, b: usize) -> bool {
        let (a, b) = (&self.metas[a], &self.metas[b]);
        a.offset == b.offset && a.width == b.width && a.height == b.height
    }

    pub fn read_frame(&mut self, idx: usize) -> Result<RgbaImage> {
        self.read_frame_reusing(idx, None)
    }

    /// Recycle an image no longer needed by the encoder. A complete read
    /// overwrites every byte; a different byte length gets fresh storage.
    pub(super) fn read_frame_reusing(
        &mut self,
        idx: usize,
        spare: Option<RgbaImage>,
    ) -> Result<RgbaImage> {
        let meta = *self
            .metas
            .get(idx)
            .ok_or_else(|| anyhow!("frame index {idx} out of range"))?;
        let len = (meta.width as usize)
            .checked_mul(meta.height as usize)
            .and_then(|p| p.checked_mul(4))
            .ok_or_else(|| anyhow!("frame dimensions overflow"))?;
        let mut buffer = spare
            .map(RgbaImage::into_raw)
            .filter(|bytes| bytes.len() == len)
            .unwrap_or_else(|| vec![0u8; len]);
        self.file.seek(SeekFrom::Start(meta.offset))?;
        self.file.read_exact(&mut buffer)?;
        // subsequent pushes append at the tracked offset regardless of the
        // cursor, but reads normally only happen after capture has ended
        self.file.seek(SeekFrom::Start(self.bytes_written))?;
        RgbaImage::from_raw(meta.width, meta.height, buffer)
            .ok_or_else(|| anyhow!("frame buffer does not match dimensions"))
    }
}

impl Drop for FrameSpool {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn require_recording_headroom(byte_budget: u64) -> Result<()> {
    if byte_budget == 0 {
        return Err(anyhow!(
            "recording needs at least 64 MiB free above the 2 GiB disk reserve"
        ));
    }
    Ok(())
}

fn spool_budget(free: Option<u64>) -> u64 {
    match free {
        Some(free) => {
            let available = free.saturating_sub(DISK_RESERVE_BYTES);
            if available < MIN_SPOOL_BYTES {
                0
            } else {
                available.min(MAX_SPOOL_BYTES)
            }
        }
        None => 0,
    }
}

#[cfg(windows)]
fn free_disk_space(path: &std::path::Path) -> Option<u64> {
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    let dir = path.parent()?;
    let wide: Vec<u16> = dir
        .as_os_str()
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut available: u64 = 0;
    unsafe {
        GetDiskFreeSpaceExW(PCWSTR(wide.as_ptr()), Some(&mut available), None, None).ok()?;
    }
    Some(available)
}

#[cfg(target_os = "linux")]
fn free_disk_space(path: &std::path::Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let dir = std::ffi::CString::new(path.parent()?.as_os_str().as_bytes()).ok()?;
    let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
    // f_bavail = blocks available to unprivileged users, matching the windows
    // call's lpFreeBytesAvailable semantics
    (unsafe { libc::statvfs(dir.as_ptr(), &mut stats) } == 0)
        .then(|| stats.f_bavail as u64 * stats.f_frsize as u64)
}

#[cfg(not(any(windows, target_os = "linux")))]
fn free_disk_space(_path: &std::path::Path) -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid_frame(w: u32, h: u32, v: u8) -> RgbaImage {
        RgbaImage::from_pixel(w, h, image::Rgba([v, v, v, 255]))
    }

    #[test]
    fn roundtrips_frames_through_disk() {
        let mut spool = FrameSpool::create().unwrap();
        for i in 0..5u8 {
            let ok = spool
                .push(
                    &solid_frame(16, 8, i * 40),
                    Duration::from_millis(i as u64 * 100),
                )
                .unwrap();
            assert!(ok);
        }
        assert_eq!(spool.len(), 5);
        for i in (0..5usize).rev() {
            let frame = spool.read_frame(i).unwrap();
            assert_eq!(frame.width(), 16);
            assert_eq!(frame.get_pixel(3, 3)[0], i as u8 * 40);
        }
        assert_eq!(spool.metas()[3].at, Duration::from_millis(300));
    }

    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn free_disk_space_reports_a_nonzero_figure() {
        let probe = std::env::temp_dir().join("capscr-spool-probe");
        assert!(free_disk_space(&probe).is_some_and(|bytes| bytes > 0));
    }

    #[test]
    fn recycled_reads_replace_pixels_and_keep_the_append_position() {
        let mut spool = FrameSpool::create().unwrap();
        let first = solid_frame(8, 6, 21);
        let second = solid_frame(6, 8, 42);
        let smaller = solid_frame(4, 3, 73);
        assert!(spool.push(&first, Duration::ZERO).unwrap());
        assert!(spool.push(&second, Duration::from_millis(50)).unwrap());

        let spare = spool.read_frame(1).unwrap();
        let storage = spare.as_raw().as_ptr();
        let frame = spool.read_frame_reusing(0, Some(spare)).unwrap();
        assert_eq!(frame.as_raw().as_ptr(), storage);
        assert_eq!(frame, first);

        assert!(spool.push(&smaller, Duration::from_millis(100)).unwrap());
        let frame = spool.read_frame_reusing(2, Some(frame)).unwrap();
        assert_eq!(frame, smaller);
        let frame = spool.read_frame_reusing(1, Some(frame)).unwrap();
        assert_eq!(frame, second);
    }

    #[test]
    fn push_still_appends_after_a_read() {
        let mut spool = FrameSpool::create().unwrap();
        spool.push(&solid_frame(4, 4, 10), Duration::ZERO).unwrap();
        let _ = spool.read_frame(0).unwrap();
        spool
            .push(&solid_frame(4, 4, 20), Duration::from_millis(50))
            .unwrap();
        assert_eq!(spool.read_frame(0).unwrap().get_pixel(0, 0)[0], 10);
        assert_eq!(spool.read_frame(1).unwrap().get_pixel(0, 0)[0], 20);
    }

    #[test]
    fn repeated_payloads_keep_timestamps_seek_position_and_logical_budget() {
        let mut spool = FrameSpool::create().unwrap();
        let first = solid_frame(8, 6, 21);
        let second = solid_frame(6, 8, 42);
        let bytes = first.as_raw().len() as u64;
        spool.byte_budget = 4 * bytes;
        assert!(spool.repeat_last(Duration::ZERO).is_err());
        assert!(spool.push(&first, Duration::ZERO).unwrap());
        assert!(spool.repeat_last(Duration::from_secs(2)).unwrap());
        let mut edited = spool.read_frame(0).unwrap();
        edited.as_mut().fill(0);
        assert!(spool.repeat_last(Duration::from_secs(4)).unwrap());
        assert_eq!(spool.read_frame_reusing(1, Some(edited)).unwrap(), first);
        assert!(spool.push(&second, Duration::from_secs(6)).unwrap());
        assert!(!spool.repeat_last(Duration::from_secs(8)).unwrap());
        assert!(!spool.push(&second, Duration::from_secs(8)).unwrap());
        assert_eq!(spool.file.metadata().unwrap().len(), 2 * bytes);
        assert_eq!(spool.len(), 4);
        for i in (0..4).rev() {
            assert_eq!(spool.metas()[i].at, Duration::from_secs(i as u64 * 2));
            let expected = if i == 3 { &second } else { &first };
            assert_eq!(&spool.read_frame(i).unwrap(), expected);
        }
    }

    #[test]
    fn rejects_frames_past_budget() {
        let mut spool = FrameSpool::create().unwrap();
        spool.byte_budget = 100;
        assert!(spool.push(&solid_frame(4, 4, 1), Duration::ZERO).unwrap());
        assert!(!spool.push(&solid_frame(4, 4, 2), Duration::ZERO).unwrap());
        assert_eq!(spool.len(), 1);
    }

    #[test]
    fn removes_file_on_drop() {
        let path;
        {
            let mut spool = FrameSpool::create().unwrap();
            spool.push(&solid_frame(4, 4, 1), Duration::ZERO).unwrap();
            path = spool.path.clone();
            assert!(path.exists());
        }
        assert!(!path.exists());
    }

    #[test]
    fn budget_respects_reserve_and_caps() {
        assert_eq!(spool_budget(None), 0);
        assert_eq!(spool_budget(Some(0)), 0);
        assert_eq!(spool_budget(Some(DISK_RESERVE_BYTES - 1)), 0);
        assert_eq!(spool_budget(Some(DISK_RESERVE_BYTES)), 0);
        assert_eq!(spool_budget(Some(DISK_RESERVE_BYTES + 1)), 0);
        assert_eq!(
            spool_budget(Some(DISK_RESERVE_BYTES + MIN_SPOOL_BYTES - 1)),
            0
        );
        assert_eq!(
            spool_budget(Some(DISK_RESERVE_BYTES + MIN_SPOOL_BYTES)),
            MIN_SPOOL_BYTES
        );
        assert_eq!(
            spool_budget(Some(DISK_RESERVE_BYTES + MIN_SPOOL_BYTES * 2)),
            MIN_SPOOL_BYTES * 2
        );
        assert_eq!(spool_budget(Some(u64::MAX)), MAX_SPOOL_BYTES);
    }

    #[test]
    fn zero_budget_rejects_the_first_frame() {
        let mut spool = FrameSpool::create().expect("create");
        spool.byte_budget = 0;
        let image = RgbaImage::new(1, 1);
        assert!(!spool.push(&image, Duration::ZERO).expect("push"));
        assert!(spool.is_empty());
    }

    #[test]
    fn zero_budget_rejects_recording_start() {
        let error = require_recording_headroom(0).expect_err("zero budget");
        assert!(error.to_string().contains("2 GiB disk reserve"));
        require_recording_headroom(MIN_SPOOL_BYTES).expect("minimum budget");
    }
}
