use super::*;

const GRID_LIMIT: usize = 1000;

enum HistoryScan {
    Footer,
    Grid(usize),
}

fn scan_captures(
    output: &std::path::Path,
    cache: Option<&std::path::Path>,
    scan: HistoryScan,
) -> Vec<HistoryEntry> {
    use std::cmp::Reverse;
    use std::collections::HashSet;
    use std::path::Path;

    let (limit, include_hdr) = match scan {
        HistoryScan::Footer => (1, false),
        HistoryScan::Grid(limit) => (limit, true),
    };

    // Keep only a bounded window of candidates. Defer full paths, HDR lookup
    // and upload metadata until we know which rows the UI will receive.
    struct Candidate<'a> {
        root: &'a Path,
        name: std::ffi::OsString,
        size_bytes: u64,
        modified_unix: u64,
        sequence: usize,
        is_gif: bool,
        is_mp4: bool,
    }

    // Directory order breaks ties exactly as the old stable timestamp sort did.
    let rank = |row: &Candidate| (Reverse(row.modified_unix), row.sequence);
    let mut candidates = Vec::new();
    let mut filenames = HashSet::<Box<str>>::new();
    let mut sequence = 0;
    let mut index_names = None;
    let roots = || std::iter::once(output).chain(cache).enumerate();
    let mut remaining = roots();
    'dirs: while let Some((source, root)) = remaining.next() {
        let Ok(read) = std::fs::read_dir(root) else { continue };
        for entry in read.flatten() {
            // No shadow table is needed until the cache has entries.
            let indexed = *index_names.get_or_insert_with(|| {
                source != 0
                    || cache.is_some_and(|p| {
                        std::fs::read_dir(p).is_ok_and(|mut dir| dir.next().is_some())
                    })
            });
            if source != 0 && !indexed {
                // A cache entry appeared during the output scan. Retry
                // once, now retaining excluded output names for shadowing.
                index_names = Some(true);
                candidates.clear();
                filenames.clear();
                sequence = 0;
                remaining = roots();
                continue 'dirs;
            }
            let name = entry.file_name();
            let text = name.to_str();
            if let Some(sidecar) = text.filter(|s| s.ends_with(".hdr.png")) {
                // Both views exclude sidecars. Only the grid needs to
                // remember their names to mark matching captures.
                if include_hdr {
                    filenames.insert(sidecar.into());
                }
                continue;
            }
            let Some(ext) = Path::new(&name).extension().and_then(|e| e.to_str()) else {
                continue;
            };
            let is_gif = ext.eq_ignore_ascii_case("gif");
            let is_mp4 = ext.eq_ignore_ascii_case("mp4");
            if !is_gif
                && !is_mp4
                && !["png", "jpg", "jpeg", "webp", "bmp", "avif", "jxl"]
                    .iter()
                    .any(|supported| ext.eq_ignore_ascii_case(supported))
            {
                continue;
            }

            // Only output names can shadow another directory. Check before
            // file_type: even an output folder named shot.png wins. Cache
            // entries need only the lookup, not a second copy of every name.
            if source != 0 {
                if text.is_none_or(|s| filenames.contains(s)) {
                    continue;
                }
            } else if indexed {
                if let Some(text) = text {
                    filenames.insert(text.into());
                }
            }
            if !entry.file_type().is_ok_and(|ft| ft.is_file()) {
                continue;
            }
            let Ok(metadata) = entry.metadata() else { continue };
            let modified_unix = metadata
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            candidates.push(Candidate {
                root,
                name,
                size_bytes: metadata.len(),
                modified_unix,
                sequence,
                is_gif,
                is_mp4,
            });
            sequence += 1;
            if candidates.len() == limit * 2 {
                candidates.select_nth_unstable_by_key(limit, rank);
                candidates.truncate(limit);
            }
        }
    }

    candidates.sort_unstable_by_key(rank);
    candidates.truncate(limit);
    let mut sidecar_name = String::new();
    candidates
        .into_iter()
        .map(|row| {
            let path = row.root.join(&row.name);
            let has_hdr = include_hdr
                && !filenames.is_empty()
                && path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .is_some_and(|stem| {
                        sidecar_name.clear();
                        sidecar_name.push_str(stem);
                        sidecar_name.push_str(".hdr.png");
                        filenames.contains(sidecar_name.as_str())
                    });
            let path = path.to_string_lossy();
            HistoryEntry {
                path: path.strip_prefix(r"\\?\").unwrap_or(&path).to_owned(),
                filename: row.name.into_string().unwrap_or_default(),
                size_bytes: row.size_bytes,
                modified_unix: row.modified_unix,
                is_gif: row.is_gif,
                is_mp4: row.is_mp4,
                has_hdr,
                uploads: Vec::new(),
            }
        })
        .collect()
}

// Off the History tab the hub footer needs only the latest filename and
// path. Keep the same scan order and shadowing, without looking up uploads.
#[derive(Serialize)]
pub struct LatestCapture {
    path: String,
    filename: String,
}

fn latest_capture_in(
    output: &std::path::Path,
    cache: Option<&std::path::Path>,
) -> Option<LatestCapture> {
    scan_captures(output, cache, HistoryScan::Footer)
        .pop()
        .map(|row| LatestCapture {
            path: row.path,
            filename: row.filename,
        })
}

pub fn latest_capture(state: &AppState) -> Option<LatestCapture> {
    let dir = state.config.lock().unwrap().output.directory.clone();
    latest_capture_in(&dir, history_dir().as_deref())
}

