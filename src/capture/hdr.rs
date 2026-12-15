use anyhow::{anyhow, Result};
use image::RgbaImage;

use super::current_tonemap_params;
use super::tonemapping::{
    hdr10_to_sdr_bt2390, scrgb_to_sdr_bt2390, tonemap_pixels, TonemapParams,
};

const MAX_HDR_DIMENSION: u32 = 16384;
const MAX_HDR_PIXELS: usize = 256 * 1024 * 1024;

// IEEE 754 binary16 -> binary32 conversion. used to decode scRGB pixels from
// the DXGI desktop duplication texture (R16G16B16A16_FLOAT). manual unpack
// to avoid pulling in the `half` crate for one function.
fn f16_to_f32(bits: u16) -> f32 {
    let sign = ((bits >> 15) & 0x1) as u32;
    let exp = ((bits >> 10) & 0x1F) as u32;
    let mant = (bits & 0x3FF) as u32;
    let out_bits: u32 = if exp == 0 {
        if mant == 0 {
            sign << 31
        } else {
            // subnormal -> normalize
            let mut m = mant;
            let mut e: i32 = 1;
            while (m & 0x400) == 0 {
                m <<= 1;
                e -= 1;
            }
            m &= 0x3FF;
            (sign << 31) | (((e + 127 - 15) as u32) << 23) | (m << 13)
        }
    } else if exp == 0x1F {
        // inf / nan
        (sign << 31) | (0xFF << 23) | (mant << 13)
    } else {
        // normal
        (sign << 31) | ((exp + 127 - 15) << 23) | (mant << 13)
    };
    f32::from_bits(out_bits)
}

#[cfg(test)]
mod f16_tests {
    use super::f16_to_f32;
    #[test]
    fn zero() {
        assert_eq!(f16_to_f32(0x0000), 0.0);
    }
    #[test]
    fn one() {
        assert!((f16_to_f32(0x3C00) - 1.0).abs() < 1e-6);
    }
    #[test]
    fn two() {
        assert!((f16_to_f32(0x4000) - 2.0).abs() < 1e-6);
    }
    #[test]
    fn negative_one() {
        assert!((f16_to_f32(0xBC00) - -1.0).abs() < 1e-6);
    }
    #[test]
    fn half() {
        assert!((f16_to_f32(0x3800) - 0.5).abs() < 1e-6);
    }
    #[test]
    fn srgb_white_on_hdr_display_via_scrgb() {
        // 3.125 in half-float (scRGB value for SDR-white at 250 nits)
        // 3.125 = 1.5625 * 2^1 -> half-float bits: sign=0 exp=16 (1+15) mant=0x240
        let bits = 0x4240;
        let v = f16_to_f32(bits);
        assert!((v - 3.125).abs() < 1e-3, "{v}");
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(windows), allow(dead_code))]
pub enum HdrFormat {
    Sdr,
    Hdr10,
    ScRgb,
}

#[derive(Debug, Clone)]
pub struct HdrDisplayInfo {
    pub is_hdr_enabled: bool,
    pub sdr_white_level: f32,
}

impl Default for HdrDisplayInfo {
    fn default() -> Self {
        Self {
            is_hdr_enabled: false,
            sdr_white_level: 80.0,
        }
    }
}

// linux HDR state (rechecked 2026-07-17): gnome 50's screencast advertises
// 10-bit PQ/BT.2020 formats on the portal's pipewire stream while the shared
// monitor is in HDR mode, and that is the one working linux source — a
// one-shot grab through pipewire_stream::grab_hdr10_frame feeds the same
// packed-Hdr10 pipeline the windows desktop-duplication path uses. kwin's
// ScreenShot2 (v5) still returns 8-bit QImage frames with no color metadata
// (source-checked against 6.7.2, kde declined ext-image-copy in bug 513785),
// and wlroots' ext-image-copy hands out the output's 10-bit buffer but no
// colorimetry — `capscr --wayland-diag`'s hdr-readiness section
// (color_probe.rs + ExtCopySession::offered_formats) watches both in the
// field.
pub struct HdrCapture;

#[cfg(target_os = "linux")]
mod linux_hdr {
    use super::HdrDisplayInfo;

    // hdr display facts for the monitor containing `target` (primary when
    // None), from the compositor's color-management state. only gnome can
    // deliver hdr pixels (see module note), so everything else reports sdr
    // and the capture path falls back cleanly
    pub fn display_info_at(target: Option<(i32, i32)>) -> HdrDisplayInfo {
        if crate::shell::desktop() != crate::shell::DesktopEnv::Gnome
            || !crate::capture::is_wayland_session()
        {
            return HdrDisplayInfo::default();
        }
        let Ok(monitors) = crate::capture::list_monitors() else {
            return HdrDisplayInfo::default();
        };
        let monitor = match target {
            Some((x, y)) => monitors.iter().find(|m| {
                x >= m.x
                    && y >= m.y
                    && x < m.x + m.width as i32
                    && y < m.y + m.height as i32
            }),
            None => monitors.iter().find(|m| m.is_primary),
        }
        .or(monitors.first());
        let Some(monitor) = monitor else {
            return HdrDisplayInfo::default();
        };
        let Ok(outputs) = super::super::color_probe::probe_outputs() else {
            return HdrDisplayInfo::default();
        };
        let Some(output) = outputs.iter().find(|o| o.output == monitor.name) else {
            return HdrDisplayInfo::default();
        };
        if !output.is_hdr_signal() {
            return HdrDisplayInfo::default();
        }
        let (_, _, reference) = output.luminance.unwrap_or((0.0, 1000.0, 203.0));
        HdrDisplayInfo {
            is_hdr_enabled: true,
            // wayland's reference luminance plays the role of windows'
            // SDR white level: what sdr-white content actually emits
            sdr_white_level: if reference > 0.0 { reference as f32 } else { 203.0 },
        }
    }
}

impl HdrCapture {
    pub fn new() -> Self {
        Self
    }

    #[cfg(windows)]
    pub fn get_display_hdr_info() -> Result<HdrDisplayInfo> {
        Self::get_display_hdr_info_at(None)
    }

