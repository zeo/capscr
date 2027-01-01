use anyhow::{anyhow, Result};
use arboard::Clipboard;
use image::RgbaImage;
use std::path::Path;
use std::sync::Mutex;
use std::thread;
use std::time::Duration;

const MAX_IMAGE_DIMENSION: u32 = 16384;
const MAX_NOTIFICATION_LEN: usize = 256;
const CLIPBOARD_MAX_RETRIES: u32 = 20;
const CLIPBOARD_RETRY_DELAY_MS: u64 = 100;

static CLIPBOARD_LOCK: Mutex<()> = Mutex::new(());

// an x11 selection is gone with its last handle unless a clipboard manager takes the copy
// over then. where none runs, this one stays so the copy can still be pasted
#[cfg(target_os = "linux")]
static KEPT: Mutex<Option<Clipboard>> = Mutex::new(None);

#[cfg(target_os = "linux")]
fn x11_clipboard_manager_runs() -> Result<bool> {
    use x11rb::protocol::xproto::ConnectionExt;
    let (conn, _) = x11rb::connect(None)?;
    let selection = conn.intern_atom(false, b"CLIPBOARD_MANAGER")?.reply()?.atom;
    let owner = conn.get_selection_owner(selection)?.reply()?.owner;
    Ok(owner != x11rb::NONE)
}

pub struct ClipboardManager {
    clipboard: Clipboard,
}

impl ClipboardManager {
    pub fn new() -> Result<Self> {
        let clipboard = Clipboard::new()?;
        #[cfg(target_os = "linux")]
        if !crate::capture::gui_is_wayland() {
            let kept = !x11_clipboard_manager_runs().unwrap_or(true);
            *KEPT.lock().unwrap() = kept.then(Clipboard::new).transpose()?;
        }
        Ok(Self { clipboard })
    }

    fn retry_with_backoff<F, T>(&mut self, mut operation: F) -> Result<T>
    where
        F: FnMut(&mut Clipboard) -> std::result::Result<T, arboard::Error>,
    {
        let _lock = CLIPBOARD_LOCK
            .lock()
            .map_err(|_| anyhow!("Clipboard lock poisoned"))?;

        let mut last_error = None;

        for attempt in 0..CLIPBOARD_MAX_RETRIES {
            match operation(&mut self.clipboard) {
                Ok(result) => return Ok(result),
                Err(arboard::Error::ClipboardOccupied) => {
                    last_error = Some(arboard::Error::ClipboardOccupied);
                    if attempt < CLIPBOARD_MAX_RETRIES - 1 {
                        thread::sleep(Duration::from_millis(CLIPBOARD_RETRY_DELAY_MS));
                    }
                }
                Err(e) => return Err(anyhow!("Clipboard error: {}", e)),
            }
        }

        Err(anyhow!(
            "Clipboard occupied after {} retries: {:?}",
            CLIPBOARD_MAX_RETRIES,
            last_error
        ))
    }

    pub fn copy_image(&mut self, image: &RgbaImage) -> Result<()> {
        let width = image.width();
        let height = image.height();

        if width > MAX_IMAGE_DIMENSION || height > MAX_IMAGE_DIMENSION {
            return Err(anyhow!("Image too large for clipboard"));
        }
        if width == 0 || height == 0 {
            return Err(anyhow!("Image has zero dimension"));
        }

        // borrow the pixels directly — arboard copies them into the clipboard
        // itself, so the previous to_vec was a redundant full-frame allocation
        // (tens of MB at 4K) on every clipboard capture, the default action.
        let raw: &[u8] = image.as_raw();
        let w = width as usize;
        let h = height as usize;

        self.retry_with_backoff(|clipboard| {
            let img_data = arboard::ImageData {
                width: w,
                height: h,
                bytes: std::borrow::Cow::Borrowed(raw),
            };
            clipboard.set_image(img_data)
        })
    }

    pub fn copy_text(&mut self, text: &str) -> Result<()> {
        if text.len() > 4096 {
            return Err(anyhow!("Text too long for clipboard"));
        }
        let owned = text.to_string();
        self.retry_with_backoff(|clipboard| clipboard.set_text(owned.clone()))
    }
}

