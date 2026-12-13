use anyhow::{anyhow, Result};
use image::{GenericImage, RgbaImage};

use super::{Capture, Rectangle};

pub struct RegionCapture {
    region: Rectangle,
}

impl RegionCapture {
    pub fn new(region: Rectangle) -> Self {
        Self { region }
    }

    #[cfg(test)]
    pub fn from_coords(start_x: i32, start_y: i32, end_x: i32, end_y: i32) -> Self {
        Self {
            region: Rectangle::normalize(start_x, start_y, end_x, end_y),
        }
    }

    #[cfg(test)]
    pub fn region(&self) -> &Rectangle {
        &self.region
    }
}

impl Capture for RegionCapture {
    fn capture(&self) -> Result<RgbaImage> {
        tracing::info!(
            "RegionCapture::capture entry: region={}x{}+{}+{}",
            self.region.width,
            self.region.height,
            self.region.x,
            self.region.y
        );

        #[cfg(windows)]
        let monitors = super::fast_list_monitors()?;
        #[cfg(not(windows))]
        let monitors = super::list_monitors()?;

        if monitors.is_empty() {
            return Err(anyhow!("No monitors found"));
        }

        let min_x = monitors.iter().map(|m| m.x).min().unwrap_or(0);
        let min_y = monitors.iter().map(|m| m.y).min().unwrap_or(0);
        let max_x = monitors
            .iter()
            .map(|m| m.x + m.width as i32)
            .max()
            .unwrap_or(0);
        let max_y = monitors
            .iter()
            .map(|m| m.y + m.height as i32)
            .max()
            .unwrap_or(0);

        let total_width = (max_x - min_x) as u32;
        let total_height = (max_y - min_y) as u32;

        // per-monitor capture (HDR -> D2D HdrToneMap, SDR -> GDI, env
        // opt-ins for CPU/WGC) is handled by super::capture_one_monitor so
        // the freeze-frame, single-monitor and active-monitor paths all
        // share one tonemap-correct, black-frame-guarded pipeline.

        // selection bounds in virtual-screen coords. used to skip monitors
        // that don't overlap the region — for a 100x331 region on monitor A,
        // there's no point spending 500ms-2s capturing monitor B (especially
        // when monitor B is 4K and would dominate the screenshot delay the
        // user reported as "screenshot taking a while").
        let region_x0 = self.region.x;
        let region_y0 = self.region.y;
        let region_x1 = self.region.x + self.region.width as i32;
        let region_y1 = self.region.y + self.region.height as i32;

        // Keep the same clamped desktop crop, but never allocate pixels
        // outside it. Check for an empty selection after capture as before.
        let img_x = (self.region.x - min_x).max(0) as u32;
        let img_y = (self.region.y - min_y).max(0) as u32;

        let crop_width = self.region.width.min(total_width.saturating_sub(img_x));
        let crop_height = self.region.height.min(total_height.saturating_sub(img_y));
        let mut cropped = RgbaImage::new(crop_width, crop_height);

        for monitor in &monitors {
            // skip monitors entirely outside the selection region.
            let mx0 = monitor.x;
            let my0 = monitor.y;
            let mx1 = mx0 + monitor.width as i32;
            let my1 = my0 + monitor.height as i32;
            let overlaps = mx0 < region_x1 && mx1 > region_x0 && my0 < region_y1 && my1 > region_y0;
            if !overlaps {
                tracing::info!(
                    "RegionCapture: skipping non-overlapping monitor {}x{}+{}+{}",
                    monitor.width,
                    monitor.height,
                    mx0,
                    my0,
                );
                continue;
            }

            #[cfg(windows)]
            let img = match super::capture_one_monitor(monitor) {
                Ok(img) => img,
                Err(e) => {
                    tracing::warn!(
                        "RegionCapture: capture_one_monitor failed for {}x{}+{}+{}: {e:#}",
                        monitor.width,
                        monitor.height,
                        monitor.x,
                        monitor.y,
                    );
                    continue;
                }
            };
            #[cfg(not(windows))]
            let img = match super::capture_one_monitor(monitor) {
                Ok(i) => i,
                Err(e) => {
                    tracing::warn!(
                        "RegionCapture: capture_one_monitor failed for {}x{}+{}+{}: {e:#}",
                        monitor.width,
                        monitor.height,
                        monitor.x,
                        monitor.y,
                    );
                    continue;
                }
            };

            let offset_x = (monitor.x - min_x) as u32;
            let offset_y = (monitor.y - min_y) as u32;
            if let Err(e) = copy_to_crop(
                &mut cropped,
                &img,
                (total_width, total_height),
                (offset_x, offset_y),
                (img_x, img_y),
            ) {
                tracing::warn!("Failed to copy monitor image into combined region buffer: {e}");
            }
        }

        if crop_width == 0 || crop_height == 0 {
            return Err(anyhow!("Invalid region dimensions"));
        }

        Ok(cropped)
    }
}

// Clip a captured monitor to the selected part of the virtual desktop.
// copy_from replaces RGBA (including hidden colors), rather than blending it.
fn copy_to_crop(
    output: &mut RgbaImage,
    image: &RgbaImage,
    (desktop_w, desktop_h): (u32, u32),
    (offset_x, offset_y): (u32, u32),
    (crop_x, crop_y): (u32, u32),
) -> image::ImageResult<()> {
    // The full desktop copy rejected the entire monitor if even one edge
    // fell outside the canvas. Check that before clipping to the selection.
    let right = offset_x.checked_add(image.width());
    let bottom = offset_y.checked_add(image.height());
    if right.is_none_or(|x| x > desktop_w) || bottom.is_none_or(|y| y > desktop_h) {
        use image::error::{ParameterError, ParameterErrorKind};
        return Err(image::ImageError::Parameter(ParameterError::from_kind(
            ParameterErrorKind::DimensionMismatch,
        )));
    }

    let x = crop_x.saturating_sub(offset_x);
    let y = crop_y.saturating_sub(offset_y);
    let dx = offset_x.saturating_sub(crop_x);
    let dy = offset_y.saturating_sub(crop_y);
    if x >= image.width() || y >= image.height() || dx >= output.width() || dy >= output.height() {
        return Ok(());
    }

    let part = image::imageops::crop_imm(image, x, y, output.width() - dx, output.height() - dy);
    output.copy_from(&*part, dx, dy)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    #[test]
    fn region_keeps_clipped_overlap_order_and_ignores_out_of_bounds_frames() {
        let first = RgbaImage::from_pixel(6, 5, Rgba([1, 2, 3, 255]));
        let mut second = RgbaImage::from_fn(4, 3, |x, y| Rgba([x as u8, y as u8, 42, 0]));
        second.set_color_space(image::metadata::Cicp::DISPLAY_P3).unwrap();
        let mut cropped = RgbaImage::new(4, 3);
        let mut desktop = RgbaImage::new(8, 6);
        for (frame, x, y) in [(&first, 0, 0), (&second, 3, 1), (&first, 3, 1)] {
            let expected = desktop.copy_from(frame, x, y);
            let actual = copy_to_crop(&mut cropped, frame, (8, 6), (x, y), (2, 2));
            assert_eq!(actual.is_ok(), expected.is_ok());
            let region = image::imageops::crop_imm(&desktop, 2, 2, 4, 3).to_image();
            assert_eq!(cropped.as_raw(), region.as_raw());
            assert_eq!(cropped.color_space(), region.color_space());
        }
    }
}