    // like get_display_hdr_info, but resolves the SDR white level / luminance for
    // the monitor that contains `target` rather than the first HDR output, so a
    // capture on a secondary HDR monitor tonemaps against its own brightness
    pub fn get_display_hdr_info_at(target: Option<(i32, i32)>) -> Result<HdrDisplayInfo> {
        #[cfg(target_os = "windows")]
        {
            windows_hdr::get_hdr_display_info_at(target)
        }
        #[cfg(target_os = "linux")]
        {
            Ok(linux_hdr::display_info_at(target))
        }
        #[cfg(not(any(target_os = "windows", target_os = "linux")))]
        {
            let _ = target;
            Ok(HdrDisplayInfo::default())
        }
    }

    #[cfg(windows)]
    pub fn is_hdr_available() -> bool {
        Self::get_display_hdr_info()
            .map(|info| info.is_hdr_enabled)
            .unwrap_or(false)
    }

    pub fn is_hdr_at_point(x: i32, y: i32) -> bool {
        #[cfg(target_os = "windows")]
        {
            windows_hdr::is_hdr_at_point(x, y)
        }
        #[cfg(target_os = "linux")]
        {
            linux_hdr::display_info_at(Some((x, y))).is_hdr_enabled
        }
        #[cfg(not(any(target_os = "windows", target_os = "linux")))]
        {
            let _ = (x, y);
            tracing::debug!("no hdr pixel source on this platform; capturing sdr");
            false
        }
    }

    pub fn prewarm() {
        #[cfg(target_os = "windows")]
        {
            windows_hdr::prewarm_d3d_devices();
        }
    }

    pub fn capture_with_hdr_at(
        &self,
        target: Option<(i32, i32)>,
    ) -> Result<(RgbaImage, Option<crate::capture::HdrBitmap>)> {
        // resolve HDR info for the monitor being captured, not just the
        // first HDR output, so a multi-HDR desktop tonemaps each panel
        // against its own SDR white level
        let hdr_info = Self::get_display_hdr_info_at(target)?;

        if !hdr_info.is_hdr_enabled {
            tracing::debug!("capture_with_hdr_at: hdr not enabled, falling back to SDR");
            return Ok((self.capture_sdr_fallback_at(target)?, None));
        }

        let (mut raw_data, width, height, format) = self.capture_raw(target).map_err(|e| {
            tracing::warn!("capture_with_hdr_at: capture_raw failed — falling back: {e:#}");
            e
        })?;

        if width == 0 || height == 0 {
            return Err(anyhow!("Invalid capture dimensions"));
        }
        if width > MAX_HDR_DIMENSION || height > MAX_HDR_DIMENSION {
            return Err(anyhow!("Capture dimensions exceed maximum"));
        }

        let sdr_white = hdr_info.sdr_white_level.max(80.0);
        tracing::info!(
            "capture_with_hdr_at: passing sdr_white={:.0}nits to tonemap (raw_data {}B, {}x{}, {:?})",
            sdr_white,
            raw_data.len(),
            width,
            height,
            format,
        );
        let sdr_img = self.tonemap(&mut raw_data, width, height, format, sdr_white);
        let hdr_bitmap = if matches!(format, HdrFormat::Sdr) {
            None
        } else {
            Some(crate::capture::HdrBitmap {
                width,
                height,
                format,
                data: raw_data,
            })
        };
        Ok((sdr_img, hdr_bitmap))
    }

    fn capture_raw(&self, target: Option<(i32, i32)>) -> Result<(Vec<u8>, u32, u32, HdrFormat)> {
        #[cfg(target_os = "windows")]
        {
            windows_hdr::capture_hdr_screen(target)
        }
        #[cfg(target_os = "linux")]
        {
            // the portal streams whichever monitor its (token-restored)
            // session shares; on the common one-HDR-monitor desktop that is
            // the monitor `target` names. the packed 210LE words are already
            // the Hdr10 layout.
            let _ = target;
            let frame = super::pipewire_stream::grab_hdr10_frame(super::include_cursor())?;
            Ok((frame.data, frame.width, frame.height, HdrFormat::Hdr10))
        }
        #[cfg(not(any(target_os = "windows", target_os = "linux")))]
        {
            let _ = target;
            Err(anyhow!("HDR capture not available on this platform"))
        }
    }

    fn capture_sdr_fallback_at(&self, target: Option<(i32, i32)>) -> Result<RgbaImage> {
        use super::{Capture, ScreenCapture};
        let capture = match target {
            Some((x, y)) => ScreenCapture::at_point(x, y).unwrap_or_else(|_| {
                ScreenCapture::primary().unwrap_or_else(|_| ScreenCapture::new())
            }),
            None => ScreenCapture::new(),
        };
        capture.capture()
    }