// linux: put the file on the clipboard as text/uri-list (plus the gnome
// paste-as-copy variant so file managers offer a real paste). wayland goes
// through wl-clipboard-rs, which forks a serving process; x11 shells out to
// xclip, which daemonizes the same way. callers fall back to copying the
// plain path string when neither transport is available.
#[cfg(target_os = "linux")]
pub fn copy_file_to_clipboard(path: &Path) -> Result<()> {
    let uri = url::Url::from_file_path(path)
        .map_err(|_| anyhow!("clipboard file copy requires an absolute path"))?
        .to_string();

    if std::env::var("WAYLAND_DISPLAY").is_ok() {
        use wl_clipboard_rs::copy::{MimeSource, MimeType, Options, Source};
        let sources = vec![
            MimeSource {
                source: Source::Bytes(uri.clone().into_bytes().into()),
                mime_type: MimeType::Specific("text/uri-list".into()),
            },
            MimeSource {
                source: Source::Bytes(format!("copy\n{uri}").into_bytes().into()),
                mime_type: MimeType::Specific("x-special/gnome-copied-files".into()),
            },
        ];
        Options::new()
            .copy_multi(sources)
            .map_err(|e| anyhow!("wayland clipboard copy failed: {e}"))?;
        return Ok(());
    }

    use std::io::Write;
    let mut child = std::process::Command::new("xclip")
        .args(["-selection", "clipboard", "-t", "text/uri-list"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|_| anyhow!("file clipboard copy needs xclip on X11"))?;
    child
        .stdin
        .take()
        .ok_or_else(|| anyhow!("xclip stdin unavailable"))?
        .write_all(uri.as_bytes())?;
    let status = child.wait()?;
    if !status.success() {
        return Err(anyhow!("xclip exited with {status}"));
    }
    Ok(())
}

/// put the file itself on the clipboard as a CF_HDROP file list, the format
/// explorer/discord/slack expect when pasting a file. arboard has no file-list
/// support, so this goes through the win32 clipboard directly
#[cfg(windows)]
pub fn copy_file_to_clipboard(path: &Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, POINT};
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
    };
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    use windows::Win32::System::Ole::CF_HDROP;
    use windows::Win32::UI::Shell::DROPFILES;

    if !path.is_absolute() {
        return Err(anyhow!("Clipboard file copy requires an absolute path"));
    }
    if !path.exists() {
        return Err(anyhow!("File does not exist: {}", path.display()));
    }

    // canonicalize produces \\?\-prefixed paths that some paste targets
    // don't understand — hand them the plain drive-letter form
    let plain: std::path::PathBuf = match path.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        Some(stripped) if !stripped.starts_with("UNC\\") => stripped.into(),
        _ => path.to_path_buf(),
    };

    let wide: Vec<u16> = plain
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0)) // path terminator
        .chain(std::iter::once(0)) // list terminator
        .collect();

    let header_size = std::mem::size_of::<DROPFILES>();
    let total_size = header_size + wide.len() * std::mem::size_of::<u16>();

    let _lock = CLIPBOARD_LOCK
        .lock()
        .map_err(|_| anyhow!("Clipboard lock poisoned"))?;

    unsafe {
        let hglobal: HGLOBAL = GlobalAlloc(GMEM_MOVEABLE, total_size)
            .map_err(|e| anyhow!("GlobalAlloc failed: {e}"))?;

        let ptr = GlobalLock(hglobal);
        if ptr.is_null() {
            let _ = GlobalFree(Some(hglobal));
            return Err(anyhow!("GlobalLock failed"));
        }

        let dropfiles = DROPFILES {
            pFiles: header_size as u32,
            pt: POINT { x: 0, y: 0 },
            fNC: false.into(),
            fWide: true.into(),
        };
        std::ptr::write_unaligned(ptr as *mut DROPFILES, dropfiles);
        std::ptr::copy_nonoverlapping(
            wide.as_ptr(),
            ptr.byte_add(header_size) as *mut u16,
            wide.len(),
        );
        // GlobalUnlock signals "fully unlocked" through an error-shaped return;
        // the memory is fine, so the result is intentionally ignored
        let _ = GlobalUnlock(hglobal);

        let mut opened = false;
        for attempt in 0..CLIPBOARD_MAX_RETRIES {
            if OpenClipboard(None).is_ok() {
                opened = true;
                break;
            }
            if attempt < CLIPBOARD_MAX_RETRIES - 1 {
                thread::sleep(Duration::from_millis(CLIPBOARD_RETRY_DELAY_MS));
            }
        }
        if !opened {
            let _ = GlobalFree(Some(hglobal));
            return Err(anyhow!(
                "Clipboard occupied after {CLIPBOARD_MAX_RETRIES} retries"
            ));
        }

        let result = EmptyClipboard()
            .map_err(|e| anyhow!("EmptyClipboard failed: {e}"))
            .and_then(|_| {
                SetClipboardData(CF_HDROP.0 as u32, Some(HANDLE(hglobal.0)))
                    .map_err(|e| anyhow!("SetClipboardData failed: {e}"))
            });
        let _ = CloseClipboard();

        match result {
            // on success the clipboard owns the allocation
            Ok(_) => Ok(()),
            Err(e) => {
                let _ = GlobalFree(Some(hglobal));
                Err(e)
            }
        }
    }
}

