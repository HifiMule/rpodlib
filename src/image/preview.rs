//! Automatic preview selection, record decoding and RGB resizing.
use super::{
    image_err, image_format_from_id, DeviceCapabilities, OwnedThumbnailPixels, PixelLayout,
};
use crate::{IpodThumbItem, Result, Thumb};
use std::io::{Read, Seek};
use std::path::Path;

impl Thumb {
    /// Select and load a preview from a mounted device. Zero or -1 on either
    /// axis returns the selected image at its native, cropped size.
    pub fn ipod_preview(
        &self,
        mountpoint: &Path,
        caps: &DeviceCapabilities<'_>,
        width: i32,
        height: i32,
    ) -> Result<OwnedThumbnailPixels> {
        self.ipod_preview_with(caps, width, height, |item| {
            Ok(std::fs::File::open(preview_path(mountpoint, item)?)?)
        })
    }

    /// Open just the selected .ithmb file. The callback supplies the complete
    /// file, and the decoder seeks to the selected record's byte offset.
    /// Positive bounds use the plan's aspect ratio, including metadata padding.
    /// Resized output is limited to 16,777,216 pixels (48 MiB of RGB).
    pub fn ipod_preview_with<R: Read + Seek>(
        &self,
        caps: &DeviceCapabilities<'_>,
        width: i32,
        height: i32,
        open: impl FnOnce(&IpodThumbItem) -> Result<R>,
    ) -> Result<OwnedThumbnailPixels> {
        let request = self.preview_request(caps, width, height)?;
        let rgb = request.record.read_ithmb(&mut open(request.item)?)?;
        match request.target {
            Some((w, h)) if (w, h) != (rgb.width, rgb.height) => resize(&rgb, w, h),
            _ => Ok(rgb),
        }
    }

    pub(crate) fn preview_request(
        &self,
        caps: &DeviceCapabilities<'_>,
        width: i32,
        height: i32,
    ) -> Result<PreviewRequest<'_>> {
        let plan = self
            .ipod_size_plan(width, height)
            .ok_or_else(|| image_err("no usable thumbnail preview"))?;
        let item = &self.ipod_items()[plan.index];
        let format = image_format_from_id(caps, item.format_id)
            .or_else(|| {
                caps.chapter_image_formats()
                    .into_iter()
                    .find(|f| f.format_id == item.format_id)
            })
            .ok_or_else(|| image_err("unknown thumbnail format"))?;
        let scale = width > 0 && height > 0;
        let (w, h) = (plan.width as usize, plan.height as usize);
        if scale && w.checked_mul(h).is_none_or(|n| n > 16 * 1024 * 1024) {
            return Err(image_err("preview exceeds 16 megapixel allocation limit"));
        }
        Ok(PreviewRequest {
            item,
            record: item.image_item(&format)?,
            target: scale.then_some((w, h)),
        })
    }
}

pub(crate) struct PreviewRequest<'a> {
    pub item: &'a IpodThumbItem,
    pub record: super::IpodImageItem,
    pub target: Option<(usize, usize)>,
}

pub(crate) struct PreviewMemory {
    pub native_dims: (usize, usize),
    pub native: usize,
    pub packed: usize,
    pub output: usize,
    pub working: usize,
}

impl PreviewRequest<'_> {
    /// Logical output bytes and additional peak native working bytes.
    /// Decoding overlaps the packed record and cropped RGB; resizing overlaps
    /// the cropped RGB and the output, but the packed record has been dropped.
    /// Calculate the larger phase, not the sum of non-overlapping buffers.
    pub(crate) fn memory_plan(&self) -> Result<PreviewMemory> {
        let native_dims = self.record.decoded_rgb_dimensions()?;
        let rgb_bytes = |(w, h): (usize, usize)| {
            w.checked_mul(h)
                .and_then(|n| n.checked_mul(3))
                .ok_or_else(|| image_err("thumbnail byte count overflow"))
        };
        let native = rgb_bytes(native_dims)?;
        let target = self.target.unwrap_or(native_dims);
        let output = rgb_bytes(target)?;
        let packed = self.record.size as usize;
        let decode_peak = packed
            .checked_add(native)
            .ok_or_else(|| image_err("thumbnail working byte count overflow"))?;
        let peak = if target == native_dims {
            decode_peak
        } else {
            decode_peak.max(
                native
                    .checked_add(output)
                    .ok_or_else(|| image_err("thumbnail working byte count overflow"))?,
            )
        };
        Ok(PreviewMemory {
            native_dims,
            native,
            packed,
            output,
            working: peak - output,
        })
    }
}

