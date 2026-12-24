// SPDX-License-Identifier: LGPL-2.1-or-later
//
// Copyright (C) 2026 rpodlib contributors.
// Ported from the gtkpod libgpod library (LGPL-2.1-or-later).
//
// This file is free software; you can redistribute it and/or modify it
// under the terms of the GNU Lesser General Public License as published
// by the Free Software Foundation; either version 2.1 of the License,
// or (at your option) any later version.
//
// This file is distributed in the hope that it will be useful, but
// WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE. See the GNU
// Lesser General Public License for more details.
//
// You should have received a copy of the GNU Lesser General Public
// License along with this code; if not, see <https://www.gnu.org/licenses/>.

//! Automatic preview selection, record decoding and RGB resizing.
use super::{
    image_err, image_format_from_id, DeviceCapabilities, GdkThumbnailProcessor,
    OwnedThumbnailPixels, PixelLayout,
};
use crate::{IpodThumbItem, Result, Thumb};
use std::fs::File;
use std::io::{Read, Seek};
use std::path::Path;
use std::sync::Arc;

const MAX_PREVIEW_PIXELS: usize = 16 * 1024 * 1024;

/// Resources needed by the supported thumbnail storage forms. Supply the
/// mounted device and its capabilities for stored records, and a GdkPixbuf
/// processor for encoded inputs or pixbuf scaling. Native pixbuf reads need
/// neither resource.
#[derive(Clone, Copy, Default)]
pub struct ThumbnailPreviewContext<'a> {
    pub device: Option<(&'a Path, &'a DeviceCapabilities<'a>)>,
    pub processor: Option<&'a GdkThumbnailProcessor>,
}

impl<'a> ThumbnailPreviewContext<'a> {
    fn device(self) -> Result<(&'a Path, &'a DeviceCapabilities<'a>)> {
        self.device
            .ok_or_else(|| image_err("stored thumbnail requires a mounted device"))
    }

    fn processor(self) -> Result<&'a GdkThumbnailProcessor> {
        self.processor
            .ok_or_else(|| image_err("thumbnail requires a GdkPixbuf processor"))
    }
}

impl Thumb {
    /// Decode pending artwork into the RGB layout used by the track cache.
    /// Apply the same decoder and pixbuf scaler as the full-color preview API.
    pub(crate) fn pending_rgb_preview(
        &self,
        width: i32,
        height: i32,
        max_rgb_bytes: Option<usize>,
    ) -> Result<Arc<OwnedThumbnailPixels>> {
        if matches!(self, Self::Pixbuf { .. }) {
            let result =
                self.pixbuf_preview_at_size_with(width, height, |pixels, width, height| {
                    GdkThumbnailProcessor::from_environment()?.scale_pixbuf_rgb(
                        pixels,
                        width,
                        height,
                        max_rgb_bytes,
                    )
                })?;
            let bytes = result
                .width
                .checked_mul(result.height)
                .and_then(|area| area.checked_mul(3))
                .ok_or_else(|| image_err("thumbnail byte count overflow"))?;
            if max_rgb_bytes.is_some_and(|max| bytes > max) {
                return Err(image_err("thumbnail exceeds batch RGB byte budget"));
            }
            if result.layout == PixelLayout::Rgb {
                return Ok(result);
            }
            let mut pixels = Vec::new();
            pixels
                .try_reserve_exact(bytes)
                .map_err(|_| image_err("unable to allocate thumbnail pixels"))?;
            for rgba in result.pixels.chunks_exact(4) {
                pixels.extend_from_slice(&rgba[..3]);
            }
            return Ok(Arc::new(OwnedThumbnailPixels {
                pixels,
                width: result.width,
                height: result.height,
                layout: PixelLayout::Rgb,
            }));
        }
        GdkThumbnailProcessor::from_environment()?
            .preview_encoded(
                self,
                preview_scale_size(width, height)?,
                true,
                max_rgb_bytes,
            )
            .map(Arc::new)
    }

    /// Convert a thumbnail at the requested size, as in
    /// `itdb_thumb_to_pixbuf_at_size`. Each storage form uses its own size
    /// semantics. Returned pixels are owned and preserve alpha when present.
    /// Native pixbuf results share the original pixel buffer.
    pub fn to_pixbuf_at_size(
        &self,
        context: ThumbnailPreviewContext<'_>,
        width: i32,
        height: i32,
    ) -> Result<Arc<OwnedThumbnailPixels>> {
        match self {
            Self::File { .. } | Self::Memory { .. } => self
                .encoded_preview_at_size(context.processor()?, width, height)
                .map(Arc::new),
            Self::Pixbuf { .. } => {
                self.pixbuf_preview_at_size_with(width, height, |pixels, width, height| {
                    context.processor()?.scale_pixbuf(pixels, width, height)
                })
            }
            Self::Ipod { .. } => {
                let (root, caps) = context.device()?;
                self.ipod_preview(root, caps, width, height).map(Arc::new)
            }
        }
    }