pub fn list_captures(state: &AppState) -> Result<Vec<HistoryEntry>, String> {
    let dir = state.config.lock().unwrap().output.directory.clone();
    let mut entries = scan_captures(&dir, history_dir().as_deref(), HistoryScan::Grid(GRID_LIMIT));
    state.with_upload_records(|records| {
        for entry in &mut entries {
            entry.uploads = records
                .entries(&entry.path)
                .iter()
                .map(|upload| UploadSummary {
                    url: upload.url.clone(),
                    destination: upload.destination.clone(),
                    uploaded_unix: upload.uploaded_unix,
                    deletable: upload.remote != crate::upload::records::RemoteRef::Url,
                })
                .collect();
        }
    });
    tracing::info!(
        "list_captures: {} entries collected (output: {}, history cache)",
        entries.len(),
        dir.display()
    );
    Ok(entries)
}

pub fn delete_capture(path: String, state: &AppState) -> Result<(), String> {
    let buf = PathBuf::from(&path);
    let config = state.config.lock().unwrap().clone();
    let canonical = std::fs::canonicalize(&buf).map_err(|e| e.to_string())?;
    if !is_path_allowed(&canonical, &config) {
        return Err("Path is outside the allowed directories".into());
    }
    let _pending_mutation = PendingFileMutation::begin().map_err(|error| error.to_string())?;
    let sidecar = canonical
        .file_stem()
        .and_then(|stem| stem.to_str())
        .map(|stem| canonical.with_file_name(format!("{stem}.hdr.png")));
    let thumbnail = thumbnail_of(&canonical);
    std::fs::remove_file(&canonical).map_err(|e| e.to_string())?;
    if let Some(thumbnail) = thumbnail {
        let _ = std::fs::remove_file(thumbnail);
    }
    if let Some(sidecar) = sidecar {
        if sidecar != canonical {
            let _ = std::fs::remove_file(sidecar);
        }
    }
    Ok(())
}

pub fn copy_capture_to_clipboard(path: String, state: &AppState) -> Result<(), String> {
    let buf = PathBuf::from(&path);
    let config = state.config.lock().unwrap().clone();
    let canonical = std::fs::canonicalize(&buf).map_err(|e| e.to_string())?;
    if !is_path_allowed(&canonical, &config) {
        return Err("Path is outside the allowed directories".into());
    }
    let ext = canonical
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_lowercase())
        .unwrap_or_default();
    // the image crate decodes neither avif nor jxl here, so those go as files
    if matches!(ext.as_str(), "gif" | "mp4" | "avif" | "jxl") {
        // copy the file itself so pasting inserts the animation instead of a
        // path string; fall back to path text if the file copy fails
        #[cfg(any(windows, target_os = "linux"))]
        if crate::clipboard::copy_file_to_clipboard(&canonical).is_ok() {
            return Ok(());
        }
        let mut cb = ClipboardManager::new().map_err(|e| e.to_string())?;
        return cb
            .copy_text(&canonical.to_string_lossy())
            .map_err(|e| e.to_string());
    }
    let img = image::open(&canonical).map_err(|e| e.to_string())?;
    let rgba = img.into_rgba8();
    let mut cb = ClipboardManager::new().map_err(|e| e.to_string())?;
    cb.copy_image(&rgba).map_err(|e| e.to_string())
}

/// static grid thumbnail for the history view. full-size animated gifs
/// dropped straight into <img> tags decode to gigabytes across a grid, and
/// files outside the asset-protocol scope render blank; a cached first-frame
/// jpeg in the app cache dir solves both. keyed by path + size + mtime, and
/// handed over as hex, because the page keeps every image it loads by url.
pub async fn history_thumbnail(path: String, state: &AppState) -> Result<String, String> {
    // Snapshot only the root needed by the guard, once per tile. Release
    // the config lock before any filesystem work.
    let output = state.config.lock().unwrap().output.directory.clone();
    let canonical = std::fs::canonicalize(&path).map_err(|e| e.to_string())?;
    if !is_path_allowed_with_output(&canonical, output) {
        return Err("Path is outside the allowed directories".into());
    }
    let cache_dir = thumbnail_dir().ok_or("no cache folder for thumbnails")?;
    let (sender, receiver) = claim_thumbnail_job(state, &canonical);
    if let Some(sender) = sender {
        let worker_path = canonical.clone();
        let gate = state.thumbnail_decode_gate.clone();
        tokio::spawn(async move {
            let result = async {
                let _permit = gate
                    .acquire_owned()
                    .await
                    .map_err(|_| "thumbnail worker is unavailable".to_string())?;
                let _pending_mutation =
                    PendingFileMutation::begin().map_err(|error| error.to_string())?;
                tokio::task::spawn_blocking(move || {
                    thumbnail_for(&cache_dir, &worker_path)
                        .map(|thumb| thumb.to_string_lossy().to_string())
                        .map_err(|error| error.to_string())
                })
                .await
                .map_err(|error| error.to_string())?
            }
            .await;
            let _ = sender.send(Some(result));
            app_state()
                .thumbnail_jobs
                .lock()
                .unwrap()
                .remove(&canonical);
        });
    }
    let thumbnail = await_thumbnail(receiver).await?;
    std::fs::read(thumbnail)
        .map(hex::encode)
        .map_err(|error| error.to_string())
}