pub(crate) fn preview_path(mountpoint: &Path, item: &IpodThumbItem) -> Result<std::path::PathBuf> {
    let name = item
        .filename
        .strip_prefix(':')
        .ok_or_else(|| image_err("invalid thumbnail path"))?;
    let (dir, leaf) = match name.split_once(':') {
        Some((prefix, leaf)) if prefix.eq_ignore_ascii_case("Thumbs") => {
            (crate::paths::get_photos_thumb_dir(mountpoint), leaf)
        }
        None => (crate::paths::get_artwork_dir(mountpoint), name),
        _ => return Err(image_err("invalid thumbnail directory")),
    };
    let dir = dir.ok_or_else(|| image_err("missing thumbnail directory"))?;
    if leaf.contains(['/', '\\', ':']) || !leaf.to_ascii_lowercase().ends_with(".ithmb") {
        return Err(image_err("invalid thumbnail filename"));
    }
    let path = crate::paths::get_path(&dir, leaf)
        .ok_or_else(|| image_err("thumbnail file not found"))?
        .canonicalize()?;
    if !path.starts_with(mountpoint.canonicalize()?) || !path.is_file() {
        return Err(image_err("invalid thumbnail file"));
    }
    Ok(path)
}

// GdkPixbuf's bilinear filter uses a 16.16 source step and 16 fractional
// phases. Magnification interpolates adjacent centers. Minification averages
// the source interval covered by a destination pixel.
#[derive(Clone, Copy)]
struct Axis {
    input: usize,
    output: usize,
    step: i64,
}

impl Axis {
    fn new(input: usize, output: usize) -> Self {
        Self {
            input,
            output,
            step: ((input as i64) << 16) / output as i64,
        }
    }

    fn samples(self, dst: usize) -> impl Iterator<Item = (usize, u64)> {
        // For extreme enlargement the fixed-point step loses most or all
        // precision. Compute the center directly in that case.
        let start = dst as i64 * self.step;
        let (phase, unit, span) = if self.step < 16 {
            let center = (2 * dst as i64 + 1) * 8 * self.input as i64 / self.output as i64;
            (center - 8, 16, 16)
        } else if self.output >= self.input {
            ((start + (self.step - 65536) / 2) >> 12, 16, 16)
        } else {
            (
                (start >> 12) * self.output as i64,
                16 * self.output as i64,
                16 * self.input as i64,
            )
        };
        let end = phase + span;
        (phase.div_euclid(unit)..=(end - 1).div_euclid(unit)).map(move |i| {
            let weight = end.min((i + 1) * unit) - phase.max(i * unit);
            (i.clamp(0, self.input as i64 - 1) as usize, weight as u64)
        })
    }
}

