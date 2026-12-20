// HDR-preserving PNG writer. Emits a 16-bit-per-channel RGBA PNG with a
// `cICP` chunk that declares the file as BT.2020 + PQ + full-range, so HDR-
// capable viewers (Photos, Edge, irfanView w/ libpng>=1.6.39) display it as
// real HDR.
//
// PNG spec for cICP (added in PNG 3rd edition, 2024): a 4-byte payload
// (colour-primaries, transfer-characteristics, matrix-coefficients,
// video-full-range-flag). Values mirror H.273 codepoints. cICP must appear
// BEFORE IDAT, so we add it via `Writer::write_chunk` between header and
// image data.
//
// scope: HDR10 source (packed R10G10B10A2 PQ from DXGI or PipeWire).
// ScRgb (float linear) would need a per-pixel matrix + PQ-encode pass before
// quantising to u16; until then those sources take the tonemapped SDR path.

use anyhow::{anyhow, Context, Result};
use png::chunk::ChunkType;
use std::fs::{self, File, OpenOptions};
use std::io::{BufReader, BufWriter, Read, Seek, Write};
use std::path::{Path, PathBuf};

use super::hdr::HdrFormat;

#[derive(Debug)]
pub struct HdrBitmap {
    pub width: u32,
    pub height: u32,
    pub format: HdrFormat,
    /// raw bytes straight from the capture source. Layout depends on `format`:
    /// - `Hdr10`: packed R10G10B10A2 little-endian u32 words (r bits 0-9,
    ///   g 10-19, b 20-29, a 30-31), 4 bytes per pixel — DXGI
    ///   R10G10B10A2_UNORM and pipewire xBGR/ABGR_210LE share this layout.
    /// - `ScRgb`: R16G16B16A16 half-float, 8 bytes per pixel, little-endian.
    /// - `Sdr`:   should never reach this struct — caller drops it.
    pub data: Vec<u8>,
}

impl HdrBitmap {
    pub fn pixel_count(&self) -> u64 {
        (self.width as u64).saturating_mul(self.height as u64)
    }
}

/// HDR PNG output transfer characteristic. PQ is the source-native HDR10
/// format; HLG is transcoded by decoding PQ to linear nits then applying
/// the HLG OETF per BT.2100.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HdrTransfer {
    Pq,
    Hlg,
}

/// write `bitmap` to `path` as a 16-bit RGBA PNG with a `cICP` chunk.
/// currently only `HdrFormat::Hdr10` is fully supported as a source format;
/// the output transfer can be PQ (passthrough) or HLG (transcoded). other
/// source formats still return explanatory errors so the caller can fall
/// back to the SDR-only path without surprises.
pub fn encode_hdr_png(path: &Path, bitmap: &HdrBitmap, transfer: HdrTransfer) -> Result<()> {
    match bitmap.format {
        HdrFormat::Hdr10 => write_hdr_atomically(
            path,
            |output| match transfer {
                HdrTransfer::Pq => encode_hdr10_png(output, bitmap),
                HdrTransfer::Hlg => encode_hdr10_as_hlg_png(output, bitmap),
            },
            |from, to| fs::rename(from, to),
        ),
        HdrFormat::ScRgb => Err(anyhow!(
            "scRGB HDR encoding not supported (needs matrix + PQ pass); falling back to SDR"
        )),
        HdrFormat::Sdr => Err(anyhow!(
            "encode_hdr_png called with SDR bitmap — programmer error"
        )),
    }
}

// Keep the target unchanged until a complete PNG has been flushed under a
// sibling name. A guard cleans up a failed encode or replacement attempt.
struct StagedHdrFile {
    path: PathBuf,
    committed: bool,
}