    // Keep the original HDR bytes for the optional sidecar. A valid SDR
    // fallback has no sidecar, so its buffer becomes the output image.
    fn tonemap(
        &self,
        raw_data: &mut Vec<u8>,
        width: u32,
        height: u32,
        format: HdrFormat,
        sdr_white: f32,
    ) -> RgbaImage {
        if width == 0 || height == 0 {
            return RgbaImage::new(1, 1);
        }

        let pixel_count = match (width as usize).checked_mul(height as usize) {
            Some(c) if c <= MAX_HDR_PIXELS => c,
            _ => return RgbaImage::new(1, 1),
        };

        let params: TonemapParams = current_tonemap_params();

        match format {
            HdrFormat::ScRgb => {
                let expected_bytes = pixel_count.saturating_mul(8);
                if raw_data.len() < expected_bytes {
                    tracing::warn!(
                        "scrgb capture: raw_data {} bytes < expected {}",
                        raw_data.len(),
                        expected_bytes
                    );
                    return RgbaImage::new(width, height);
                }
                let decode = |bits| {
                    let value = f16_to_f32(bits);
                    if value.is_finite() {
                        value
                    } else {
                        0.0
                    }
                };

                // A frame-local table covers every half-float bit pattern
                // in 256 KiB. For small inputs, converting the channels once
                // is cheaper and uses at most the same amount of memory.
                const HALF_LEVELS: usize = u16::MAX as usize + 1;
                if pixel_count * 4 <= HALF_LEVELS {
                    let floats: Vec<_> = raw_data[..expected_bytes]
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|pair| decode(u16::from_le_bytes(*pair)))
                        .collect();
                    return scrgb_to_sdr_bt2390(&floats, width, height, sdr_white, params);
                }
                let values: Vec<_> = (0..=u16::MAX).map(decode).collect();
                let table: &[f32; HALF_LEVELS] = values
                    .as_slice()
                    .try_into()
                    .expect("one entry per half-float bit pattern");
                tonemap_pixels(
                    raw_data.as_chunks::<8>().0,
                    width,
                    height,
                    sdr_white,
                    params,
                    |pixel| {
                        [0, 2, 4, 6].map(|i| {
                            let bits = u16::from_le_bytes([pixel[i], pixel[i + 1]]);
                            table[usize::from(bits)]
                        })
                    },
                )
            }
            HdrFormat::Hdr10 => {
                // DXGI desktop duplication delivers HDR10 as R10G10B10A2_UNORM,
                // 4 bytes per pixel, packed: r=bits 0-9, g=10-19, b=20-29, a=30-31.
                let expected_bytes = pixel_count.saturating_mul(4);
                if raw_data.len() < expected_bytes {
                    tracing::warn!(
                        "hdr10 capture: raw_data {} bytes < expected {}",
                        raw_data.len(),
                        expected_bytes
                    );
                    return RgbaImage::new(width, height);
                }
                hdr10_to_sdr_bt2390(raw_data, width, height, sdr_white, params)
            }
            HdrFormat::Sdr => {
                let expected_bytes = pixel_count.saturating_mul(4);
                if raw_data.len() < expected_bytes {
                    return RgbaImage::new(width, height);
                }
                // DXGI_FORMAT_B8G8R8A8_UNORM, already tightly packed.
                let mut rgba = std::mem::take(raw_data);
                rgba.truncate(expected_bytes);
                for pixel in rgba.as_chunks_mut::<4>().0 {
                    pixel.swap(0, 2);
                }
                RgbaImage::from_raw(width, height, rgba)
                    .expect("validated SDR frame dimensions and byte count")
            }
        }
    }
}