fn claim_thumbnail_job(
    state: &AppState,
    path: &std::path::Path,
) -> (
    Option<tokio::sync::watch::Sender<Option<crate::state::ThumbnailResult>>>,
    crate::state::ThumbnailReceiver,
) {
    let mut jobs = state.thumbnail_jobs.lock().unwrap();
    if let Some(receiver) = jobs.get(path) {
        return (None, receiver.clone());
    }
    let (sender, receiver) =
        tokio::sync::watch::channel::<Option<crate::state::ThumbnailResult>>(None);
    jobs.insert(path.to_path_buf(), receiver.clone());
    (Some(sender), receiver)
}

async fn await_thumbnail(
    mut receiver: crate::state::ThumbnailReceiver,
) -> Result<String, String> {
    loop {
        if let Some(result) = receiver.borrow().clone() {
            return result;
        }
        receiver
            .changed()
            .await
            .map_err(|_| "thumbnail worker stopped before completing".to_string())?;
    }
}

trait ThumbnailChannel {
    fn sample(self) -> u32;
}

impl ThumbnailChannel for u8 {
    fn sample(self) -> u32 {
        u32::from(self)
    }
}

impl ThumbnailChannel for u16 {
    fn sample(self) -> u32 {
        // Match image's RGBA8 conversion before averaging, not after.
        (u32::from(self) + 128) / 257
    }
}

// Match image::imageops::thumbnail's rounded RGB averages on 8-bit samples.
// Keep both f32 endpoints per block: the right edge need not be exactly
// the next left edge. Defer empty (interpolated) or huge boxes to image.
fn thumbnail_packed<const CHANNELS: usize, P: image::Pixel + 'static>(
    frame: &image::ImageBuffer<P, Vec<P::Subpixel>>,
    width: u32,
    height: u32,
) -> Option<image::RgbImage>
where
    P::Subpixel: ThumbnailChannel,
{
    let (w, h) = frame.dimensions();
    if CHANNELS == 0 || CHANNELS != usize::from(P::CHANNEL_COUNT) {
        return None;
    }
    if width == 0 || height == 0 || width > w || height > h {
        return None;
    }
    let span = |i: u32, scale: f32, limit: u32| {
        let start = i as f32 * scale;
        let lo = (start.ceil() as u32).min(limit.saturating_sub(1));
        let hi = ((start + scale).ceil() as u32).min(limit);
        (lo < hi).then_some(lo as usize..hi as usize)
    };
    let x_scale = w as f32 / width as f32;
    let y_scale = h as f32 / height as f32;
    let mut columns = Vec::with_capacity(width as usize);
    for x in 0..width {
        columns.push(span(x, x_scale, w)?);
    }
    let pixels = frame.as_raw().as_chunks::<CHANNELS>().0;
    let mut small = image::RgbImage::new(width, height);
    small.set_color_space(frame.color_space()).ok()?;
    for (y, row) in small.rows_mut().enumerate() {
        let rows = span(y as u32, y_scale, h)?;
        for (out, col) in row.zip(&columns) {
            let count = col.len().checked_mul(rows.len())?;
            if count > (u32::MAX / 256) as usize {
                return None;
            }
            let count = count as u32;
            let mut sum = [count / 2; 3];
            for src_y in rows.clone() {
                let base = src_y * w as usize;
                for pixel in &pixels[base + col.start..base + col.end] {
                    sum[0] += pixel[0].sample();
                    if CHANNELS >= 3 {
                        sum[1] += pixel[1].sample();
                        sum[2] += pixel[2].sample();
                    }
                }
            }
            // 1080p and 4K give 4x4 and 8x8 boxes respectively.
            out.0 = if CHANNELS <= 2 {
                // Both L and LA become three copies of the rounded luminance.
                [(sum[0] / count) as u8; 3]
            } else if CHANNELS == 4 && count.is_power_of_two() {
                let shift = count.trailing_zeros();
                sum.map(|v| (v >> shift) as u8)
            } else {
                sum.map(|v| (v / count) as u8)
            };
        }
    }
    Some(small)
}

fn thumbnail_pixels(frame: image::DynamicImage) -> image::RgbImage {
    const THUMB_WIDTH: u32 = 480;
    let scale = (THUMB_WIDTH as f32 / frame.width() as f32).min(1.0);
    let width = ((frame.width() as f32 * scale) as u32).max(1);
    let height = ((frame.height() as f32 * scale) as u32).max(1);
    // A small crop already has the desired pixels. Keep the sampler for
    // extreme heights where adjacent row indices are no longer exact in f32.
    let same = (frame.width(), frame.height()) == (width, height)
        && height <= 1 << f32::MANTISSA_DIGITS;
    if same
        && matches!(
            frame,
            image::DynamicImage::ImageRgb8(_)
                | image::DynamicImage::ImageLuma8(_)
                | image::DynamicImage::ImageLumaA8(_)
        )
    {
        return frame.into_rgb8();
    }
    if !same {
        // The sampler averages channels independently. JPEG drops alpha,
        // so include even fully transparent pixels' RGB without weighting.
        let small = match &frame {
            image::DynamicImage::ImageRgb8(rgb) => thumbnail_packed::<3, _>(rgb, width, height),
            // For a tiny strip, keep the old sampler if its RGBA result
            // would take less space than the column ranges.
            image::DynamicImage::ImageLuma8(gray) if height >= 4 => {
                thumbnail_packed::<1, _>(gray, width, height)
            }
            image::DynamicImage::ImageLumaA8(gray) if height >= 4 => {
                thumbnail_packed::<2, _>(gray, width, height)
            }
            image::DynamicImage::ImageRgba8(rgba) if height >= 4 => {
                thumbnail_packed::<4, _>(rgba, width, height)
            }
            image::DynamicImage::ImageLuma16(gray) if height >= 4 => {
                thumbnail_packed::<1, _>(gray, width, height)
            }
            image::DynamicImage::ImageLumaA16(gray) if height >= 4 => {
                thumbnail_packed::<2, _>(gray, width, height)
            }
            image::DynamicImage::ImageRgb16(rgb) if height >= 4 => {
                thumbnail_packed::<3, _>(rgb, width, height)
            }
            image::DynamicImage::ImageRgba16(rgba) if height >= 4 => {
                thumbnail_packed::<4, _>(rgba, width, height)
            }
            _ => None,
        };
        if let Some(small) = small {
            return small;
        }
    }
    let frame = frame.into_rgba8();
    let small = if same {
        frame
    } else {
        image::imageops::thumbnail(&frame, width, height)
    };
    image::DynamicImage::ImageRgba8(small).to_rgb8()
}