    /// Convert all readable variants in database order, or one full-size
    /// preview for a file, memory, or pixbuf-backed thumbnail. This mirrors
    /// `itdb_thumb_to_pixbufs`. Failed stored records are skipped; a failed
    /// single-image decode or missing required resources returns an error.
    pub fn to_pixbufs(
        &self,
        context: ThumbnailPreviewContext<'_>,
    ) -> Result<Vec<Arc<OwnedThumbnailPixels>>> {
        if matches!(self, Self::Ipod { .. }) {
            let (root, caps) = context.device()?;
            Ok(self
                .ipod_previews(root, caps)
                .map(|(_, pixels)| Arc::new(pixels))
                .collect())
        } else {
            self.to_pixbuf_at_size(context, -1, -1)
                .map(|pixels| vec![pixels])
        }
    }

    /// Decode the single full-size preview of a file-backed or memory-backed
    /// thumbnail. RGB and RGBA pixels retain their original orientation and
    /// alpha. Files are read when called. Failed decodes or stored iPod
    /// thumbnails return an error.
    pub fn encoded_preview(
        &self,
        processor: &GdkThumbnailProcessor,
    ) -> Result<OwnedThumbnailPixels> {
        processor.preview_encoded(self, None, false, None)
    }

    /// Decode a file- or memory-backed thumbnail using the requested size.
    /// Files fit within the bounds with their aspect ratio intact. For memory
    /// thumbnails, the bounds are passed directly to the image loader as the
    /// requested output size. Zero or -1 on either axis uses the original size.
    /// Positive requests are limited to 16,777,216 pixels. The preview
    /// preserves RGB or RGBA layout and ignores stored rotation.
    pub fn encoded_preview_at_size(
        &self,
        processor: &GdkThumbnailProcessor,
        width: i32,
        height: i32,
    ) -> Result<OwnedThumbnailPixels> {
        processor.preview_encoded(self, preview_scale_size(width, height)?, false, None)
    }

    /// Scale a pixbuf-backed thumbnail bilinearly to the exact requested size.
    /// A zero or -1 on either axis shares the original pixels. Positive sizes
    /// may change the aspect ratio and are limited to 16,777,216 pixels.
    /// The preview preserves RGB or RGBA layout and ignores stored rotation.
    pub fn pixbuf_preview_at_size(
        &self,
        processor: &GdkThumbnailProcessor,
        width: i32,
        height: i32,
    ) -> Result<Arc<OwnedThumbnailPixels>> {
        self.pixbuf_preview_at_size_with(width, height, |pixels, width, height| {
            processor.scale_pixbuf(pixels, width, height)
        })
    }

    pub(crate) fn pixbuf_preview_at_size_with(
        &self,
        width: i32,
        height: i32,
        scale: impl FnOnce(&OwnedThumbnailPixels, i32, i32) -> Result<OwnedThumbnailPixels>,
    ) -> Result<Arc<OwnedThumbnailPixels>> {
        let pixels = self
            .pixbuf_preview()
            .ok_or_else(|| image_err("expected a pixbuf-backed thumbnail"))?;
        match preview_scale_size(width, height)? {
            Some((width, height)) => scale(&pixels, width, height).map(Arc::new),
            None => Ok(pixels),
        }
    }