impl Drop for StagedHdrFile {
    fn drop(&mut self) {
        if !self.committed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn write_hdr_atomically(
    dest: &Path,
    encode: impl FnOnce(&mut BufWriter<File>) -> Result<()>,
    replace: impl FnOnce(&Path, &Path) -> std::io::Result<()>,
) -> Result<()> {
    let path = dest.with_file_name(format!(
        ".capscr-hdr-{}.tmp",
        uuid::Uuid::new_v4().as_simple()
    ));
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .context("couldn't stage HDR sidecar")?;
    let mut staged = StagedHdrFile {
        path,
        committed: false,
    };
    {
        let mut output = BufWriter::new(file);
        encode(&mut output)?;
        output.flush().context("couldn't flush HDR sidecar")?;
    } // Close the handle before replacement, including on Windows.
    replace(&staged.path, dest).context("couldn't replace HDR sidecar")?;
    staged.committed = true;
    Ok(())
}

#[allow(clippy::uninit_vec)]
// expand one packed R10G10B10A2 word into full-range 16-bit channels.
// (v << 6) | (v >> 4) replicates the top bits so 0 maps to 0 and 1023 to
// 65535 exactly; the 2-bit alpha spreads the same way
pub(crate) fn unpack_rgb10a2(word: u32) -> [u16; 4] {
    let widen = |v: u32| ((v << 6) | (v >> 4)) as u16;
    let alpha = ((word >> 30) & 0x3) as u16;
    [
        widen(word & 0x3FF),
        widen((word >> 10) & 0x3FF),
        widen((word >> 20) & 0x3FF),
        alpha * 21845,
    ]
}

fn packed_hdr10_words(bitmap: &HdrBitmap) -> Result<impl Iterator<Item = u32> + '_> {
    let pixel_count = bitmap.pixel_count();
    let expected_bytes = pixel_count
        .checked_mul(4)
        .ok_or_else(|| anyhow!("hdr10 dimensions overflow byte count"))?;
    if (bitmap.data.len() as u64) < expected_bytes {
        return Err(anyhow!(
            "hdr10 source buffer too small: have {}, need {}",
            bitmap.data.len(),
            expected_bytes
        ));
    }
    Ok(bitmap.data[..expected_bytes as usize]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])))
}

fn encode_hdr10_png(output: &mut impl Write, bitmap: &HdrBitmap) -> Result<()> {
    // BT.2020 (9), PQ (16), identity matrix (0), full range (1).
    write_hdr10_rows(output, bitmap, [9, 16, 0, 1], unpack_rgb10a2)
}

fn write_hdr10_rows(
    output: &mut impl Write,
    bitmap: &HdrBitmap,
    cicp: [u8; 4],
    expand: impl Fn(u32) -> [u16; 4],
) -> Result<()> {
    let mut words = packed_hdr10_words(bitmap)?;
    let mut enc = png::Encoder::new(output, bitmap.width, bitmap.height);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Sixteen);
    let mut writer = enc.write_header()?;
    writer.write_chunk(ChunkType(*b"cICP"), &cicp)?;

    // Stream big-endian RGBA16 rows instead of retaining the expanded
    // image (66 MB at 4K) and the compressed payload at the same time.
    let chunk_size = (bitmap.pixel_count() * 8).clamp(4 * 1024, 64 * 1024) as usize;
    let mut stream = writer.stream_writer_with_size(chunk_size)?;
    let mut row = vec![[0u8; 2]; bitmap.width as usize * 4];
    for _ in 0..bitmap.height {
        for (pixel, word) in row.as_chunks_mut::<4>().0.iter_mut().zip(&mut words) {
            *pixel = expand(word).map(u16::to_be_bytes);
        }
        stream.write_all(row.as_flattened())?;
    }
    stream.finish()?;
    writer.finish()?;
    Ok(())
}