// The animation iterator keeps a full previous frame for disposal. A
// History tile needs only the first frame over a transparent black canvas.
// Clear hidden palette colors before JPEG sampling drops the alpha channel.
fn first_gif_frame(path: &std::path::Path) -> anyhow::Result<RgbaImage> {
    let file = std::io::BufReader::new(std::fs::File::open(path)?);
    let decoder = image::codecs::gif::GifDecoder::new(file)?;
    let mut first = image::DynamicImage::from_decoder(decoder)?.into_rgba8();
    for pixel in first.as_mut().as_chunks_mut::<4>().0 {
        if pixel[3] == 0 {
            *pixel = [0; 4];
        }
    }
    Ok(first)
}

fn png_rows_thumbnail(source: &mut (impl std::io::BufRead + std::io::Seek)) -> Option<image::RgbImage> {
    use png::{BitDepth, ColorType};
    let mut limits = image::Limits::default();
    let mut decoder = png::Decoder::new_with_limits(
        source,
        png::Limits {
            bytes: usize::try_from(limits.max_alloc?).ok()?,
        },
    );
    decoder.set_ignore_text_chunk(false);
    decoder.set_transformations(png::Transformations::EXPAND);
    let header = decoder.read_header_info().ok()?;
    let (width, height) = (header.width, header.height);
    let (kind, channels) = match header.color_type {
        ColorType::Rgb => (image::ColorType::Rgb8, 3),
        ColorType::Rgba => (image::ColorType::Rgba8, 4),
        _ => return None,
    };
    if header.interlaced || header.bit_depth != BitDepth::Eight || width <= 480
        || u64::from(width).checked_mul(u64::from(height))?.checked_mul(channels)? < 8 * 1024 * 1024
    {
        return None;
    }
    limits.reserve_buffer(width, height, kind).ok()?;
    let mut decoder = decoder.read_info().ok()?;
    let info = decoder.info();
    if info.animation_control.is_some() || info.frame_control.is_some() || info.trns.is_some()
        || info.icc_profile.is_some() || info.coding_independent_code_points.is_some()
        || info.gama_chunk.is_some() || info.chrm_chunk.is_some()
        || info.exif_metadata.is_some() || info.sbit.is_some()
        || info.mastering_display_color_volume.is_some() || info.content_light_level.is_some()
        || decoder.output_color_type() != (info.color_type, BitDepth::Eight)
    {
        return None;
    }
    match channels {
        3 => thumbnail_png_rows_pixels::<3>(&mut decoder, width, height),
        _ => thumbnail_png_rows_pixels::<4>(&mut decoder, width, height),
    }
}

// Use the same non-interpolated box endpoints and rounded component means
// as thumbnail_packed, but retain only the last decoded row across overlaps.
fn thumbnail_png_rows_pixels<const CHANNELS: usize>(
    decoder: &mut png::Reader<impl std::io::BufRead + std::io::Seek>,
    width: u32,
    height: u32,
) -> Option<image::RgbImage> {
    const THUMB_WIDTH: u32 = 480;
    let scale = (THUMB_WIDTH as f32 / width as f32).min(1.0);
    let w = ((width as f32 * scale) as u32).max(1);
    let h = ((height as f32 * scale) as u32).max(1);
    if h < 4 || h > height || w > width {
        return None;
    }
    let span = |i: u32, factor: f32, limit: u32| {
        let start = i as f32 * factor;
        let lo = (start.ceil() as u32).min(limit.saturating_sub(1));
        let hi = ((start + factor).ceil() as u32).min(limit);
        (lo < hi).then_some(lo as usize..hi as usize)
    };
    let x_scale = width as f32 / w as f32;
    let y_scale = height as f32 / h as f32;
    let columns = (0..w)
        .map(|x| span(x, x_scale, width))
        .collect::<Option<Vec<_>>>()?;
    let mut row_sums = vec![[0u32; 3]; columns.len()];
    let mut totals = vec![[0u32; 3]; columns.len()];
    let mut small = image::RgbImage::new(w, h);
    let mut read = 0;
    for (out_y, out) in small.rows_mut().enumerate() {
        let rows = span(out_y as u32, y_scale, height)?;
        if rows.start > read || rows.start + 1 < read {
            return None;
        }
        let row_count = rows.len();
        if columns.iter().any(|c| c.len().saturating_mul(row_count) > u32::MAX as usize / 256) {
            return None;
        }
        totals.fill([0; 3]);
        for y in rows {
            if y == read {
                let pixels = decoder.next_row().ok()??;
                let data = pixels.data().as_chunks::<CHANNELS>().0;
                if data.len() != width as usize {
                    return None;
                }
                for (out, col) in row_sums.iter_mut().zip(&columns) {
                    let mut sum = [0; 3];
                    for pixel in &data[col.clone()] {
                        sum[0] += u32::from(pixel[0]);
                        sum[1] += u32::from(pixel[1]);
                        sum[2] += u32::from(pixel[2]);
                    }
                    *out = sum;
                }
                read += 1;
            }
            for (bucket, sum) in totals.iter_mut().zip(&row_sums) {
                bucket[0] += sum[0];
                bucket[1] += sum[1];
                bucket[2] += sum[2];
            }
        }
        for ((target, col), sum) in out.zip(&columns).zip(&totals) {
            let count = (row_count * col.len()) as u32;
            target.0 = sum.map(|v| ((v + count / 2) / count) as u8);
        }
    }
    // Consume the same IDAT tail as next_frame; don't parse later metadata
    // chunks the old decoder never read.
    if read != height as usize || decoder.next_row().ok()?.is_some() {
        return None;
    }
    Some(small)
}