    /// Select and load a preview from a mounted device. Zero or -1 on either
    /// axis returns the selected image at its native, cropped size.
    pub fn ipod_preview(
        &self,
        mountpoint: &Path,
        caps: &DeviceCapabilities<'_>,
        width: i32,
        height: i32,
    ) -> Result<OwnedThumbnailPixels> {
        self.ipod_preview_with(caps, width, height, |item| open_preview(mountpoint, item))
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

    /// Read one on-device thumbnail at its native cropped size using its
    /// index in [Self::ipod_items].
    pub fn ipod_preview_at(
        &self,
        mountpoint: &Path,
        caps: &DeviceCapabilities<'_>,
        index: usize,
    ) -> Result<OwnedThumbnailPixels> {
        let item = self
            .ipod_items()
            .get(index)
            .ok_or_else(|| image_err("thumbnail item index out of bounds"))?;
        let record = preview_record(caps, item)?;
        record.read_ithmb(&mut open_preview(mountpoint, item)?)
    }

    /// Yield each readable stored variant in database order as its item
    /// index and native cropped RGB pixels. Files are opened on demand.
    /// Failed records are skipped, as in libgpod's stored-thumbnail list.
    /// Use [Self::ipod_preview_at] to inspect an individual error.
    pub fn ipod_previews<'a>(
        &'a self,
        mountpoint: &'a Path,
        caps: &'a DeviceCapabilities<'_>,
    ) -> impl Iterator<Item = (usize, OwnedThumbnailPixels)> + 'a {
        self.ipod_previews_with(caps, |item| open_preview(mountpoint, item))
    }

    /// Like [Self::ipod_previews], using a callback that opens the complete
    /// seekable source for each applicable record.
    pub fn ipod_previews_with<'a, R: Read + Seek>(
        &'a self,
        caps: &'a DeviceCapabilities<'_>,
        mut open: impl FnMut(&IpodThumbItem) -> Result<R> + 'a,
    ) -> impl Iterator<Item = (usize, OwnedThumbnailPixels)> + 'a {
        self.ipod_items()
            .iter()
            .enumerate()
            .filter_map(move |(index, item)| {
                let record = preview_record(caps, item).ok()?;
                let pixels = record.read_ithmb(&mut open(item).ok()?).ok()?;
                Some((index, pixels))
            })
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
        let record = preview_record(caps, item)?;
        let scale = width > 0 && height > 0;
        let (w, h) = (plan.width as usize, plan.height as usize);
        if scale && w.checked_mul(h).is_none_or(|n| n > MAX_PREVIEW_PIXELS) {
            return Err(image_err("preview exceeds 16 megapixel allocation limit"));
        }
        Ok(PreviewRequest {
            item,
            record,
            target: scale.then_some((w, h)),
        })
    }
}

impl crate::Artwork {
    /// Retrieve the thumbnail using the unified preview API. Missing artwork
    /// returns None; a retrieval error remains distinguishable.
    pub fn get_pixbuf(
        &self,
        context: ThumbnailPreviewContext<'_>,
        width: i32,
        height: i32,
    ) -> Result<Option<Arc<OwnedThumbnailPixels>>> {
        self.thumbnail
            .as_ref()
            .map(|thumb| thumb.to_pixbuf_at_size(context, width, height))
            .transpose()
    }
}

fn preview_scale_size(width: i32, height: i32) -> Result<Option<(i32, i32)>> {
    if matches!(width, -1 | 0) || matches!(height, -1 | 0) {
        return Ok(None);
    }
    if width < 0 || height < 0 {
        return Err(image_err("invalid preview dimensions"));
    }
    if (width as usize)
        .checked_mul(height as usize)
        .is_none_or(|area| area > MAX_PREVIEW_PIXELS)
    {
        return Err(image_err("preview exceeds 16 megapixel allocation limit"));
    }
    Ok(Some((width, height)))
}

fn preview_record(
    caps: &DeviceCapabilities<'_>,
    item: &IpodThumbItem,
) -> Result<super::IpodImageItem> {
    let format = image_format_from_id(caps, item.format_id)
        .or_else(|| {
            caps.chapter_image_formats()
                .into_iter()
                .find(|f| f.format_id == item.format_id)
        })
        .ok_or_else(|| image_err("unknown thumbnail format"))?;
    item.image_item(&format)
}