pub(crate) fn resize(
    input: &OwnedThumbnailPixels,
    width: usize,
    height: usize,
) -> Result<OwnedThumbnailPixels> {
    let horizontal = Axis::new(input.width, width);
    let vertical = Axis::new(input.height, height);
    let mut pixels = Vec::new();
    pixels
        .try_reserve_exact(width * height * 3)
        .map_err(|_| image_err("unable to allocate preview"))?;
    for y in 0..height {
        for x in 0..width {
            let mut sum = [0u64; 3];
            let mut total = 0;
            for (row, wy) in vertical.samples(y) {
                for (col, wx) in horizontal.samples(x) {
                    let pos = (row * input.width + col) * 3;
                    let weight = wx * wy;
                    for c in 0..3 {
                        sum[c] += weight * u64::from(input.pixels[pos + c]);
                    }
                    total += weight;
                }
            }
            pixels.extend(sum.map(|v| ((v + total / 2) / total) as u8));
        }
    }
    Ok(OwnedThumbnailPixels {
        width,
        height,
        pixels,
        layout: PixelLayout::Rgb,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{IpodGeneration, IpodThumbItem};

    #[test]
    fn preview_matches_gdk_bilinear_samples() {
        // GdkPixbuf scale_simple, GDK_INTERP_BILINEAR, alternating black/red.
        for (src, expected) in [
            (2, &[0, 109, 248][..]),
            (2, &[0, 62, 186, 248]),
            (2, &[0, 16, 109, 217, 248]),
            (3, &[83, 83]),
            (4, &[62, 128, 178]),
            (4, &[124]),
        ] {
            for vertical in [false, true] {
                let dimensions = |n| if vertical { (1, n) } else { (n, 1) };
                let (width, height) = dimensions(src);
                let input = OwnedThumbnailPixels {
                    width,
                    height,
                    layout: PixelLayout::Rgb,
                    pixels: (0..src)
                        .flat_map(|i| [if i % 2 == 0 { 0 } else { 248 }, 0, 0])
                        .collect(),
                };
                let (w, h) = dimensions(expected.len());
                let output = resize(&input, w, h).unwrap();
                assert_eq!(
                    output.pixels,
                    expected.iter().flat_map(|&r| [r, 0, 0]).collect::<Vec<_>>()
                );
            }
        }
    }

    #[test]
    fn preview_checkerboard_matches_gdk_within_one_channel_level() {
        let input = OwnedThumbnailPixels {
            width: 2,
            height: 2,
            layout: PixelLayout::Rgb,
            pixels: vec![0, 0, 0, 248, 248, 248, 248, 248, 248, 0, 0, 0],
        };
        // GdkPixbuf rounds some interior samples differently from edge samples.
        let reference = [0, 109, 248, 109, 122, 139, 248, 140, 0];
        let scaled = resize(&input, 3, 3).unwrap();
        assert_eq!(scaled.pixels.len(), 27);
        for (pixel, expected) in scaled.pixels.chunks_exact(3).zip(reference) {
            assert!(pixel.iter().all(|c| c.abs_diff(expected) <= 1));
        }
    }

    #[test]
    fn native_preview_memory_plan_accounts_for_overlapping_phases() {
        let caps = DeviceCapabilities::new(IpodGeneration::Touch1);
        let mut thumb = Thumb::ipod_new();
        thumb.ipod_add_item(IpodThumbItem {
            format_id: 3006,
            size: 56 * 56 * 2,
            width: 56,
            height: 56,
            ..Default::default()
        });
        let (native, packed) = (56 * 56 * 3, 56 * 56 * 2);
        let plan = |w, h| {
            let plan = thumb
                .preview_request(&caps, w, h)
                .unwrap()
                .memory_plan()
                .unwrap();
            (plan.output, plan.working)
        };
        assert_eq!(plan(0, 0), (native, packed));
        assert_eq!(plan(56, 56), (native, packed));
        let small = 4 * 4 * 3;
        assert_eq!(plan(4, 4), (small, native + packed - small));
        let large = 112 * 112 * 3;
        assert_eq!(plan(112, 112), (large, native));
    }

    #[test]
    fn preview_rejects_excessive_output_before_opening_a_file() {
        let caps = DeviceCapabilities::new(IpodGeneration::Touch1);
        let mut thumb = Thumb::ipod_new();
        thumb.ipod_add_item(IpodThumbItem {
            format_id: 3004,
            width: 1,
            height: 1,
            ..Default::default()
        });
        let result =
            thumb.ipod_preview_with(&caps, i32::MAX, i32::MAX, |_| -> Result<std::fs::File> {
                panic!("oversized preview opened a file")
            });
        assert!(result.is_err());
    }

    #[test]
    fn preview_selects_one_record_and_scales_after_cropping() {
        let caps = DeviceCapabilities::new(IpodGeneration::Touch1);
        let mut thumb = Thumb::ipod_new();
        thumb.ipod_add_item(IpodThumbItem {
            format_id: 3004,
            filename: ":Thumbs:F3004_1.ithmb".into(),
            offset: 8192,
            size: 6160,
            width: 4,
            height: 2,
            horizontal_padding: 2,
            vertical_padding: 1,
            ..Default::default()
        });
        thumb.ipod_add_item(IpodThumbItem {
            format_id: 3009,
            width: 160,
            height: 120,
            ..Default::default()
        });
        let mut data = vec![0; 16384];
        let right = 8192 + (56 + 3) * 2;
        data[right..right + 2].copy_from_slice(&0xfc00u16.to_le_bytes());
        let preview = |w, h| {
            thumb.ipod_preview_with(&caps, w, h, |item| {
                assert_eq!(item.format_id, 3004);
                Ok(std::io::Cursor::new(&data))
            })
        };
        for (w, h) in [(0, 0), (0, 1)] {
            let raw = preview(w, h).unwrap();
            assert_eq!((raw.width, raw.height), (2, 1));
            assert_eq!(raw.pixels, [0, 0, 0, 248, 0, 0]);
        }
        let scaled = preview(4, 2).unwrap();
        assert_eq!((scaled.width, scaled.height), (4, 2));
        assert_eq!(
            scaled.pixels,
            [0, 0, 0, 62, 0, 0, 186, 0, 0, 248, 0, 0].repeat(2)
        );
        assert!(preview(-2, 1).is_err());
    }
}