fn thumbnail_png(path: &std::path::Path) -> anyhow::Result<image::RgbImage> {
    use std::io::Seek;
    let mut source = std::io::BufReader::new(std::fs::File::open(path)?);
    if let Some(thumbnail) = png_rows_thumbnail(&mut source) {
        return Ok(thumbnail);
    }
    // Unsupported formats and failed decodes keep the old output/error and
    // are replayed from the same held source rather than reopening the path.
    source.rewind()?;
    let frame = image::ImageReader::with_format(source, image::ImageFormat::Png).decode()?;
    Ok(thumbnail_pixels(frame))
}

fn thumbnail_dir() -> Option<PathBuf> {
    app_cache_dir().map(|dir| dir.join("thumbs"))
}

// where the thumbnail of a capture is kept as long as the file stays as it is now
pub(super) fn thumbnail_of(capture: &std::path::Path) -> Option<PathBuf> {
    let capture = std::fs::canonicalize(capture).ok()?;
    let meta = std::fs::metadata(&capture).ok()?;
    Some(thumbnail_path(&thumbnail_dir()?, &capture, &meta))
}

// captures also go away or change outside capscr, which leaves their thumbnails behind.
// the grid shows this many at most and makes again what it misses
pub fn trim_thumbnails() {
    if let Some(dir) = thumbnail_dir() {
        keep_newest_files(&dir, GRID_LIMIT);
    }
}

fn keep_newest_files(dir: &std::path::Path, count: usize) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<_> = entries
        .flatten()
        .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.path())))
        .collect();
    files.sort_unstable_by(|a, b| b.cmp(a));
    for (_, path) in files.iter().skip(count) {
        let _ = std::fs::remove_file(path);
    }
}

fn thumbnail_path(
    cache_dir: &std::path::Path,
    path: &std::path::Path,
    meta: &std::fs::Metadata,
) -> PathBuf {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    path.hash(&mut hasher);
    meta.len().hash(&mut hasher);
    if let Ok(modified) = meta.modified() {
        if let Ok(age) = modified.duration_since(std::time::UNIX_EPOCH) {
            age.hash(&mut hasher);
        }
    }
    cache_dir.join(format!("{:016x}.jpg", hasher.finish()))
}

fn thumbnail_for(cache_dir: &std::path::Path, path: &std::path::Path) -> anyhow::Result<PathBuf> {
    let meta = std::fs::metadata(path)?;
    let thumb = thumbnail_path(cache_dir, path, &meta);
    if thumb.exists() {
        return Ok(thumb);
    }
    std::fs::create_dir_all(cache_dir)?;
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let rgb = if ext == "png" && meta.is_file() {
        thumbnail_png(path)?
    } else {
        let frame = if ext == "gif" {
            image::DynamicImage::ImageRgba8(first_gif_frame(path)?)
        } else {
            image::open(path)?
        };
        thumbnail_pixels(frame)
    };
    // atomic-ish: encode to a temp name then rename, so a torn write never
    // caches as a valid thumb
    let staging =
        thumb.with_extension(format!("jpg.{}.tmp", uuid::Uuid::new_v4().as_simple()));
    if let Err(error) = rgb.save_with_format(&staging, image::ImageFormat::Jpeg) {
        let _ = std::fs::remove_file(&staging);
        return Err(error.into());
    }
    if let Err(error) = std::fs::rename(&staging, &thumb) {
        let _ = std::fs::remove_file(&staging);
        return Err(error.into());
    }
    Ok(thumb)
}

#[cfg(test)]
mod history_scan_tests {
    use super::{latest_capture_in, scan_captures, HistoryScan};
    use std::fs;