fn open_preview(mountpoint: &Path, item: &IpodThumbItem) -> Result<File> {
    Ok(File::open(preview_path(mountpoint, item)?)?)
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
    fn unified_pixbuf_previews_need_no_device_or_decoder_for_native_pixels() {
        let thumb = Thumb::new_from_pixels(OwnedThumbnailPixels {
            pixels: vec![20, 40, 60, 128, 80, 100, 120, 0],
            width: 2,
            height: 1,
            layout: PixelLayout::Rgba,
        })
        .unwrap();
        let context = ThumbnailPreviewContext::default();
        let original = thumb.pixbuf_preview().unwrap();
        let list = thumb.to_pixbufs(context).unwrap();
        assert_eq!(list.len(), 1);
        assert!(Arc::ptr_eq(&original, &list[0]));
        assert!(Arc::ptr_eq(
            &original,
            &thumb.to_pixbuf_at_size(context, -1, 200).unwrap()
        ));
        assert!(thumb.to_pixbuf_at_size(context, 4, 4).is_err());
        assert!(Thumb::new_from_data([1]).to_pixbufs(context).is_err());
        let stored = Thumb::ipod_new();
        assert!(stored.to_pixbufs(context).is_err());
        assert!(stored.to_pixbuf_at_size(context, 0, 0).is_err());
    }

    #[test]
    fn pixbuf_preview_shares_full_size_pixels_after_thumbnail_is_dropped() {
        let pixels = OwnedThumbnailPixels {
            pixels: vec![20, 40, 60, 128, 80, 100, 120, 0],
            width: 2,
            height: 1,
            layout: PixelLayout::Rgba,
        };
        let mut thumb = Thumb::new_from_pixels(pixels.clone()).unwrap();
        thumb.set_rotation(90);
        let duplicate = thumb.clone();
        let preview = thumb.pixbuf_preview().unwrap();
        let second = duplicate.pixbuf_preview().unwrap();
        assert!(std::sync::Arc::ptr_eq(&preview, &second));
        drop(thumb);
        drop(duplicate);
        assert_eq!(*preview, pixels);
        assert!(Thumb::new_from_data([1]).pixbuf_preview().is_none());
    }

    #[test]
    fn pixbuf_thumbnail_rejects_empty_or_inconsistent_pixels() {
        for (width, height) in [(0, 1), (2, 1), (usize::MAX, 2)] {
            let pixels = OwnedThumbnailPixels {
                pixels: vec![20, 40, 60],
                width,
                height,
                layout: PixelLayout::Rgb,
            };
            assert!(Thumb::new_from_pixels(pixels).is_err());
        }
    }

    #[test]
    fn pixbuf_size_checks_run_before_the_scaler() {
        let thumb = Thumb::new_from_pixels(OwnedThumbnailPixels {
            pixels: vec![20, 40, 60],
            width: 1,
            height: 1,
            layout: PixelLayout::Rgb,
        })
        .unwrap();
        let original = thumb.pixbuf_preview().unwrap();
        let unexpected_scale = |_: &OwnedThumbnailPixels, _, _| panic!("scaler called");
        for (width, height) in [(0, 3), (3, 0), (3, -1), (-1, -2)] {
            let preview = thumb
                .pixbuf_preview_at_size_with(width, height, unexpected_scale)
                .unwrap();
            assert!(Arc::ptr_eq(&preview, &original));
        }
        for (width, height) in [(-2, 3), (4097, 4096), (i32::MAX, i32::MAX)] {
            assert!(thumb
                .pixbuf_preview_at_size_with(width, height, unexpected_scale)
                .is_err());
        }
        assert!(Thumb::new_from_data([1])
            .pixbuf_preview_at_size_with(0, 0, unexpected_scale)
            .is_err());
    }

    #[test]
    fn stored_previews_keep_item_order_and_skip_unreadable_records() {
        let caps = DeviceCapabilities::new(IpodGeneration::Touch1);
        let mut thumb = Thumb::ipod_new();
        for (format_id, offset, width) in [
            (3004, 0, 1),
            (3004, 16384, 2),
            (3004, 8192, 2),
            (9999, 0, 1),
        ] {
            thumb.ipod_add_item(IpodThumbItem {
                format_id,
                offset,
                size: 6160,
                width,
                height: 1,
                ..Default::default()
            });
        }
        let mut bytes = vec![0; 8192 + 6160];
        bytes[..2].copy_from_slice(&0xfc00u16.to_le_bytes());
        bytes[8192..8194].copy_from_slice(&0x801fu16.to_le_bytes());
        let opened = std::cell::RefCell::new(Vec::new());
        let mut previews = thumb.ipod_previews_with(&caps, |item| {
            opened.borrow_mut().push(item.offset);
            Ok(std::io::Cursor::new(&bytes))
        });
        assert!(opened.borrow().is_empty());
        let (index, rgb) = previews.next().unwrap();
        assert_eq!((index, rgb.width, rgb.height), (0, 1, 1));
        assert_eq!(rgb.pixels, [248, 0, 0]);
        assert_eq!(*opened.borrow(), [0]);
        let (index, rgb) = previews.next().unwrap();
        assert_eq!((index, rgb.width, rgb.height), (2, 2, 1));
        assert_eq!(rgb.pixels, [0, 0, 248, 0, 0, 0]);
        assert!(previews.next().is_none());
        assert_eq!(*opened.borrow(), [0, 16384, 8192]);
        assert!(Thumb::new_from_data([1])
            .ipod_previews_with(&caps, |_| -> Result<std::fs::File> {
                panic!("a pending thumbnail has no stored records")
            })
            .next()
            .is_none());
    }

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