impl Default for HdrCapture {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(target_os = "windows")]
mod windows_hdr {
    use super::*;
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11DeviceContext};

    #[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
    struct AdapterLuid {
        low: u32,
        high: i32,
    }

    static DEVICE_CACHE: OnceLock<
        Mutex<HashMap<AdapterLuid, (ID3D11Device, ID3D11DeviceContext)>>,
    > = OnceLock::new();

    // serialize CPU-HDR captures: the per-adapter device + immediate context in
    // DEVICE_CACHE are shared, and concurrent CopyResource/Map/Flush on one
    // immediate context is undefined behaviour. Guards only this DXGI-duplication
    // path (so concurrent all_monitors workers run one HDR capture at a time);
    // WGC (its own per-call device) and SDR/GDI stay fully parallel. Scoped here
    // rather than in capture_one_monitor so it is never held across the SDR
    // fallback's re-entry into capture_one_monitor. poison-tolerant.
    static HDR_CAPTURE_LOCK: Mutex<()> = Mutex::new(());

    use windows::core::Interface;
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput, IDXGIOutput6,
    };

    // build HdrDisplayInfo for one output if it is HDR, else None. prefers the
    // OS-reported SDR white level (DISPLAYCONFIG_SDR_WHITE_LEVEL — the value
    // driven by the SDR-content brightness slider in Windows Settings). DXGI's
    // MaxFullFrameLuminance is a panel capability figure typically much higher
    // than what the user wants SDR rendered at, so it blew out SDR-on-HDR
    // captures.
    unsafe fn hdr_info_from_output(output: &IDXGIOutput) -> Option<HdrDisplayInfo> {
        let output6 = output.cast::<IDXGIOutput6>().ok()?;
        let desc1 = output6.GetDesc1().ok()?;
        let cs = desc1.ColorSpace.0;
        if !(cs == 12 || cs == 13 || cs == 14) {
            return None;
        }
        let sdr_white_level = query_displayconfig_sdr_white(&desc1.DeviceName)
            .unwrap_or(200.0)
            .max(80.0);
        tracing::debug!(
            "hdr display info: colorspace={} sdr_white={:.0}nits max_lum={:.0}nits dxgi_max_full_frame={:.0}nits",
            cs,
            sdr_white_level,
            desc1.MaxLuminance,
            desc1.MaxFullFrameLuminance,
        );
        Some(HdrDisplayInfo {
            is_hdr_enabled: true,
            sdr_white_level,
        })
    }

    // resolve HDR info for the output that contains `target`, not just the first
    // HDR output. on a multi-HDR-monitor desktop each panel can have a different
    // SDR-content brightness, so tonemapping the secondary monitor against the
    // primary's SDR white level came out too bright or too dim. falls back to the
    // first HDR output when the target is None or lands on no enumerated output.
    pub fn get_hdr_display_info_at(target: Option<(i32, i32)>) -> Result<HdrDisplayInfo> {
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1()?;

            if let Some((tx, ty)) = target {
                let mut adapter_idx = 0u32;
                while let Ok(adapter) = factory.EnumAdapters1(adapter_idx) {
                    let mut output_idx = 0u32;
                    while let Ok(output) = adapter.EnumOutputs(output_idx) {
                        let output: IDXGIOutput = output;
                        if let Ok(desc) = output.GetDesc() {
                            let r = desc.DesktopCoordinates;
                            if tx >= r.left && tx < r.right && ty >= r.top && ty < r.bottom {
                                if let Some(info) = hdr_info_from_output(&output) {
                                    return Ok(info);
                                }
                            }
                        }
                        output_idx += 1;
                    }
                    adapter_idx += 1;
                }
            }

            // no target, or target not on an HDR output: first HDR output wins
            let mut adapter_idx = 0u32;
            while let Ok(adapter) = factory.EnumAdapters1(adapter_idx) {
                let mut output_idx = 0u32;
                while let Ok(output) = adapter.EnumOutputs(output_idx) {
                    let output: IDXGIOutput = output;
                    if let Some(info) = hdr_info_from_output(&output) {
                        return Ok(info);
                    }
                    output_idx += 1;
                }
                adapter_idx += 1;
            }

            Ok(HdrDisplayInfo::default())
        }
    }

    // query the user-configured SDR white level for the monitor whose
    // GDI device name matches `device_name`. returns nits, or None when the
    // OS doesn't expose the value (older Win10, non-HDR-aware path, etc).
    //
    // the API: GetDisplayConfigBufferSizes -> QueryDisplayConfig ->
    // DisplayConfigGetDeviceInfo with type
    // DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL. the returned
    // SDRWhiteLevel field encodes nits as (value * 80 / 1000), so a value
    // of 1000 means 80 nits (the SDR reference) and 3125 means 250 nits.
    fn query_displayconfig_sdr_white(device_name: &[u16; 32]) -> Option<f32> {
        use windows::Win32::Devices::Display::{
            DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig,
            DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_HEADER,
            DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_SDR_WHITE_LEVEL,
            DISPLAYCONFIG_SOURCE_DEVICE_NAME, QDC_ONLY_ACTIVE_PATHS,
        };
        use windows::Win32::Foundation::{ERROR_SUCCESS, WIN32_ERROR};

        // DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL = 11 isn't a named
        // constant in older windows-rs versions; use the literal type tag.
        // documented at:
        //   https://learn.microsoft.com/en-us/windows/win32/api/wingdi/ne-wingdi-displayconfig_device_info_type
        const DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL: i32 = 11;

        unsafe {
            let mut path_count: u32 = 0;
            let mut mode_count: u32 = 0;
            let rc = GetDisplayConfigBufferSizes(
                QDC_ONLY_ACTIVE_PATHS,
                &mut path_count,
                &mut mode_count,
            );
            if rc != ERROR_SUCCESS {
                return None;
            }
            let mut paths: Vec<DISPLAYCONFIG_PATH_INFO> =
                vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
            let mut modes: Vec<DISPLAYCONFIG_MODE_INFO> =
                vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
            let rc = QueryDisplayConfig(
                QDC_ONLY_ACTIVE_PATHS,
                &mut path_count,
                paths.as_mut_ptr(),
                &mut mode_count,
                modes.as_mut_ptr(),
                None,
            );
            if rc != ERROR_SUCCESS {
                return None;
            }
            paths.truncate(path_count as usize);

            for path in &paths {
                // resolve the path's source GDI device name and match it
                // against the DXGI output's DeviceName so we read SDR white
                // for the correct monitor (not just the first one).
                let mut source_name = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
                    header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                        r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                        size: std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                        adapterId: path.sourceInfo.adapterId,
                        id: path.sourceInfo.id,
                    },
                    ..Default::default()
                };
                let rc = WIN32_ERROR(
                    DisplayConfigGetDeviceInfo(&mut source_name.header as *mut _) as u32,
                );
                if rc != ERROR_SUCCESS {
                    continue;
                }
                if !device_names_match(&source_name.viewGdiDeviceName, device_name) {
                    continue;
                }

                let mut sdr_white = DISPLAYCONFIG_SDR_WHITE_LEVEL {
                    header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                        r#type: windows::Win32::Devices::Display::DISPLAYCONFIG_DEVICE_INFO_TYPE(
                            DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL,
                        ),
                        size: std::mem::size_of::<DISPLAYCONFIG_SDR_WHITE_LEVEL>() as u32,
                        adapterId: path.targetInfo.adapterId,
                        id: path.targetInfo.id,
                    },
                    ..Default::default()
                };
                let rc =
                    WIN32_ERROR(DisplayConfigGetDeviceInfo(&mut sdr_white.header as *mut _) as u32);
                if rc != ERROR_SUCCESS {
                    continue;
                }
                if sdr_white.SDRWhiteLevel == 0 {
                    continue;
                }
                // 1000 == 80 nits (the Windows SDR reference)
                let nits = (sdr_white.SDRWhiteLevel as f32) * 80.0 / 1000.0;
                if (80.0..=10000.0).contains(&nits) {
                    return Some(nits);
                }
            }
            None
        }
    }

    fn device_names_match(a: &[u16], b: &[u16; 32]) -> bool {
        let len = a.len().min(b.len());
        for i in 0..len {
            if a[i] != b[i] {
                return false;
            }
            if a[i] == 0 {
                return true;
            }
        }
        true
    }

    pub fn is_hdr_at_point(x: i32, y: i32) -> bool {
        #[allow(clippy::type_complexity)]
        static CACHE: OnceLock<Mutex<HashMap<(i32, i32), (bool, std::time::Instant)>>> =
            OnceLock::new();
        let cache_mutex = CACHE.get_or_init(|| Mutex::new(HashMap::new()));

        if let Ok(cache) = cache_mutex.lock() {
            if let Some(&(is_hdr, timestamp)) = cache.get(&(x, y)) {
                if timestamp.elapsed() < std::time::Duration::from_millis(2000) {
                    return is_hdr;
                }
            }
        }

        let is_hdr = unsafe {
            let factory = match CreateDXGIFactory1() {
                Ok(f) => f,
                Err(_) => return false,
            };
            let (_, output) = match pick_adapter_output(&factory, Some((x, y))) {
                Ok(res) => res,
                Err(_) => return false,
            };
            if let Ok(output6) = output.cast::<IDXGIOutput6>() {
                if let Ok(desc1) = output6.GetDesc1() {
                    let color_space = desc1.ColorSpace.0;
                    color_space == 12 || color_space == 13 || color_space == 14
                } else {
                    false
                }
            } else {
                false
            }
        };

        if let Ok(mut cache) = cache_mutex.lock() {
            cache.insert((x, y), (is_hdr, std::time::Instant::now()));
        }

        is_hdr
    }

    pub fn capture_hdr_screen(
        target: Option<(i32, i32)>,
    ) -> Result<(Vec<u8>, u32, u32, HdrFormat)> {
        // serialize the shared-device readback (see HDR_CAPTURE_LOCK) so parallel
        // all_monitors workers never use the cached immediate context at once.
        let _hdr_guard = HDR_CAPTURE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        tracing::debug!("capture_hdr_screen: entering with target={target:?}");
        use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
        use windows::Win32::Graphics::Direct3D11::{
            D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
            D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE,
            D3D11_MAP_READ, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
        };
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R10G10B10A2_UNORM,
            DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_MODE_ROTATION_ROTATE180,
        };
        use windows::Win32::Graphics::Dxgi::{
            IDXGIOutput1, IDXGIOutput5, IDXGIOutputDuplication, IDXGIResource,
            DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
        };

        unsafe {
            let t_start = std::time::Instant::now();
            let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
            let (adapter, output) = pick_adapter_output(&factory, target)?;
            let output1: IDXGIOutput1 = output.cast()?;
            tracing::debug!(
                "DXGI Factory + Output init took {}ms",
                t_start.elapsed().as_millis()
            );

            let t_dev = std::time::Instant::now();
            let desc = adapter.GetDesc1()?;
            let luid = AdapterLuid {
                low: desc.AdapterLuid.LowPart,
                high: desc.AdapterLuid.HighPart,
            };

            let cache_mutex = DEVICE_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
            let (mut device, mut context) = {
                // recover a poisoned lock rather than panicking: a single panic
                // under this lock must not brick every future HDR capture
                let mut cache = cache_mutex.lock().unwrap_or_else(|e| e.into_inner());
                if let Some((cached_dev, cached_ctx)) = cache.get(&luid) {
                    (cached_dev.clone(), cached_ctx.clone())
                } else {
                    let mut device: Option<ID3D11Device> = None;
                    let mut context: Option<ID3D11DeviceContext> = None;
                    D3D11CreateDevice(
                        &adapter,
                        D3D_DRIVER_TYPE_UNKNOWN,
                        windows::Win32::Foundation::HMODULE::default(),
                        D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                        None,
                        D3D11_SDK_VERSION,
                        Some(&mut device),
                        None,
                        Some(&mut context),
                    )?;
                    let device = device.ok_or_else(|| anyhow!("Failed to create D3D11 device"))?;
                    let context = context.ok_or_else(|| anyhow!("Failed to get device context"))?;
                    cache.insert(luid, (device.clone(), context.clone()));
                    (device, context)
                }
            };
            tracing::debug!(
                "D3D11CreateDevice retrieval/creation took {}ms",
                t_dev.elapsed().as_millis()
            );

            let t_dup = std::time::Instant::now();
            let supported_formats: [DXGI_FORMAT; 3] = [
                DXGI_FORMAT_R16G16B16A16_FLOAT,
                DXGI_FORMAT_R10G10B10A2_UNORM,
                DXGI_FORMAT_B8G8R8A8_UNORM,
            ];

            fn duplicate_with_formats(
                output1: &IDXGIOutput1,
                device: &ID3D11Device,
                supported_formats: &[DXGI_FORMAT],
            ) -> Result<IDXGIOutputDuplication> {
                if let Ok(output5) = output1.cast::<IDXGIOutput5>() {
                    match unsafe { output5.DuplicateOutput1(device, 0, supported_formats) } {
                        Ok(d) => return Ok(d),
                        Err(e) => tracing::warn!(
                            "DuplicateOutput1 failed — falling back to DuplicateOutput: {e}"
                        ),
                    }
                }
                unsafe {
                    output1
                        .DuplicateOutput(device)
                        .map_err(|e| anyhow!("DuplicateOutput failed: {e}"))
                }
            }

            let mut duplication = match duplicate_with_formats(
                &output1,
                &device,
                &supported_formats,
            ) {
                Ok(d) => d,
                Err(e) => {
                    tracing::warn!("duplicate_with_formats failed with cached device: {e:#}. Recreating D3D11 device...");
                    let mut device_opt: Option<ID3D11Device> = None;
                    let mut context_opt: Option<ID3D11DeviceContext> = None;
                    D3D11CreateDevice(
                        &adapter,
                        D3D_DRIVER_TYPE_UNKNOWN,
                        windows::Win32::Foundation::HMODULE::default(),
                        D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                        None,
                        D3D11_SDK_VERSION,
                        Some(&mut device_opt),
                        None,
                        Some(&mut context_opt),
                    )?;
                    let new_device =
                        device_opt.ok_or_else(|| anyhow!("Failed to recreate D3D11 device"))?;
                    let new_context = context_opt
                        .ok_or_else(|| anyhow!("Failed to get recreated device context"))?;

                    {
                        // recover a poisoned lock like every other DEVICE_CACHE
                        // access in this file; a prior panic under the cache lock
                        // must not turn the recreation path into a hard panic
                        let mut cache = cache_mutex.lock().unwrap_or_else(|e| e.into_inner());
                        cache.insert(luid, (new_device.clone(), new_context.clone()));
                    }

                    device = new_device;
                    context = new_context;

                    match duplicate_with_formats(&output1, &device, &supported_formats) {
                        Ok(d) => d,
                        Err(e2)
                            if e2.downcast_ref::<windows::core::Error>().map(|w| w.code())
                                == Some(DXGI_ERROR_ACCESS_LOST) =>
                        {
                            std::thread::sleep(std::time::Duration::from_millis(200));
                            duplicate_with_formats(&output1, &device, &supported_formats).map_err(
                                |e3| anyhow!("Display capture is locked by another app: {e3}"),
                            )?
                        }
                        Err(e2) => return Err(e2),
                    }
                }
            };
            tracing::debug!(
                "duplicate_with_formats took {}ms",
                t_dup.elapsed().as_millis()
            );

            // fixed settle sleep before the first acquire. off the critical path
            // when CAPSCR_FAST_HDR=1 (see fast_hdr_acquire_enabled); default
            // keeps the safe 10ms since some drivers rely on the settle time.
            if !crate::capture::fast_hdr_acquire_enabled() {
                let t_sleep = std::time::Instant::now();
                std::thread::sleep(std::time::Duration::from_millis(10));
                tracing::debug!("Initial sleep took {}ms", t_sleep.elapsed().as_millis());
            }

            let t_acq = std::time::Instant::now();
            let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut desktop_resource: Option<IDXGIResource> = None;

            let mut acquired = false;
            let mut attempts = 0;
            let mut captured_data: Option<(Vec<u8>, u32, u32, HdrFormat)> = None;

            for attempt in 0..30 {
                attempts += 1;
                let res = duplication.AcquireNextFrame(10, &mut frame_info, &mut desktop_resource);
                match res {
                    Ok(()) => {
                        let desktop_res = match desktop_resource.take() {
                            Some(r) => r,
                            None => {
                                let _ = duplication.ReleaseFrame();
                                std::thread::sleep(std::time::Duration::from_millis(2));
                                continue;
                            }
                        };

                        let process_frame = || -> Result<(Vec<u8>, u32, u32, HdrFormat)> {
                            let desktop_texture: ID3D11Texture2D = desktop_res.cast()?;
                            let mut tex_desc = D3D11_TEXTURE2D_DESC::default();
                            desktop_texture.GetDesc(&mut tex_desc);

                            let w = tex_desc.Width;
                            let h = tex_desc.Height;

                            if w == 0 || h == 0 {
                                return Err(anyhow!("Invalid texture dimensions"));
                            }
                            if w > MAX_HDR_DIMENSION || h > MAX_HDR_DIMENSION {
                                return Err(anyhow!("Texture dimensions exceed maximum"));
                            }

                            let format = match tex_desc.Format {
                                DXGI_FORMAT_R16G16B16A16_FLOAT => HdrFormat::ScRgb,
                                DXGI_FORMAT_R10G10B10A2_UNORM => HdrFormat::Hdr10,
                                _ => HdrFormat::Sdr,
                            };

                            let bytes_per_pixel = get_bytes_per_pixel(tex_desc.Format);
                            let row_bytes = (w as usize)
                                .checked_mul(bytes_per_pixel)
                                .ok_or_else(|| anyhow!("Row size overflow"))?;
                            let total_bytes = row_bytes
                                .checked_mul(h as usize)
                                .ok_or_else(|| anyhow!("Total size overflow"))?;

                            if total_bytes > MAX_HDR_PIXELS * 16 {
                                return Err(anyhow!("Capture data too large"));
                            }

                            let staging_desc = D3D11_TEXTURE2D_DESC {
                                Width: w,
                                Height: h,
                                MipLevels: 1,
                                ArraySize: 1,
                                Format: tex_desc.Format,
                                SampleDesc: tex_desc.SampleDesc,
                                Usage: D3D11_USAGE_STAGING,
                                BindFlags: Default::default(),
                                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                                MiscFlags: Default::default(),
                            };

                            let mut staging_texture: Option<ID3D11Texture2D> = None;
                            device.CreateTexture2D(
                                &staging_desc,
                                None,
                                Some(&mut staging_texture),
                            )?;
                            let staging_texture = staging_texture
                                .ok_or_else(|| anyhow!("Failed to create staging texture"))?;

                            context.CopyResource(&staging_texture, &desktop_texture);

                            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                            context.Map(
                                &staging_texture,
                                0,
                                D3D11_MAP_READ,
                                0,
                                Some(&mut mapped),
                            )?;

                            struct MapGuard<'a> {
                                context: &'a ID3D11DeviceContext,
                                texture: &'a ID3D11Texture2D,
                            }
                            impl<'a> Drop for MapGuard<'a> {
                                fn drop(&mut self) {
                                    unsafe { self.context.Unmap(self.texture, 0) };
                                }
                            }
                            let _map_guard = MapGuard {
                                context: &context,
                                texture: &staging_texture,
                            };

                            let row_pitch = mapped.RowPitch as usize;
                            if row_pitch < row_bytes {
                                return Err(anyhow!("Invalid row pitch from GPU"));
                            }

                            let src_ptr = mapped.pData as *const u8;
                            if src_ptr.is_null() {
                                return Err(anyhow!("Null pointer from GPU mapping"));
                            }

                            // check if the frame is completely black (all-zeros)
                            let first_row = std::slice::from_raw_parts(src_ptr, row_bytes);
                            let is_zero = first_row.iter().all(|&b| b == 0)
                                && {
                                    let mid_row = src_ptr.add(row_pitch * (h as usize / 2));
                                    let mid_slice = std::slice::from_raw_parts(mid_row, row_bytes);
                                    mid_slice.iter().all(|&b| b == 0)
                                }
                                && {
                                    let last_row = src_ptr.add(row_pitch * (h as usize - 1));
                                    let last_slice =
                                        std::slice::from_raw_parts(last_row, row_bytes);
                                    last_slice.iter().all(|&b| b == 0)
                                };
                            if is_zero {
                                return Err(anyhow!("stale black frame detected"));
                            }

                            let mut frame_data = Vec::with_capacity(total_bytes);
                            for y in 0..h {
                                let row_offset = (y as usize)
                                    .checked_mul(row_pitch)
                                    .ok_or_else(|| anyhow!("Row offset overflow"))?;
                                let row_start = src_ptr.add(row_offset);
                                let row_slice = std::slice::from_raw_parts(row_start, row_bytes);
                                frame_data.extend_from_slice(row_slice);
                            }

                            Ok((frame_data, w, h, format))
                        };

                        match process_frame() {
                            Ok(result_data) => {
                                captured_data = Some(result_data);
                                acquired = true;
                                let _ = duplication.ReleaseFrame();
                                break;
                            }
                            Err(e) => {
                                let _ = duplication.ReleaseFrame();
                                desktop_resource = None;
                                tracing::warn!("Frame processing/verification failed on attempt {attempt}: {e:#}");
                                std::thread::sleep(std::time::Duration::from_millis(10));
                            }
                        }
                    }
                    Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST && attempt < 29 => {
                        if let Ok(fresh) = output1.DuplicateOutput(&device) {
                            duplication = fresh;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                    Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                        std::thread::sleep(std::time::Duration::from_millis(2));
                    }
                    Err(_) => {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                }
            }
            tracing::debug!(
                "AcquireNextFrame loop took {}ms (attempts={})",
                t_acq.elapsed().as_millis(),
                attempts
            );

            if !acquired {
                return Err(anyhow!(
                    "Failed to acquire HDR frame after 30 attempts — display may be sleeping or no recent updates"
                ));
            }

            let (mut data, width, height, hdr_format) = captured_data.unwrap();

            // duplication hands back the unrotated surface; gdi and orient_captured_image
            // never see a 180 turn, so it is undone here
            if duplication.GetDesc().Rotation == DXGI_MODE_ROTATION_ROTATE180 {
                let bpp = data.len() / (width as usize * height as usize).max(1);
                rotate180_pixels_in_place(&mut data, bpp);
            }

            tracing::info!(
                "capture_hdr_screen: acquired frame with last_present_time={} accumulated_frames={} format={:?}",
                frame_info.LastPresentTime,
                frame_info.AccumulatedFrames,
                hdr_format,
            );

            context.ClearState();
            context.Flush();

            Ok((data, width, height, hdr_format))
        }
    }

    // rows are packed, so reversing pixel order turns the frame half way round
    fn rotate180_pixels(data: &[u8], bpp: usize) -> Vec<u8> {
        data.chunks_exact(bpp).rev().flatten().copied().collect()
    }

    // Readback owns a packed buffer: reverse groups without touching channel order.
    fn rotate180_pixels_in_place(data: &mut Vec<u8>, bpp: usize) {
        match bpp {
            4 if data.len().is_multiple_of(4) => data.as_chunks_mut::<4>().0.reverse(),
            8 if data.len().is_multiple_of(8) => data.as_chunks_mut::<8>().0.reverse(),
            _ => *data = rotate180_pixels(data, bpp),
        }
    }

    #[cfg(test)]
    #[test]
    fn rotate180_reuses_packed_readback_for_both_pixel_sizes() {
        for bpp in [4, 8] {
            for pixels in 0..=17 {
                let mut packed: Vec<u8> = (0..pixels * bpp).map(|i| i as u8).collect();
                let expected = rotate180_pixels(&packed, bpp);
                let pointer = packed.as_ptr();
                rotate180_pixels_in_place(&mut packed, bpp);
                assert_eq!(packed, expected);
                assert_eq!(packed.as_ptr(), pointer);
            }
        }

        // Preserve the old fallback for data that is not a packed 4/8-byte frame.
        for bpp in [3, 4, 8] {
            let mut unpacked: Vec<u8> = (0..41).collect();
            let expected = rotate180_pixels(&unpacked, bpp);
            rotate180_pixels_in_place(&mut unpacked, bpp);
            assert_eq!(unpacked, expected);
        }
    }

    #[cfg(test)]
    #[test]
    fn rotate180_reverses_rows_and_columns() {
        assert_eq!(
            rotate180_pixels(&[1, 1, 1, 1, 2, 2, 2, 2], 4),
            [2, 2, 2, 2, 1, 1, 1, 1]
        );
        assert_eq!(rotate180_pixels(b"abcd", 1), *b"dcba");
        let tall: Vec<u8> = (0..16).collect();
        let turned = rotate180_pixels(&tall, 8);
        assert_eq!(turned[..8], tall[8..]);
        assert_eq!(turned[8..], tall[..8]);
    }

    fn get_bytes_per_pixel(format: DXGI_FORMAT) -> usize {
        use windows::Win32::Graphics::Dxgi::Common::*;
        match format {
            DXGI_FORMAT_R16G16B16A16_FLOAT => 8,
            DXGI_FORMAT_R10G10B10A2_UNORM => 4,
            DXGI_FORMAT_B8G8R8A8_UNORM => 4,
            DXGI_FORMAT_R8G8B8A8_UNORM => 4,
            _ => 4,
        }
    }

    fn pick_adapter_output(
        factory: &IDXGIFactory1,
        target: Option<(i32, i32)>,
    ) -> Result<(IDXGIAdapter1, IDXGIOutput)> {
        unsafe {
            if let Some((tx, ty)) = target {
                let mut adapter_idx = 0u32;
                while let Ok(adapter) = factory.EnumAdapters1(adapter_idx) {
                    let mut output_idx = 0u32;
                    while let Ok(output) = adapter.EnumOutputs(output_idx) {
                        if let Ok(desc) = output.GetDesc() {
                            let r = desc.DesktopCoordinates;
                            if tx >= r.left && tx < r.right && ty >= r.top && ty < r.bottom {
                                return Ok((adapter, output));
                            }
                        }
                        output_idx += 1;
                    }
                    adapter_idx += 1;
                }
                // output 0 would capture or report a different monitor; the
                // callers drop to gdi on this error
                return Err(anyhow!("no display output contains ({tx}, {ty})"));
            }
            let adapter = factory.EnumAdapters1(0)?;
            let output = adapter.EnumOutputs(0)?;
            Ok((adapter, output))
        }
    }

    pub fn prewarm_d3d_devices() {
        use windows::Win32::Graphics::Dxgi::IDXGIOutput6;
        unsafe {
            let factory: IDXGIFactory1 = match CreateDXGIFactory1() {
                Ok(f) => f,
                Err(_) => return,
            };
            let mut adapter_idx = 0u32;
            while let Ok(adapter) = factory.EnumAdapters1(adapter_idx) {
                // only warm a device for an adapter that actually drives an HDR
                // output — the cached D3D11 device is used solely by the HDR
                // capture path, so on an all-SDR desktop it would sit resident
                // for the whole process, never used, against the lightweight goal
                let mut output_idx = 0u32;
                let mut has_hdr_output = false;
                while let Ok(output) = adapter.EnumOutputs(output_idx) {
                    if let Ok(output6) = output.cast::<IDXGIOutput6>() {
                        if let Ok(desc1) = output6.GetDesc1() {
                            let cs = desc1.ColorSpace.0;
                            if cs == 12 || cs == 13 || cs == 14 {
                                has_hdr_output = true;
                            }
                        }
                    }
                    output_idx += 1;
                }
                if has_hdr_output {
                    let desc = match adapter.GetDesc1() {
                        Ok(d) => d,
                        Err(_) => {
                            adapter_idx += 1;
                            continue;
                        }
                    };
                    let luid = AdapterLuid {
                        low: desc.AdapterLuid.LowPart,
                        high: desc.AdapterLuid.HighPart,
                    };
                    let cache_mutex = DEVICE_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
                    let mut cache = cache_mutex.lock().unwrap_or_else(|e| e.into_inner());
                    if let std::collections::hash_map::Entry::Vacant(e) = cache.entry(luid) {
                        let mut device: Option<ID3D11Device> = None;
                        let mut context: Option<ID3D11DeviceContext> = None;
                        use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
                        use windows::Win32::Graphics::Direct3D11::{
                            D3D11CreateDevice, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION,
                        };
                        if D3D11CreateDevice(
                            &adapter,
                            D3D_DRIVER_TYPE_UNKNOWN,
                            windows::Win32::Foundation::HMODULE::default(),
                            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                            None,
                            D3D11_SDK_VERSION,
                            Some(&mut device),
                            None,
                            Some(&mut context),
                        )
                        .is_ok()
                        {
                            if let (Some(dev), Some(ctx)) = (device, context) {
                                e.insert((dev, ctx));
                            }
                        }
                    }
                }
                adapter_idx += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_hdr_display_info_default() {
        let info = HdrDisplayInfo::default();
        assert!(!info.is_hdr_enabled);
    }

    #[test]
    fn sdr_fallback_reuses_packed_bytes_and_preserves_alpha() {
        let render = |data: &mut Vec<u8>| HdrCapture::new().tonemap(data, 2, 2, HdrFormat::Sdr, 80.0);
        let expected = [2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8, 11, 14, 13, 12, 15];
        for len in [16, 21] {
            let mut raw: Vec<u8> = (0..len).collect();
            let ptr = raw.as_ptr();
            let image = render(&mut raw);
            assert_eq!(image.as_raw().as_ptr(), ptr);
            assert_eq!(image.as_raw(), &expected);
        }
        let mut short = vec![255; 15];
        assert_eq!(render(&mut short), RgbaImage::new(2, 2));
    }

    #[test]
    fn tonemap_preserves_packed_hdr_for_sidecars() {
        for format in [HdrFormat::Hdr10, HdrFormat::ScRgb] {
            let mut bytes: Vec<u8> = (1..=32).collect();
            let original = bytes.clone();
            let ptr = bytes.as_ptr();
            let _ = HdrCapture::new().tonemap(&mut bytes, 2, 2, format, 250.0);
            assert_eq!(bytes.as_ptr(), ptr);
            assert_eq!(bytes, original);
        }
    }

    // end-to-end guard for HdrCapture::tonemap's scRGB dispatch: the f16 decode
    // + routing into tonemap_pixels. The tonemapping.rs tests cover the
    // tonemap math directly but bypass this decode/dispatch path, which is the
    // one perf changes here touch. These pin the HDR-safety contract for it.
    #[test]
    fn scrgb_tonemap_dispatch_passes_sdr_white_through() {
        // SDR white at a 250-nit SDR-white display is scRGB 3.125 (= 250/80).
        // f16: 3.125 = 0x4240, 1.0 = 0x3C00, little-endian byte pairs. A 2x2
        // frame of that must survive as near-white, matching the tonemapping
        // sdr_pixels_pass_through expectation (sRGB ~246).
        let px = [0x40u8, 0x42, 0x40, 0x42, 0x40, 0x42, 0x00, 0x3C];
        let mut raw = Vec::with_capacity(px.len() * 4);
        for _ in 0..4 {
            raw.extend_from_slice(&px);
        }
        let img = HdrCapture::new().tonemap(&mut raw, 2, 2, HdrFormat::ScRgb, 250.0);
        let p = img.get_pixel(0, 0);
        assert!(
            p[0] >= 245 && p[1] >= 245 && p[2] >= 245,
            "SDR white via tonemap dispatch must stay near-white: {p:?}"
        );
        assert_eq!(p[3], 255, "alpha must be opaque");
    }

    #[test]
    fn scrgb_tonemap_clears_nonfinite_channels_before_sampling() {
        // Keep the finite highlight in the peak calculation, even when
        // another channel is NaN. Nonfinite alpha must also become zero.
        let raw = [
            0x7e00u16, 0x4800, 0xfc00, 0x7c00, 0x4000, 0x4100, 0x4200, 0x3800,
        ];
        let clean = [0u16, 0x4800, 0, 0, 0x4000, 0x4100, 0x4200, 0x3800];
        for height in [1, 8192, 8193] {
            let render = |words: [u16; 8]| {
                let row: Vec<_> = words.into_iter().flat_map(u16::to_le_bytes).collect();
                let mut bytes = row.repeat(height as usize);
                HdrCapture::new().tonemap(&mut bytes, 2, height, HdrFormat::ScRgb, 250.0)
            };
            let image = render(raw);
            assert_eq!(image, render(clean));
            assert_eq!(image.get_pixel(0, 0)[3], 0);
        }
    }

    #[test]
    fn scrgb_tonemap_dispatch_keeps_black_black() {
        let mut raw = vec![0u8; 2 * 2 * 8]; // all-zero scRGB 2x2 (8 bytes/pixel)
        let img = HdrCapture::new().tonemap(&mut raw, 2, 2, HdrFormat::ScRgb, 250.0);
        let p = img.get_pixel(0, 0);
        assert_eq!(
            [p[0], p[1], p[2]],
            [0, 0, 0],
            "black scRGB must stay black: {p:?}"
        );
    }
}