    #[test]
    fn output_names_shadow_cache_entries_and_late_sidecars_are_resolved() {
        let out = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        fs::write(out.path().join("still.JPG"), b"out").unwrap();
        fs::write(cache.path().join("still.JPG"), b"cached").unwrap();
        fs::create_dir(out.path().join("folder.png")).unwrap();
        fs::write(cache.path().join("folder.png"), b"shadowed").unwrap();
        fs::write(out.path().join("movie.hdr.png"), b"sidecar").unwrap();
        fs::write(cache.path().join("movie.MP4"), b"movie").unwrap();
        fs::write(cache.path().join("notes.txt"), b"ignored").unwrap();

        let scan = || scan_captures(out.path(), Some(cache.path()), HistoryScan::Grid(10));
        let rows = scan();
        assert_eq!(rows.len(), 2);
        let still = rows.iter().find(|r| r.filename == "still.JPG").unwrap();
        assert_eq!(still.size_bytes, 3);
        assert!(!still.has_hdr);
        assert!(rows.iter().any(|r| r.is_mp4 && r.has_hdr));

        let sidecar = cache.path().join("still.hdr.png");
        fs::write(&sidecar, b"later").unwrap();
        let rows = scan();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|r| r.has_hdr));
        fs::remove_file(sidecar).unwrap();
        assert_eq!(scan().iter().filter(|r| r.has_hdr).count(), 1);
    }

    #[test]
    fn missing_empty_and_newly_populated_cache_preserve_hdr_and_shadowing() {
        let out = tempfile::tempdir().unwrap();
        let cache = out.path().join("history");
        fs::write(out.path().join("still.JPG"), b"out").unwrap();
        fs::write(out.path().join("still.hdr.png"), b"sidecar").unwrap();
        fs::create_dir(out.path().join("folder.png")).unwrap();

        let check_still = || {
            let rows = scan_captures(out.path(), Some(&cache), HistoryScan::Grid(1000));
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].filename, "still.JPG");
            assert!(rows[0].has_hdr);
            assert_eq!(rows[0].size_bytes, 3);
            assert_eq!(
                latest_capture_in(out.path(), Some(&cache)).unwrap().path,
                rows[0].path
            );
        };
        check_still();
        fs::create_dir(&cache).unwrap();
        check_still();
        fs::write(cache.join("still.JPG"), b"shadowed").unwrap();
        fs::write(cache.join("folder.png"), b"also shadowed").unwrap();
        check_still();

        fs::write(cache.join("other.GIF"), b"cache").unwrap();
        let rows = scan_captures(out.path(), Some(&cache), HistoryScan::Grid(1000));
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().any(|row| row.is_gif && !row.has_hdr));
    }

    #[test]
    fn cache_only_scan_keeps_mixed_case_formats_and_late_sidecars() {
        let out = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let names = [
            "a.PnG", "b.jPg", "c.JPeG", "d.WeBp", "e.BmP", "f.AvIF", "g.Jxl", "h.GiF", "i.Mp4",
        ];
        for name in names {
            fs::write(cache.path().join(name), b"fixture").unwrap();
        }
        fs::write(cache.path().join("b.hdr.png"), b"hdr").unwrap();
        fs::write(cache.path().join("not.a.PNG2"), b"ignored").unwrap();
        fs::write(cache.path().join("notes"), b"ignored").unwrap();

        let mut rows = scan_captures(out.path(), Some(cache.path()), HistoryScan::Grid(1000));
        rows.sort_by(|a, b| a.filename.cmp(&b.filename));
        assert_eq!(rows.len(), names.len());
        for (row, name) in rows.iter().zip(names) {
            assert_eq!(row.filename, name);
            assert_eq!(row.has_hdr, name == "b.jPg");
            assert_eq!(row.is_gif, name == "h.GiF");
            assert_eq!(row.is_mp4, name == "i.Mp4");
        }
    }

    #[test]
    fn footer_matches_the_grid_even_with_shadowed_files_and_ties() {
        let out = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let latest = || latest_capture_in(out.path(), Some(cache.path()));
        fs::create_dir(out.path().join("shadow.png")).unwrap();
        fs::write(cache.path().join("shadow.png"), b"cache").unwrap();
        fs::write(out.path().join("ignore.hdr.png"), b"sidecar").unwrap();
        fs::write(cache.path().join("notes.txt"), b"notes").unwrap();
        assert!(latest().is_none());

        let stamp = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_750_000_000);
        for id in 0..15 {
            let folder = if id < 3 { out.path() } else { cache.path() };
            fs::File::create(folder.join(format!("frame-{id}.gif")))
                .unwrap()
                .set_modified(stamp)
                .unwrap();
        }
        let first = &scan_captures(out.path(), Some(cache.path()), HistoryScan::Grid(1000))[0];
        let footer = latest().unwrap();
        assert_eq!(footer.path, first.path);
        assert_eq!(footer.filename, first.filename);

        fs::File::create(cache.path().join("new.MP4"))
            .unwrap()
            .set_modified(stamp + std::time::Duration::from_secs(5))
            .unwrap();
        assert_eq!(latest().unwrap().filename, "new.MP4");
    }

    #[test]
    fn footer_skips_newer_sidecars_but_single_row_grid_keeps_hdr() {
        let out = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let path = cache.path().join("still.JPG");
        fs::File::create(&path)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(60))
            .unwrap();
        fs::write(out.path().join("still.hdr.png"), b"hdr").unwrap();
        fs::write(cache.path().join("orphan.hdr.png"), b"hdr").unwrap();
        let grid = scan_captures(out.path(), Some(cache.path()), HistoryScan::Grid(1));
        assert_eq!(grid.len(), 1);
        assert!(grid[0].has_hdr);
        let footer = latest_capture_in(out.path(), Some(cache.path())).unwrap();
        assert_eq!(footer.path, grid[0].path);
        assert_eq!(footer.filename, "still.JPG");
    }

    #[test]
    fn equal_timestamps_keep_earlier_rows_across_repeated_partitions() {
        use std::time::{Duration, UNIX_EPOCH};

        let out = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let stamp = UNIX_EPOCH + Duration::from_secs(1_750_000_000);
        for i in 0..11 {
            let folder = if i < 2 { out.path() } else { cache.path() };
            fs::File::create(folder.join(format!("frame-{i}.gif")))
                .unwrap()
                .set_modified(stamp)
                .unwrap();
        }

        let scan = || scan_captures(out.path(), Some(cache.path()), HistoryScan::Grid(2));
        let rows = scan();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|row| row.is_gif));
        assert!(rows.iter().any(|r| r.filename == "frame-0.gif"));
        assert!(rows.iter().any(|r| r.filename == "frame-1.gif"));

        fs::File::create(cache.path().join("latest.png"))
            .unwrap()
            .set_modified(stamp + Duration::from_secs(5))
            .unwrap();
        let rows = scan();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].filename, "latest.png");
        assert!(matches!(rows[1].filename.as_str(), "frame-0.gif" | "frame-1.gif"));
    }
}