// transcode HDR10 (PQ-encoded BT.2020) to HLG-encoded BT.2020 16-bit PNG.
// pipeline per pixel channel:
//   1. PQ EOTF: decode the source u16 (normalised 0..1) back to linear nits
//      in [0, 10000]
//   2. normalise: divide by HLG nominal peak (1000 nits) so 1.0 maps to the
//      reference HDR white
//   3. HLG OETF: encode linear E -> non-linear E' per BT.2100 / ARIB STD-B67
//   4. quantise back to u16, write 16-bit RGBA PNG, attach cICP 9/18/0/1
fn encode_hdr10_as_hlg_png(output: &mut impl Write, bitmap: &HdrBitmap) -> Result<()> {
    // HDR10 has exactly 1024 channel codes. Widen each code with the same
    // bit replication as the PQ writer before applying the transfer function.
    let pq_to_hlg: [u16; 1024] = std::array::from_fn(|level| {
        let expanded = unpack_rgb10a2(level as u32)[0];
        let pq_norm = f32::from(expanded) / 65535.0;
        let nits = pq_eotf_to_nits(pq_norm);
        // normalise to HLG nominal peak. BT.2100 uses 1000 nits as the
        // reference white for HLG; values above are theoretically allowed
        // but capped here at 1.0 since HLG OETF is only defined on [0, 1]
        let linear = (nits / 1000.0).clamp(0.0, 1.0);
        let hlg_norm = hlg_oetf(linear);
        (hlg_norm * 65535.0).round().clamp(0.0, 65535.0) as u16
    });

    // BT.2020 (9), HLG / ARIB STD-B67 (18), identity matrix (0), full range (1).
    write_hdr10_rows(output, bitmap, [9, 18, 0, 1], |word| {
        let [r, g, b] = [0, 10, 20].map(|shift| pq_to_hlg[((word >> shift) & 0x3ff) as usize]);
        [r, g, b, unpack_rgb10a2(word)[3]]
    })
}

// SMPTE ST 2084 / BT.2100 PQ EOTF (decode). takes a normalised 0..1 input
// and returns absolute luminance in nits, range [0, 10000].
fn pq_eotf_to_nits(pq_norm: f32) -> f32 {
    let m1 = 2610.0 / 16384.0;
    let m2 = (2523.0 / 4096.0) * 128.0;
    let c1 = 3424.0 / 4096.0;
    let c2 = (2413.0 / 4096.0) * 32.0;
    let c3 = (2392.0 / 4096.0) * 32.0;
    if pq_norm <= 0.0 {
        return 0.0;
    }
    let e_p = pq_norm.powf(1.0 / m2);
    let num = (e_p - c1).max(0.0);
    let den = c2 - c3 * e_p;
    if den <= 0.0 {
        return 10000.0;
    }
    let y = (num / den).powf(1.0 / m1);
    10000.0 * y.clamp(0.0, 1.0)
}

// BT.2100 HLG OETF (ARIB STD-B67). input E in [0, 1], output E' in [0, 1].
// constants per BT.2100 Table 5: a = 0.17883277, b = 0.28466892, c = 0.55991073.
// the trailing digit is rounded by f32 (~7 significant decimal digits) so the
// grouped-by-three underscored form below is bit-exact equivalent.
fn hlg_oetf(e: f32) -> f32 {
    let a = 0.178_832_77_f32;
    let b = 0.284_668_92_f32;
    let c = 0.559_910_7_f32;
    if e <= 1.0 / 12.0 {
        (3.0 * e).max(0.0).sqrt()
    } else {
        a * (12.0 * e - b).ln() + c
    }
}

/// probe a PNG for a `cICP` chunk that signals HDR. Used by the editor to
/// detect HDR captures it shouldn't quietly downgrade to SDR on save.
pub fn read_cicp(path: &Path) -> Option<CicpInfo> {
    // The editor probes both the base image and its possible HDR sidecar
    // before loading the pixels. A short prefix covers the usual IHDR and
    // cICP or IDAT headers, even on a multi-megabyte capture.
    parse_cicp(BufReader::new(File::open(path).ok()?))
}

// colour primaries, transfer, matrix and full-range flag, in chunk order
#[derive(Debug, Clone, Copy)]
pub struct CicpInfo(pub [u8; 4]);

impl CicpInfo {
    pub fn is_hdr(&self) -> bool {
        // PQ (16) and HLG (18) are HDR transfers. Most other values are SDR.
        matches!(self.0[1], 16 | 18)
    }
}