const WINDOWS_INVALID_CHARS: &[char] = &['<', '>', ':', '"', '/', '\\', '|', '?', '*'];
#[cfg(windows)]
const WINDOWS_RESERVED_NAMES: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

pub fn get_unique_filepath(path: &Path) -> std::path::PathBuf {
    // use create_new to atomically claim the file slot, eliminating the TOCTOU
    // race where two simultaneous captures both see "not exists" and write the
    // same filename, with the second clobbering the first.
    let try_claim = |p: &Path| -> bool {
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(p)
        {
            Ok(_) => true,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => false,
            // parent dir not yet created — treat path as available; save_image
            // creates the dir before writing
            Err(_) => !p.exists(),
        }
    };

    if try_claim(path) {
        return path.to_path_buf();
    }

    let parent = path.parent().unwrap_or(Path::new(""));
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("file");
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");

    for i in 1..1000 {
        let new_name = if ext.is_empty() {
            format!("{}_{}", stem, i)
        } else {
            format!("{}_{}.{}", stem, i, ext)
        };
        let new_path = parent.join(&new_name);
        if try_claim(&new_path) {
            return new_path;
        }
    }

    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let fallback_name = if ext.is_empty() {
        format!("{}_{}", stem, timestamp)
    } else {
        format!("{}_{}.{}", stem, timestamp, ext)
    };
    parent.join(&fallback_name)
}

fn validate_filename(filename: &str) -> Result<()> {
    if filename.is_empty() {
        return Err(anyhow!("Empty filename"));
    }

    if filename.len() > 255 {
        return Err(anyhow!("Filename too long (max 255 characters)"));
    }

    if filename.contains("..") {
        return Err(anyhow!("Invalid filename: contains '..'"));
    }

    for c in WINDOWS_INVALID_CHARS {
        if filename.contains(*c) {
            return Err(anyhow!("Invalid character '{}' in filename", c));
        }
    }

    for c in filename.chars() {
        if c.is_control() {
            return Err(anyhow!("Control characters not allowed in filename"));
        }
    }

    // the char and traversal checks above keep names portable everywhere;
    // these two only reject names the windows filesystem itself refuses
    #[cfg(windows)]
    {
        if filename.ends_with('.') || filename.ends_with(' ') {
            return Err(anyhow!("Filename cannot end with '.' or space"));
        }

        let base_name = filename.split('.').next().unwrap_or("");
        let upper = base_name.to_uppercase();
        if WINDOWS_RESERVED_NAMES.contains(&upper.as_str()) {
            return Err(anyhow!("'{}' is a reserved filename on Windows", base_name));
        }
    }

    Ok(())
}

fn prepare_image_save(image: &RgbaImage, path: &Path) -> Result<()> {
    let filename = path
        .file_name()
        .ok_or_else(|| anyhow!("Invalid filename"))?
        .to_string_lossy();

    validate_filename(&filename)?;

    if image.width() > MAX_IMAGE_DIMENSION || image.height() > MAX_IMAGE_DIMENSION {
        return Err(anyhow!("Image too large to save"));
    }
    if image.width() == 0 || image.height() == 0 {
        return Err(anyhow!("Image has zero dimension"));
    }

    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }

    Ok(())
}

// The annotation sibling ends in .tmp so History cannot pick it up before
// the atomic rename. Don't ask the image library to guess from that suffix.
pub(crate) fn save_staged_image(
    image: &RgbaImage,
    path: &Path,
    format: crate::config::ImageFormat,
    quality: u8,
) -> Result<()> {
    use crate::config::ImageFormat;

    let encoder = match format {
        ImageFormat::Gif => image::ImageFormat::Gif,
        ImageFormat::Webp => image::ImageFormat::WebP,
        ImageFormat::Bmp => image::ImageFormat::Bmp,
        ImageFormat::Avif => image::ImageFormat::Avif,
        // these already name their encoder
        ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::Jxl => {
            return save_image(image, path, format, quality);
        }
    };
    prepare_image_save(image, path)?;
    image.save_with_format(path, encoder)?;
    Ok(())
}