#[cfg(test)]
mod thumbnail_request_tests {
    use super::*;

    #[test]
    fn image_decodes_the_formats_capscr_writes_and_builds_no_other_decoders() {
        use image::ImageFormat::*;
        let frame = image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
            5,
            3,
            image::Rgba([200, 40, 90, 255]),
        ));
        for format in [Png, Jpeg, Gif, WebP, Bmp] {
            let mut bytes = std::io::Cursor::new(Vec::new());
            let encodable = if format == Jpeg {
                image::DynamicImage::ImageRgb8(frame.to_rgb8())
            } else {
                frame.clone()
            };
            encodable.write_to(&mut bytes, format).unwrap();
            let decoded = image::load_from_memory(bytes.get_ref()).unwrap();
            assert_eq!((decoded.width(), decoded.height()), (5, 3), "{format:?}");
        }
        for format in [Tiff, OpenExr, Qoi, Tga, Dds, Hdr, Pnm, Ico, Farbfeld] {
            assert!(
                !format.reading_enabled(),
                "{format:?} decoder is compiled in"
            );
        }
    }

    #[test]
    fn rgb_thumbnail_matches_rgba_sampler_before_jpeg_encoding() {
        // For 483 -> 480, column 159 ends at 162 but column 160 starts
        // at 161. Reusing the previous endpoint would change the result.
        for (width, height) in [(1, 7), (479, 1), (480, 37), (481, 37), (483, 37), (1365, 767)] {
            let frame = image::RgbImage::from_fn(width, height, |x, y| {
                image::Rgb([x as u8, (y * 7) as u8, (x ^ y) as u8])
            });
            let mut frame = image::DynamicImage::ImageRgb8(frame);
            frame.set_color_space(image::metadata::Cicp::DISPLAY_P3).unwrap();
            let expected = image::DynamicImage::ImageRgba8(frame.to_rgba8());
            let actual = thumbnail_pixels(frame);
            assert_eq!(actual.color_space(), expected.color_space());
            assert_eq!(actual, thumbnail_pixels(expected));
        }
    }

    #[test]
    fn grayscale_thumbnails_match_rgba_with_or_without_alpha() {
        for (width, height) in [(1, 7), (479, 1), (480, 37), (481, 3), (483, 37), (1365, 767)] {
            let shade = |x: u32, y: u32| (x ^ (y * 17)) as u8;
            let gray = image::GrayImage::from_fn(width, height, |x, y| image::Luma([shade(x, y)]));
            let alpha = image::GrayAlphaImage::from_fn(width, height, |x, y| {
                image::LumaA([shade(x, y), [0, 1, 127, 255][(x % 4) as usize]])
            });
            for mut frame in [
                image::DynamicImage::ImageLuma8(gray),
                image::DynamicImage::ImageLumaA8(alpha),
            ] {
                frame.set_color_space(image::metadata::Cicp::DISPLAY_P3).unwrap();
                let rgba = frame.to_rgba8();
                let actual = thumbnail_pixels(frame);
                let reference = image::imageops::thumbnail(&rgba, actual.width(), actual.height());
                let expected = image::DynamicImage::ImageRgba8(reference).into_rgb8();
                assert_eq!(actual.color_space(), expected.color_space());
                assert_eq!(actual, expected);
            }
        }
    }

    #[test]
    fn sixteen_bit_thumbnails_round_to_eight_bits_before_averaging() {
        use image::{DynamicImage, ImageBuffer, Luma, LumaA, Rgb, Rgba};

        // Use every 16-bit value and uneven horizontal sampling blocks.
        let (w, h) = (1024, 64);
        let sample = |x: u32, y: u32| (y * w + x) as u16;
        let gray = ImageBuffer::from_fn(w, h, |x, y| Luma([sample(x, y)]));
        let gray_a = ImageBuffer::from_fn(w, h, |x, y| LumaA([sample(x, y), !sample(x, y)]));
        let rgb = ImageBuffer::from_fn(w, h, |x, y| {
            let v = sample(x, y);
            Rgb([v, v.rotate_left(7), !v])
        });
        let rgba = ImageBuffer::from_fn(w, h, |x, y| {
            let v = sample(x, y);
            Rgba([v, v.rotate_left(7), !v, v.wrapping_mul(3)])
        });

        for mut frame in [
            DynamicImage::ImageLuma16(gray),
            DynamicImage::ImageLumaA16(gray_a),
            DynamicImage::ImageRgb16(rgb),
            DynamicImage::ImageRgba16(rgba),
        ] {
            frame.set_color_space(image::metadata::Cicp::DISPLAY_P3).unwrap();
            let reference = image::imageops::thumbnail(&frame.to_rgba8(), 480, 30);
            let expected = DynamicImage::ImageRgba8(reference).into_rgb8();
            let actual = thumbnail_pixels(frame);
            assert_eq!(actual.color_space(), expected.color_space());
            assert_eq!(actual, expected);
        }
    }

    #[test]
    fn packed_rgba_matches_image_even_for_fully_transparent_colors() {
        for (width, height) in [(481, 37), (483, 37), (1365, 767), (1929, 41)] {
            let frame = RgbaImage::from_fn(width, height, |x, y| {
                let alpha = [0, 1, 38, 127, 254, 255][(x % 6) as usize];
                image::Rgba([x as u8, (y * 7) as u8, (x ^ y) as u8, alpha])
            });
            let expected = image::imageops::thumbnail(&frame, 480, 36);
            let expected = image::DynamicImage::ImageRgba8(expected).to_rgb8();
            assert_eq!(thumbnail_packed::<4, _>(&frame, 480, 36).unwrap(), expected);
        }
    }

    #[test]
    fn packed_sampler_defers_interpolation_and_empty_images() {
        let small = image::RgbImage::new(1, 1);
        assert!(thumbnail_packed::<4, _>(&small, 1, 1).is_none());
        assert!(thumbnail_packed::<3, _>(&small, 0, 1).is_none());
        assert!(thumbnail_packed::<3, _>(&small, 2, 1).is_none());
        assert!(thumbnail_packed::<3, _>(&small, 1, 2).is_none());
        assert!(thumbnail_packed::<3, _>(&image::RgbImage::new(0, 0), 1, 1).is_none());
    }

    #[test]
    fn gif_thumbnail_uses_the_first_frame_over_transparent_black() {
        use image::AnimationDecoder;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("offset.gif");
        {
            let file = std::fs::File::create(&path).unwrap();
            let palette = [255, 0, 0, 20, 40, 60];
            let mut encoder = gif::Encoder::new(file, 5, 3, &palette).unwrap();
            for indices in [[0, 1, 0], [1, 1, 1]] {
                encoder
                    .write_frame(&gif::Frame {
                        width: 3,
                        height: 1,
                        left: 1,
                        top: 1,
                        transparent: Some(0),
                        buffer: std::borrow::Cow::Borrowed(&indices),
                        ..Default::default()
                    })
                    .unwrap();
            }
            encoder.into_inner().unwrap();
        }
        let file = std::io::BufReader::new(std::fs::File::open(&path).unwrap());
        let decoder = image::codecs::gif::GifDecoder::new(file).unwrap();
        let expected = decoder.into_frames().next().unwrap().unwrap().into_buffer();
        let first = first_gif_frame(&path).unwrap();
        assert_eq!(first, expected);
        assert_eq!(first.get_pixel(1, 1).0, [0; 4]);
        assert_eq!(first.get_pixel(2, 1).0, [20, 40, 60, 255]);
    }

    #[test]
    fn small_crop_thumbnail_matches_rgba_sampler_at_cutoff() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("thumbs");
        let expected = dir.path().join("expected.jpg");
        for width in [1, 479, 480, 481] {
            let path = dir.path().join(format!("{width}.png"));
            let crop = RgbaImage::from_fn(width, 37, |x, y| {
                image::Rgba([x as u8, (y * 7) as u8, 201, (x ^ y) as u8])
            });
            crop.save(&path).unwrap();
            let size = if width > 480 { (480, 36) } else { (width, 37) };
            let sampled = image::imageops::thumbnail(&crop, size.0, size.1);
            image::DynamicImage::ImageRgba8(sampled)
                .to_rgb8()
                .save(&expected)
                .unwrap();

            let thumbnail = thumbnail_for(&cache, &path).unwrap();
            assert_eq!(
                std::fs::read(thumbnail).unwrap(),
                std::fs::read(&expected).unwrap()
            );
        }
    }

    #[test]
    fn only_the_newest_thumbnails_are_kept() {
        let dir = tempfile::tempdir().unwrap();
        for age in [3, 0, 2, 4, 1] {
            let modified = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1000 - age);
            std::fs::File::create(dir.path().join(format!("{age}.jpg")))
                .unwrap()
                .set_modified(modified)
                .unwrap();
        }
        let left = |count| {
            keep_newest_files(dir.path(), count);
            let entries = std::fs::read_dir(dir.path()).unwrap().flatten();
            let mut names: Vec<_> = entries.map(|entry| entry.file_name()).collect();
            names.sort();
            names
        };
        assert_eq!(left(5).len(), 5);
        assert_eq!(left(3), ["0.jpg", "1.jpg", "2.jpg"]);
        keep_newest_files(&dir.path().join("missing"), 3);
    }

    #[tokio::test]
    async fn same_path_reuses_the_active_thumbnail_job() {
        let state = AppState::new(Config::default());
        let path = std::path::Path::new("same-capture.png");

        let (owner, first) = claim_thumbnail_job(&state, path);
        let (duplicate_owner, second) = claim_thumbnail_job(&state, path);

        assert!(duplicate_owner.is_none());
        owner
            .expect("first request owns the job")
            .send(Some(Ok("cached-thumbnail.jpg".to_string())))
            .expect("publish result");
        assert_eq!(
            await_thumbnail(first).await.expect("first result"),
            "cached-thumbnail.jpg"
        );
        assert_eq!(
            await_thumbnail(second).await.expect("second result"),
            "cached-thumbnail.jpg"
        );
        assert_eq!(state.thumbnail_decode_gate.available_permits(), 2);
    }
}