fn parse_cicp(mut reader: impl Read + Seek) -> Option<CicpInfo> {
    let mut header = [0; 8];
    reader.read_exact(&mut header).ok()?;
    if &header != b"\x89PNG\r\n\x1a\n" {
        return None;
    }
    loop {
        reader.read_exact(&mut header).ok()?;
        let len = i64::from(u32::from_be_bytes(header[..4].try_into().ok()?));
        match &header[4..] {
            b"IDAT" | b"IEND" => return None,
            b"cICP" => {
                if len < 4 {
                    return None;
                }
                let mut tag = [0; 4];
                reader.read_exact(&mut tag).ok()?;
                // As before, accept extra payload but require the whole
                // chunk, including the CRC. Seeking alone can pass EOF.
                reader.seek_relative(len - 4).ok()?;
                reader.read_exact(&mut [0; 4]).ok()?;
                return Some(CicpInfo(tag));
            }
            _ => reader.seek_relative(len + 4).ok()?, // payload + CRC
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_sidecar_encode_keeps_existing_target_and_cleans_stage() {
        let temp = tempfile::tempdir().unwrap();
        let dest = temp.path().join("frame.hdr.png");
        fs::write(&dest, b"prior HDR").unwrap();

        let error = write_hdr_atomically(
            &dest,
            |output| {
                output.write_all(b"partial output")?;
                output.flush()?;
                assert_eq!(fs::read(&dest)?, b"prior HDR");
                assert_eq!(fs::read_dir(temp.path())?.count(), 2);
                anyhow::bail!("mock partial encode");
            },
            |_, _| panic!("must not replace HDR sidecar after encoding fails"),
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "mock partial encode");
        assert_eq!(fs::read(&dest).unwrap(), b"prior HDR");
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 1);
    }

    #[test]
    fn partial_sidecar_encode_does_not_create_target() {
        let temp = tempfile::tempdir().unwrap();
        let dest = temp.path().join("frame.hdr.png");
        assert!(write_hdr_atomically(
            &dest,
            |output| {
                output.write_all(b"partial output")?;
                anyhow::bail!("mock partial encode");
            },
            |from, to| fs::rename(from, to),
        )
        .is_err());
        assert!(!dest.exists());
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 0);
    }

    #[test]
    fn complete_sidecar_replaces_old_target_only_after_flush() {
        let temp = tempfile::tempdir().unwrap();
        let dest = temp.path().join("frame.hdr.png");
        fs::write(&dest, b"prior HDR").unwrap();
        write_hdr_atomically(
            &dest,
            |output| {
                output.write_all(b"complete HDR")?;
                assert_eq!(fs::read(&dest)?, b"prior HDR");
                Ok(())
            },
            |from, to| {
                assert_eq!(from.parent(), to.parent());
                assert_eq!(fs::read(from)?, b"complete HDR");
                fs::rename(from, to)
            },
        )
        .unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"complete HDR");
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 1);
    }

    #[test]
    fn failed_sidecar_replace_keeps_old_target_and_cleans_stage() {
        let temp = tempfile::tempdir().unwrap();
        let dest = temp.path().join("frame.hdr.png");
        fs::write(&dest, b"prior HDR").unwrap();
        let error = write_hdr_atomically(
            &dest,
            |output| Ok(output.write_all(b"complete HDR")?),
            |from, _| {
                assert_eq!(fs::read(from)?, b"complete HDR");
                Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
            },
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "couldn't replace HDR sidecar");
        assert_eq!(fs::read(&dest).unwrap(), b"prior HDR");
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 1);
    }

    #[test]
    fn cicp_probe_stops_at_image_data() {
        let png = b"\x89PNG\r\n\x1a\n\0\0\0\x04IDATdata____\0\0\0\x04cICP\x09\x10\0\x01____";
        let mut reader = std::io::Cursor::new(png);
        assert!(parse_cicp(&mut reader).is_none());
        assert_eq!(reader.position(), 16);
    }

    #[test]
    fn cicp_probe_requires_a_complete_chunk() {
        // Skip an ancillary chunk, then allow an extra byte in the cICP
        // payload. The four placeholders after each payload stand in for CRCs.
        let png = b"\x89PNG\r\n\x1a\n\0\0\0\x01teXtA____\0\0\0\x05cICP\x09\x12\0\x01B____";
        for end in 0..png.len() {
            assert!(parse_cicp(std::io::Cursor::new(&png[..end])).is_none());
        }
        let info = parse_cicp(std::io::Cursor::new(png)).unwrap();
        assert_eq!(info.0, [9, 18, 0, 1]);
    }

    #[test]
    fn unpack_widens_full_range() {
        assert_eq!(unpack_rgb10a2(0), [0, 0, 0, 0]);
        // r=1023, g=512, b=1, a=3
        let word = 1023 | (512 << 10) | (1 << 20) | (3u32 << 30);
        let [r, g, b, a] = unpack_rgb10a2(word);
        assert_eq!(r, 65535);
        assert_eq!(g, (512 << 6) | (512 >> 4));
        assert_eq!(b, 64);
        assert_eq!(a, 65535);
    }

    #[test]
    fn cicp_chunk_roundtrips() {
        let tmp = std::env::temp_dir().join("capscr-hdr-test.png");
        let bitmap = HdrBitmap {
            width: 2,
            height: 2,
            format: HdrFormat::Hdr10,
            data: vec![0u8; 16], // 4 pixels × 4 packed bytes
        };
        encode_hdr_png(&tmp, &bitmap, HdrTransfer::Pq).unwrap();
        let info = read_cicp(&tmp).expect("cICP chunk should be present");
        assert_eq!(info.0, [9, 16, 0, 1]);
        assert!(info.is_hdr());
        let _ = std::fs::remove_file(tmp);
    }

    #[test]
    fn pq_stream_preserves_rows_and_alpha_across_chunks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rows.png");
        let (width, height) = (257, 129);
        // Uneven row width and varying channels span multiple IDAT chunks.
        let word = |i: u32| i.wrapping_mul(0x9E37_79B9).rotate_left(i % 32);
        let mut data: Vec<u8> = (0..width * height)
            .flat_map(|i| word(i).to_le_bytes())
            .collect();
        data.extend_from_slice(b"trailing bytes");
        let bitmap = HdrBitmap {
            width,
            height,
            format: HdrFormat::Hdr10,
            data,
        };
        encode_hdr_png(&path, &bitmap, HdrTransfer::Pq).unwrap();

        let decoded = image::open(&path).unwrap().into_rgba16();
        assert_eq!(decoded.dimensions(), (width, height));
        for (i, pixel) in decoded.pixels().enumerate() {
            assert_eq!(pixel.0, unpack_rgb10a2(word(i as u32)));
        }
    }

    #[test]
    fn incomplete_rows_are_rejected_before_opening_the_sidecar() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("existing.png");
        std::fs::write(&path, b"existing").unwrap();
        let bitmap = HdrBitmap {
            width: 3,
            height: 2,
            format: HdrFormat::Hdr10,
            data: vec![0; 23],
        };
        for transfer in [HdrTransfer::Pq, HdrTransfer::Hlg] {
            assert!(encode_hdr_png(&path, &bitmap, transfer).is_err());
            assert_eq!(std::fs::read(&path).unwrap(), b"existing");
        }
    }

    #[test]
    fn hlg_output_writes_cicp_9_18() {
        let tmp = std::env::temp_dir().join("capscr-hlg-test.png");
        let word = |v: u32| v | ((1023 - v) << 10) | ((v ^ 0x155) << 20) | ((v & 3) << 30);
        let bitmap = HdrBitmap {
            width: 1024,
            height: 1,
            format: HdrFormat::Hdr10,
            data: (0..1024).flat_map(|v| word(v).to_le_bytes()).collect(),
        };
        encode_hdr_png(&tmp, &bitmap, HdrTransfer::Hlg).unwrap();
        let info = read_cicp(&tmp).expect("cICP chunk should be present");
        assert_eq!(info.0, [9, 18, 0, 1]);
        assert!(info.is_hdr());

        let decoded = image::open(&tmp).unwrap().into_rgba16();
        let hlg = |pq: u16| {
            let nits = pq_eotf_to_nits(f32::from(pq) / 65535.0);
            let linear = (nits / 1000.0).clamp(0.0, 1.0);
            (hlg_oetf(linear) * 65535.0).round() as u16
        };
        for level in 0..1024 {
            let [r, g, b, a] = unpack_rgb10a2(word(level));
            assert_eq!(decoded.get_pixel(level, 0).0, [hlg(r), hlg(g), hlg(b), a]);
        }
        let _ = std::fs::remove_file(tmp);
    }

    // no HDR capture source runs in CI, so this synthetic gradient stands in
    // for a DXGI or PipeWire frame and proves the pipeline
    // from raw HDR10 bytes through tonemapping and the cICP-preserving
    // encoder on every platform
    #[test]
    fn synthetic_hdr10_pipeline_tonemaps_and_roundtrips_cicp() {
        use crate::capture::tonemapping::{hdr10_to_sdr_bt2390, TonemapParams};

        // 4x1 PQ gradient in packed 10-bit: black, ~mid gray, bright
        // highlight, PQ peak, opaque alpha
        let pq_levels = [0u32, 517, 778, 1023];
        let mut data = Vec::new();
        for level in pq_levels {
            let word = level | (level << 10) | (level << 20) | (3 << 30);
            data.extend_from_slice(&word.to_le_bytes());
        }
        let bitmap = HdrBitmap {
            width: 4,
            height: 1,
            format: HdrFormat::Hdr10,
            data,
        };

        let sdr = hdr10_to_sdr_bt2390(&bitmap.data, 4, 1, 240.0, TonemapParams::default());
        assert_eq!((sdr.width(), sdr.height()), (4, 1));
        assert_eq!(sdr.get_pixel(0, 0)[0], 0);
        assert!(sdr.get_pixel(1, 0)[0] < sdr.get_pixel(2, 0)[0]);
        assert!(sdr.get_pixel(2, 0)[0] <= sdr.get_pixel(3, 0)[0]);

        let tmp = std::env::temp_dir().join("capscr-hdr10-pipeline-test.png");
        encode_hdr_png(&tmp, &bitmap, HdrTransfer::Pq).unwrap();
        let info = read_cicp(&tmp).expect("cICP chunk should be present");
        assert_eq!(info.0, [9, 16, 0, 1]);
        assert!(info.is_hdr());
        let _ = std::fs::remove_file(tmp);
    }

    #[test]
    fn pq_eotf_known_points() {
        // 0 -> 0 nits
        assert!((pq_eotf_to_nits(0.0)).abs() < 0.01);
        // 1.0 -> 10000 nits (PQ peak)
        assert!((pq_eotf_to_nits(1.0) - 10000.0).abs() < 1.0);
        // ~0.5081 PQ encoding maps to ~100 nits (PQ midpoint reference)
        let mid = pq_eotf_to_nits(0.5081);
        assert!(
            (mid - 100.0).abs() < 5.0,
            "expected ~100 nits at PQ 0.5081, got {mid}"
        );
    }

    #[test]
    fn hlg_oetf_known_points() {
        // 0 -> 0
        assert!(hlg_oetf(0.0).abs() < 1e-6);
        // 1/12 -> sqrt(3 * 1/12) = 0.5 (the OETF stitch point)
        assert!((hlg_oetf(1.0 / 12.0) - 0.5).abs() < 1e-4);
        // 1.0 -> a*ln(12-b)+c ≈ 1.0
        assert!((hlg_oetf(1.0) - 1.0).abs() < 1e-3);
    }

    #[test]
    fn cicp_absent_returns_none() {
        let tmp = std::env::temp_dir().join("capscr-sdr-test.png");
        // write a plain SDR PNG via the image crate.
        let img = image::RgbaImage::from_pixel(4, 4, image::Rgba([128, 64, 200, 255]));
        img.save(&tmp).unwrap();
        assert!(read_cicp(&tmp).is_none());
        let _ = std::fs::remove_file(tmp);
    }
}