// for a png the editor reads once and saving replaces, where time to write and decode
// matters and size doesn't
pub(crate) fn stage_png(image: &RgbaImage, path: &Path) -> Result<()> {
    prepare_image_save(image, path)?;
    write_png_with(
        std::fs::File::create(path)?,
        image,
        png::DeflateCompression::FdeflateUltraFast,
        png::Filter::Up,
    )?;
    Ok(())
}

// writes a file of the image that is already encoded, under the checks save_image makes
pub(crate) fn save_encoded(image: &RgbaImage, encoded: &[u8], path: &Path) -> Result<()> {
    prepare_image_save(image, path)?;
    std::fs::write(path, encoded)?;
    Ok(())
}

// image's default png preset only run-length encodes zeros, so repeated text and
// textures cost the same every time; a low deflate level also matches earlier bytes
pub(crate) fn write_png(
    writer: impl std::io::Write,
    image: &RgbaImage,
) -> std::result::Result<(), png::EncodingError> {
    write_png_with(
        writer,
        image,
        png::DeflateCompression::Level(3),
        png::Filter::Adaptive,
    )
}

pub(crate) fn write_png_with(
    writer: impl std::io::Write,
    image: &RgbaImage,
    deflate: png::DeflateCompression,
    filter: png::Filter,
) -> std::result::Result<(), png::EncodingError> {
    use std::io::Write;

    let opaque = image.pixels().all(|pixel| pixel[3] == u8::MAX);
    let mut encoder = png::Encoder::new(writer, image.width(), image.height());
    encoder.set_color(if opaque {
        png::ColorType::Rgb
    } else {
        png::ColorType::Rgba
    });
    encoder.set_deflate_compression(deflate);
    encoder.set_filter(filter);
    let mut writer = encoder.write_header()?;
    let mut stream = writer.stream_writer_with_size(64 * 1024)?;
    let mut rgb = vec![[0; 3]; if opaque { image.width() as usize } else { 0 }];
    for row in image
        .as_raw()
        .chunks_exact(image.width() as usize * 4)
        .take(image.height() as usize)
    {
        if opaque {
            for (rgb, [r, g, b, _]) in rgb.iter_mut().zip(row.as_chunks().0) {
                *rgb = [*r, *g, *b];
            }
            stream.write_all(rgb.as_flattened())?;
        } else {
            stream.write_all(row)?;
        }
    }
    stream.finish()?;
    writer.finish()
}

fn write_jpeg(
    writer: impl std::io::Write,
    image: &RgbaImage,
    quality: u8,
) -> image::ImageResult<()> {
    use image::codecs::jpeg::JpegEncoder;
    use std::io::BufWriter;

    let mut writer = BufWriter::new(writer);
    JpegEncoder::new_with_quality(&mut writer, quality).encode_image(image)?;
    // BufWriter's Drop cannot report a failed write of the final bytes.
    if let Err(error) = writer.into_inner() {
        let (error, writer) = error.into_parts();
        // Return the first failure without retrying pending bytes on Drop.
        let _ = writer.into_parts();
        return Err(image::ImageError::IoError(error));
    }
    Ok(())
}

pub fn save_image<P: AsRef<Path>>(
    image: &RgbaImage,
    path: P,
    format: crate::config::ImageFormat,
    quality: u8,
) -> Result<()> {
    use std::fs::OpenOptions;

    let path = path.as_ref();
    prepare_image_save(image, path)?;

    match format {
        crate::config::ImageFormat::Png => {
            write_png(std::fs::File::create(path)?, image)?;
        }
        crate::config::ImageFormat::Jpeg => {
            let quality = quality.min(100);
            let file = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(path)?;
            // The encoder reads RGB from each RGBA block, ignoring alpha.
            // Avoid staging a second full-frame buffer (24.9 MB at 4K).
            write_jpeg(file, image, quality)?;
        }
        crate::config::ImageFormat::Gif => {
            image.save(path)?;
        }
        crate::config::ImageFormat::Webp => {
            image.save(path)?;
        }
        crate::config::ImageFormat::Bmp => {
            image.save(path)?;
        }
        crate::config::ImageFormat::Avif => {
            image.save(path)?;
        }
        crate::config::ImageFormat::Jxl => {
            let width = image.width();
            let height = image.height();
            let raw_pixels = image.as_raw();
            let bytes = if quality >= 100 {
                jxl_encoder::LosslessConfig::new()
                    .encode(raw_pixels, width, height, jxl_encoder::PixelLayout::Rgba8)
                    .map_err(|e| anyhow!("JXL encoding failed: {}", e))?
            } else {
                let distance = ((100 - quality) as f64 / 10.0).clamp(0.0, 15.0);
                jxl_encoder::LossyConfig::new(distance as f32)
                    .encode(raw_pixels, width, height, jxl_encoder::PixelLayout::Rgba8)
                    .map_err(|e| anyhow!("JXL encoding failed: {}", e))?
            };
            std::fs::write(path, bytes)?;
        }
    }

    Ok(())
}

fn sanitize_notification_text(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() || *c == '\n')
        .take(MAX_NOTIFICATION_LEN)
        .collect()
}

/// minimum gap between two identical (title, body) notifications.
/// Without this guard a tight retry loop in upload/capture can spam Action
/// Center with five copies of the same "Capture saved" toast.
const NOTIFICATION_DEDUPE_MS: u128 = 1500;

pub fn show_notification(title: &str, body: &str) -> Result<()> {
    let safe_title = sanitize_notification_text(title);
    let safe_body = sanitize_notification_text(body);

    // dedupe: drop the call if an identical notification fired within the
    // last NOTIFICATION_DEDUPE_MS. Cheap mutex on a 2-tuple is fine here
    // because this path is called at human speed.
    if !should_emit(&safe_title, &safe_body) {
        return Ok(());
    }

    let app = crate::app_handle().ok_or_else(|| anyhow!("notifications start with the app"))?;
    app.notify(&safe_title, &safe_body)
        .map_err(|error| anyhow!(error))?;

    Ok(())
}

fn should_emit(title: &str, body: &str) -> bool {
    use std::sync::Mutex;
    use std::time::Instant;
    static LAST: std::sync::OnceLock<Mutex<Option<(String, String, Instant)>>> =
        std::sync::OnceLock::new();
    let cell = LAST.get_or_init(|| Mutex::new(None));
    let Ok(mut guard) = cell.lock() else {
        return true; // poisoned mutex → fail open, never silence accidentally
    };
    let now = Instant::now();
    if let Some((t, b, when)) = guard.as_ref() {
        if t == title && b == body && now.duration_since(*when).as_millis() < NOTIFICATION_DEDUPE_MS
        {
            return false;
        }
    }
    *guard = Some((title.to_string(), body.to_string(), now));
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jpeg_matches_the_rgb_encoder_for_transparent_pixels_and_partial_blocks() {
        use crate::config::ImageFormat;
        use image::buffer::ConvertBuffer;
        use image::codecs::jpeg::JpegEncoder;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("capture.jpg");
        let image = RgbaImage::from_fn(19, 13, |x, y| {
            let alpha = [0, 64, 128, 255][(x % 4) as usize];
            image::Rgba([(x * 41) as u8, (y * 83) as u8, (x * y) as u8, alpha])
        });
        let rgb: image::RgbImage = image.convert();
        for quality in [0u8, 73, 100, 255] {
            let mut reference = Vec::new();
            JpegEncoder::new_with_quality(&mut reference, quality.min(100))
                .encode_image(&rgb)
                .unwrap();
            save_image(&image, &path, ImageFormat::Jpeg, quality).unwrap();
            assert_eq!(std::fs::read(&path).unwrap(), reference);
        }
    }

    #[test]
    fn jpeg_propagates_final_buffer_write_failure_without_retry() {
        use std::io::{self, Write};

        struct FailOnce(usize);
        impl Write for FailOnce {
            fn write(&mut self, data: &[u8]) -> io::Result<usize> {
                self.0 += 1;
                if self.0 == 1 {
                    Err(io::Error::from(io::ErrorKind::StorageFull))
                } else {
                    Ok(data.len())
                }
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        // This JPEG fits in the default buffer: the first actual write
        // happens at finalization, not during encode_image.
        let image = RgbaImage::from_pixel(3, 5, image::Rgba([1, 2, 3, 4]));
        let mut reference = Vec::new();
        write_jpeg(&mut reference, &image, 90).unwrap();
        assert!(!reference.is_empty());
        assert!(reference.len() < std::io::BufWriter::new(io::sink()).capacity());

        let mut output = FailOnce(0);
        let error = write_jpeg(&mut output, &image, 90).unwrap_err();
        assert!(
            matches!(error, image::ImageError::IoError(e) if e.kind() == io::ErrorKind::StorageFull)
        );
        assert_eq!(output.0, 1);
    }

    #[test]
    fn png_keeps_every_pixel_and_drops_only_opaque_alpha() {
        use png::{DeflateCompression, Filter};

        for (alpha, deflate, filter) in [
            (255, DeflateCompression::Level(3), Filter::Adaptive),
            (254, DeflateCompression::Level(3), Filter::Adaptive),
            (255, DeflateCompression::FdeflateUltraFast, Filter::Up),
            (254, DeflateCompression::FdeflateUltraFast, Filter::Up),
        ] {
            let mut image = RgbaImage::from_fn(37, 23, |x, y| {
                image::Rgba([(x * 7) as u8, (y * 11) as u8, (x ^ y) as u8, 255])
            });
            image.put_pixel(36, 22, image::Rgba([1, 2, 3, alpha]));
            let mut png = Vec::new();
            write_png_with(&mut png, &image, deflate, filter).unwrap();
            let decoded = image::load_from_memory(&png).unwrap();
            assert_eq!(decoded.color().has_alpha(), alpha != 255);
            assert_eq!(decoded.into_rgba8(), image);

            let mut full = vec![0; png.len() - 1];
            assert!(write_png_with(full.as_mut_slice(), &image, deflate, filter).is_err());
        }
    }

    #[test]
    fn png_matches_repeated_textures() {
        let mut seed = 123u32;
        let tile = RgbaImage::from_fn(16, 16, |_, _| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            let [r, g, b, _] = seed.to_le_bytes();
            image::Rgba([r, g, b, 255])
        });
        let image = RgbaImage::from_fn(640, 480, |x, y| *tile.get_pixel(x % 16, y % 16));
        let mut png = Vec::new();
        write_png(&mut png, &image).unwrap();
        assert!(png.len() < 640 * 480 * 3 / 20, "{} bytes", png.len());
    }

    #[test]
    fn staged_annotation_matches_the_normal_encoder_despite_tmp_suffix() {
        use crate::config::ImageFormat;

        let dir = tempfile::tempdir().unwrap();
        let image = RgbaImage::from_fn(11, 7, |x, y| {
            image::Rgba([x as u8, 217, y as u8, (x * y) as u8])
        });
        for format in [
            ImageFormat::Png,
            ImageFormat::Gif,
            ImageFormat::Webp,
            ImageFormat::Bmp,
            ImageFormat::Jpeg,
        ] {
            let path = dir.path().join(format!("shot.{}", format.extension()));
            let tmp = dir.path().join(".shot.123.capture.tmp");
            save_image(&image, &path, format, 73).unwrap();
            save_staged_image(&image, &tmp, format, 73).unwrap();
            assert_eq!(std::fs::read(&tmp).unwrap(), std::fs::read(&path).unwrap());
            std::fs::remove_file(tmp).unwrap();
        }
    }

    #[test]
    fn unique_filepath_claims_the_name_then_a_numbered_one() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("x.png");

        assert_eq!(get_unique_filepath(&base), base);
        assert_eq!(get_unique_filepath(&base), dir.path().join("x_1.png"));
        assert!(base.exists() && dir.path().join("x_1.png").exists());
    }

    #[test]
    fn unique_filepath_with_a_missing_parent_creates_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("missing").join("x.png");

        assert_eq!(get_unique_filepath(&base), base);
        assert!(!dir.path().join("missing").exists());
    }

    // without a display, or beside a clipboard manager, there is nothing to see here
    #[cfg(target_os = "linux")]
    #[test]
    fn an_x11_copy_outlives_its_handle_only_where_no_manager_takes_it() {
        // a bare test server starts over when its last client leaves, and refuses new ones meanwhile
        let _client = x11rb::connect(None);
        if crate::capture::gui_is_wayland() || x11_clipboard_manager_runs().unwrap_or(true) {
            return;
        }
        ClipboardManager::new()
            .unwrap()
            .copy_text("capscr")
            .unwrap();
        assert_eq!(Clipboard::new().unwrap().get_text().unwrap(), "capscr");
    }
}
