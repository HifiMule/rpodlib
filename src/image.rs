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

//! Image and thumbnail helpers ported from libgpod's artwork path.
//!
//! This module covers the bounded, format-level part of `db-image-parser.c`
//! and `itdb_thumb.c`: resolving `mhni` records to known device image formats
//! and exposing byte-order semantics for `ItdbThumbFormat`. The ithmb decoder
//! reads packed records and applies the visible crop from `itdb_artwork.c`.

mod ithmb;
pub(crate) mod preview;
pub use preview::ThumbnailPreviewContext;

use crate::device::DeviceCapabilities;
pub use crate::gdk_pixbuf::GdkThumbnailProcessor;
mod scale;
pub(crate) use scale::ThumbnailScaler;
use crate::sysinfo::{ArtworkFormat, ThumbFormat};
use crate::{Error, ErrorKind, Result};

/// Layout of the decoded, 8-bit-per-channel source pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelLayout {
    Rgb,
    Rgba,
}

/// Decoded pixels to pack into an iPod thumbnail. Rows may contain padding.
pub struct ThumbnailPixels<'a> {
    pub pixels: &'a [u8],
    pub width: usize,
    pub height: usize,
    pub row_stride: usize,
    pub layout: PixelLayout,
}

/// Rotation angles follow GdkPixbuf: 90 and 270 degrees are counterclockwise.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThumbnailRotation {
    None,
    Counterclockwise90,
    HalfTurn,
    Counterclockwise270,
}

/// Owned, tightly packed 8-bit RGB or RGBA thumbnail pixels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnedThumbnailPixels {
    pub pixels: Vec<u8>,
    pub width: usize,
    pub height: usize,
    pub layout: PixelLayout,
}

/// Output dimensions and offsets used by libgpod's GdkPixbuf scale step.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ThumbnailScalePlan {
    pub width: u32,
    pub height: u32,
    pub offset_x: i32,
    pub offset_y: i32,
    pub scale_x: f64,
    pub scale_y: f64,
}

/// Calculate libgpod's fit-or-center-crop geometry. This plans the transform;
/// bilinear pixel resampling is a separate step.
pub fn thumbnail_scale_plan(
    input_width: u32,
    input_height: u32,
    target_width: u32,
    target_height: u32,
    crop: bool,
) -> Result<ThumbnailScalePlan> {
    if [input_width, input_height, target_width, target_height]
        .iter()
        .any(|&v| v == 0 || v > i32::MAX as u32)
    {
        return Err(crate::Error::parse(
            ErrorKind::Image,
            "invalid scaling dimensions",
        ));
    }
    let width_scale = f64::from(target_width) / f64::from(input_width);
    let height_scale = f64::from(target_height) / f64::from(input_height);
    if crop {
        let scale = width_scale.max(height_scale);
        let x = ((f64::from(target_width) - f64::from(input_width) * scale) / 2.0).round();
        let y = ((f64::from(target_height) - f64::from(input_height) * scale) / 2.0).round();
        if x < i32::MIN as f64 || y < i32::MIN as f64 {
            return Err(crate::Error::parse(
                ErrorKind::Image,
                "crop offset overflow",
            ));
        }
        Ok(ThumbnailScalePlan {
            width: target_width,
            height: target_height,
            offset_x: x as i32,
            offset_y: y as i32,
            scale_x: scale,
            scale_y: scale,
        })
    } else {
        let (width, height) = if width_scale < height_scale {
            (
                target_width,
                (f64::from(input_height) * width_scale)
                    .ceil()
                    .min(f64::from(target_height)) as u32,
            )
        } else if width_scale > height_scale {
            (
                (f64::from(input_width) * height_scale)
                    .ceil()
                    .min(f64::from(target_width)) as u32,
                target_height,
            )
        } else {
            (target_width, target_height)
        };
        Ok(ThumbnailScalePlan {
            width,
            height,
            offset_x: 0,
            offset_y: 0,
            scale_x: f64::from(width) / f64::from(input_width),
            scale_y: f64::from(height) / f64::from(input_height),
        })
    }
}

impl OwnedThumbnailPixels {
    pub fn as_view(&self) -> ThumbnailPixels<'_> {
        let channels = match self.layout {
            PixelLayout::Rgb => 3,
            PixelLayout::Rgba => 4,
        };
        ThumbnailPixels {
            pixels: &self.pixels,
            width: self.width,
            height: self.height,
            row_stride: self.width.saturating_mul(channels),
            layout: self.layout,
        }
    }
}

/// Rotate decoded RGB/RGBA pixels by a right angle, preserving alpha.
pub fn rotate_thumbnail_pixels(
    image: &ThumbnailPixels<'_>,
    rotation: ThumbnailRotation,
) -> Result<OwnedThumbnailPixels> {
    let channels = match image.layout {
        PixelLayout::Rgb => 3usize,
        PixelLayout::Rgba => 4usize,
    };
    let row_len = image
        .width
        .checked_mul(channels)
        .ok_or_else(|| crate::Error::parse(ErrorKind::Image, "source row overflow"))?;
    let required = image
        .height
        .checked_sub(1)
        .and_then(|n| n.checked_mul(image.row_stride))
        .and_then(|n| n.checked_add(row_len));
    if image.width == 0
        || image.height == 0
        || image.row_stride < row_len
        || required.is_none_or(|n| n > image.pixels.len())
    {
        return Err(crate::Error::parse(
            ErrorKind::Image,
            "invalid thumbnail dimensions or pixel buffer",
        ));
    }
    let (width, height) = match rotation {
        ThumbnailRotation::Counterclockwise90 | ThumbnailRotation::Counterclockwise270 => {
            (image.height, image.width)
        }
        _ => (image.width, image.height),
    };
    let size = width
        .checked_mul(height)
        .and_then(|n| n.checked_mul(channels))
        .ok_or_else(|| crate::Error::parse(ErrorKind::Image, "rotated thumbnail size overflow"))?;
    let mut pixels = Vec::new();
    pixels.try_reserve_exact(size).map_err(|_| {
        crate::Error::parse(ErrorKind::Image, "unable to allocate rotated thumbnail")
    })?;
    pixels.resize(size, 0);
    for y in 0..image.height {
        for x in 0..image.width {
            let (dx, dy) = match rotation {
                ThumbnailRotation::None => (x, y),
                ThumbnailRotation::Counterclockwise90 => (y, image.width - 1 - x),
                ThumbnailRotation::HalfTurn => (image.width - 1 - x, image.height - 1 - y),
                ThumbnailRotation::Counterclockwise270 => (image.height - 1 - y, x),
            };
            let source = y * image.row_stride + x * channels;
            let target = (dy * width + dx) * channels;
            pixels[target..target + channels]
                .copy_from_slice(&image.pixels[source..source + channels]);
        }
    }
    Ok(OwnedThumbnailPixels {
        pixels,
        width,
        height,
        layout: image.layout,
    })
}

/// Selects libgpod's artwork or photo thumbnail filename convention.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IthmbKind {
    Artwork,
    Photo,
}

/// Builds one `.ithmb` file from already-scaled RGB thumbnails.
///
/// The returned item metadata can be placed in an ArtworkDB or PhotoDB.
/// File splitting, image decoding, rotation and scaling remain caller duties.
pub struct IthmbBuilder {
    format: ArtworkFormat,
    filename: String,
    bytes: Vec<u8>,
}

impl IthmbBuilder {
    pub fn new(format: ArtworkFormat, index: u32, kind: IthmbKind) -> Result<Self> {
        if index == 0 {
            return Err(crate::Error::parse(
                ErrorKind::Image,
                "thumbnail file index must start at one",
            ));
        }
        let prefix = match kind {
            IthmbKind::Artwork => ":",
            IthmbKind::Photo => ":Thumbs:",
        };
        let filename = format!("{prefix}F{}_{}.ithmb", format.format_id, index);
        Ok(Self {
            format,
            filename,
            bytes: Vec::new(),
        })
    }

    /// Append one centered image and return its on-device thumbnail metadata.
    pub fn push(&mut self, image: &ThumbnailPixels<'_>) -> Result<crate::artwork::IpodThumbItem> {
        let width = usize::try_from(self.format.width)
            .map_err(|_| crate::Error::parse(ErrorKind::Image, "invalid target width"))?;
        let height = usize::try_from(self.format.height)
            .map_err(|_| crate::Error::parse(ErrorKind::Image, "invalid target height"))?;
        let hpad = width
            .checked_sub(image.width)
            .ok_or_else(|| crate::Error::parse(ErrorKind::Image, "image exceeds target width"))?
            / 2;
        let vpad = height
            .checked_sub(image.height)
            .ok_or_else(|| crate::Error::parse(ErrorKind::Image, "image exceeds target height"))?
            / 2;
        let packed = match self.format.format {
            ThumbFormat::UyvyLe
            | ThumbFormat::UyvyBe
            | ThumbFormat::I420Le
            | ThumbFormat::I420Be => pack_yuv_thumbnail(image, &self.format, hpad, vpad)?,
            ThumbFormat::Rgb888Le
            | ThumbFormat::Rgb888Le90
            | ThumbFormat::Rgb888Be
            | ThumbFormat::Rgb888Be90 => pack_rgb888_thumbnail(image, &self.format, hpad, vpad)?,
            _ => pack_rgb_thumbnail(image, &self.format, hpad, vpad)?,
        };
        self.append_packed(image, hpad, vpad, packed)
    }

    /// Append UYVY using a caller-specified logical canvas inside this
    /// builder's even physical canvas. The logical dimensions must round up
    /// to exactly the physical dimensions in the artwork format.
    pub fn push_logical_uyvy(
        &mut self,
        image: &ThumbnailPixels<'_>,
        logical_width: usize,
        logical_height: usize,
    ) -> Result<crate::artwork::IpodThumbItem> {
        let hpad = logical_width
            .checked_sub(image.width)
            .ok_or_else(|| image_err("image exceeds logical width"))?
            / 2;
        let vpad = logical_height
            .checked_sub(image.height)
            .ok_or_else(|| image_err("image exceeds logical height"))?
            / 2;
        let mut logical_format = self.format.clone();
        logical_format.width =
            i32::try_from(logical_width).map_err(|_| image_err("invalid logical width"))?;
        logical_format.height =
            i32::try_from(logical_height).map_err(|_| image_err("invalid logical height"))?;
        let packed = pack_uyvy_padded_canvas(image, &logical_format, hpad, vpad)?;
        if i32::try_from(packed.stored_width).ok() != Some(self.format.width)
            || i32::try_from(packed.stored_height).ok() != Some(self.format.height)
        {
            return Err(image_err(
                "logical UYVY canvas does not match the physical device format",
            ));
        }
        self.append_packed(image, hpad, vpad, packed.bytes)
    }

    fn append_packed(
        &mut self,
        image: &ThumbnailPixels<'_>,
        hpad: usize,
        vpad: usize,
        packed: Vec<u8>,
    ) -> Result<crate::artwork::IpodThumbItem> {
        let slot_size = match self.format.padding {
            0 => packed.len(),
            n if n > 0 && n as usize >= packed.len() => n as usize,
            _ => {
                return Err(crate::Error::parse(
                    ErrorKind::Image,
                    "thumbnail slot is smaller than packed image",
                ))
            }
        };
        let offset = u32::try_from(self.bytes.len())
            .map_err(|_| crate::Error::parse(ErrorKind::Image, "thumbnail offset overflow"))?;
        let end = self
            .bytes
            .len()
            .checked_add(slot_size)
            .filter(|n| *n <= u32::MAX as usize)
            .ok_or_else(|| crate::Error::parse(ErrorKind::Image, "thumbnail file size overflow"))?;
        let item = crate::artwork::IpodThumbItem {
            filename: self.filename.clone(),
            format_id: self.format.format_id,
            offset,
            size: packed.len() as u32,
            width: i16::try_from(hpad + image.width)
                .map_err(|_| crate::Error::parse(ErrorKind::Image, "thumbnail width overflow"))?,
            height: i16::try_from(vpad + image.height)
                .map_err(|_| crate::Error::parse(ErrorKind::Image, "thumbnail height overflow"))?,
            horizontal_padding: i16::try_from(hpad).map_err(|_| {
                crate::Error::parse(ErrorKind::Image, "horizontal padding overflow")
            })?,
            vertical_padding: i16::try_from(vpad)
                .map_err(|_| crate::Error::parse(ErrorKind::Image, "vertical padding overflow"))?,
            ..crate::artwork::IpodThumbItem::default()
        };
        self.bytes.try_reserve_exact(slot_size).map_err(|_| {
            crate::Error::parse(ErrorKind::Image, "unable to allocate thumbnail file")
        })?;
        self.bytes.extend_from_slice(&packed);
        self.bytes.resize(end, 0);
        Ok(item)
    }

    /// Decode or borrow, rotate and scale a pending thumbnail with
    /// GdkPixbuf, then append its packed pixels to this file.
    pub fn push_thumb(
        &mut self,
        processor: &GdkThumbnailProcessor,
        thumb: &crate::artwork::Thumb,
    ) -> Result<crate::artwork::IpodThumbItem> {
        self.push_scaled(ThumbnailScaler::Gdk(processor), thumb)
    }

    pub(crate) fn push_scaled(
        &mut self,
        scaler: ThumbnailScaler<'_>,
        thumb: &crate::artwork::Thumb,
    ) -> Result<crate::artwork::IpodThumbItem> {
        let image = scaler.transform_thumb(thumb, &self.format)?;
        self.push(&image.as_view())
    }

    /// Decode and scale a pending thumbnail to a caller-specified logical
    /// UYVY canvas, then pack it into the builder's physical canvas.
    pub fn push_thumb_logical_uyvy(
        &mut self,
        processor: &GdkThumbnailProcessor,
        thumb: &crate::artwork::Thumb,
        logical_width: usize,
        logical_height: usize,
    ) -> Result<crate::artwork::IpodThumbItem> {
        let scaler = ThumbnailScaler::Gdk(processor);
        self.push_scaled_logical_uyvy(scaler, thumb, logical_width, logical_height)
    }

    pub(crate) fn push_scaled_logical_uyvy(
        &mut self,
        scaler: ThumbnailScaler<'_>,
        thumb: &crate::artwork::Thumb,
        logical_width: usize,
        logical_height: usize,
    ) -> Result<crate::artwork::IpodThumbItem> {
        let mut logical_format = self.format.clone();
        logical_format.width =
            i32::try_from(logical_width).map_err(|_| image_err("invalid logical width"))?;
        logical_format.height =
            i32::try_from(logical_height).map_err(|_| image_err("invalid logical height"))?;
        let image = scaler.transform_thumb(thumb, &logical_format)?;
        self.push_logical_uyvy(&image.as_view(), logical_width, logical_height)
    }

    /// The encoded file bytes, including any per-image slot padding.
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// The iPod-style filename stored in thumbnail metadata.
    pub fn filename(&self) -> &str {
        &self.filename
    }

    /// Consume the builder and return its encoded file bytes.
    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }
}

/// Pack libgpod's RGB888 representation. Its C pixel helper returns a 16-bit
/// value even though the destination has 32-bit slots, so this deliberately
/// preserves the C writer's truncation and host-byte-order behavior.
pub fn pack_rgb888_thumbnail(
    image: &ThumbnailPixels<'_>,
    format: &ArtworkFormat,
    horizontal_padding: usize,
    vertical_padding: usize,
) -> Result<Vec<u8>> {
    let little = match format.format {
        ThumbFormat::Rgb888Le | ThumbFormat::Rgb888Le90 => true,
        ThumbFormat::Rgb888Be | ThumbFormat::Rgb888Be90 => false,
        _ => {
            return Err(crate::Error::parse(
                ErrorKind::Image,
                "unsupported RGB888 thumbnail format",
            ))
        }
    };
    let width = usize::try_from(format.width)
        .map_err(|_| crate::Error::parse(ErrorKind::Image, "invalid target width"))?;
    let height = usize::try_from(format.height)
        .map_err(|_| crate::Error::parse(ErrorKind::Image, "invalid target height"))?;
    let channels = match image.layout {
        PixelLayout::Rgb => 3usize,
        PixelLayout::Rgba => 4usize,
    };
    let row_len = image
        .width
        .checked_mul(channels)
        .ok_or_else(|| crate::Error::parse(ErrorKind::Image, "source row overflow"))?;
    let required = image
        .height
        .checked_sub(1)
        .and_then(|n| n.checked_mul(image.row_stride))
        .and_then(|n| n.checked_add(row_len));
    if width == 0
        || height == 0
        || image.width == 0
        || image.height == 0
        || image.row_stride < row_len
        || required.is_none_or(|n| n > image.pixels.len())
        || horizontal_padding
            .checked_add(image.width)
            .is_none_or(|n| n > width)
        || vertical_padding
            .checked_add(image.height)
            .is_none_or(|n| n > height)
    {
        return Err(crate::Error::parse(
            ErrorKind::Image,
            "invalid thumbnail dimensions or pixel buffer",
        ));
    }
    let size = width
        .checked_mul(height)
        .and_then(|n| n.checked_mul(4))
        .filter(|n| *n < u32::MAX as usize)
        .ok_or_else(|| crate::Error::parse(ErrorKind::Image, "thumbnail size overflow"))?;
    let mut output = Vec::new();
    output
        .try_reserve_exact(size)
        .map_err(|_| crate::Error::parse(ErrorKind::Image, "unable to allocate thumbnail"))?;
    for y in 0..height {
        for x in 0..width {
            let (rgb, alpha) = if y >= vertical_padding
                && y - vertical_padding < image.height
                && x >= horizontal_padding
                && x - horizontal_padding < image.width
            {
                let offset =
                    (y - vertical_padding) * image.row_stride + (x - horizontal_padding) * channels;
                (&image.pixels[offset..offset + channels], 255)
            } else {
                (&format.back_color[..], format.back_color[3])
            };
            let argb = (u32::from(alpha) << 24)
                | (u32::from(rgb[0]) << 16)
                | (u32::from(rgb[1]) << 8)
                | u32::from(rgb[2]);
            let converted = if little {
                u32::from_le(argb)
            } else {
                u32::from_be(argb)
            };
            output.extend_from_slice(&u32::from(converted as u16).to_ne_bytes());
        }
    }
    Ok(output)
}

fn check_i420_chroma(width: usize, height: usize, area: usize, size: usize) -> Result<()> {
    let last = ((height - 1) / 2)
        .checked_mul(width / 2)
        .and_then(|n| n.checked_add((width - 1) / 2))
        .and_then(|n| n.checked_add(area + area / 4));
    if last.is_none_or(|n| n >= size) {
        return Err(crate::Error::parse(
            ErrorKind::Image,
            "I420 chroma exceeds thumbnail buffer",
        ));
    }
    Ok(())
}

/// Pack an already-scaled image in libgpod's UYVY or I420 layout.
/// UYVY requires an even width. Odd sizes follow libgpod's overlapping plane
/// or field offsets, which can lose color data. Padding is black and I420's
/// unused tail is zeroed; the C writer leaves these bytes uninitialized.
/// Source rows use their stride, including for I420 where C ignores padding.
pub fn pack_yuv_thumbnail(
    image: &ThumbnailPixels<'_>,
    format: &ArtworkFormat,
    horizontal_padding: usize,
    vertical_padding: usize,
) -> Result<Vec<u8>> {
    let planar = match format.format {
        ThumbFormat::I420Le | ThumbFormat::I420Be => true,
        ThumbFormat::UyvyLe | ThumbFormat::UyvyBe => false,
        _ => {
            return Err(crate::Error::parse(
                ErrorKind::Image,
                "unsupported YUV thumbnail format",
            ))
        }
    };
    let width = usize::try_from(format.width)
        .map_err(|_| crate::Error::parse(ErrorKind::Image, "invalid target width"))?;
    let height = usize::try_from(format.height)
        .map_err(|_| crate::Error::parse(ErrorKind::Image, "invalid target height"))?;
    let channels = match image.layout {
        PixelLayout::Rgb => 3usize,
        PixelLayout::Rgba => 4usize,
    };
    let row_len = image
        .width
        .checked_mul(channels)
        .ok_or_else(|| crate::Error::parse(ErrorKind::Image, "source row overflow"))?;
    let required = image
        .height
        .checked_sub(1)
        .and_then(|n| n.checked_mul(image.row_stride))
        .and_then(|n| n.checked_add(row_len));
    if width == 0
        || height == 0
        || (!planar && width % 2 != 0)
        || image.width == 0
        || image.height == 0
        || horizontal_padding
            .checked_add(image.width)
            .is_none_or(|n| n > width)
        || vertical_padding
            .checked_add(image.height)
            .is_none_or(|n| n > height)
        || image.row_stride < row_len
        || required.is_none_or(|n| n > image.pixels.len())
    {
        return Err(crate::Error::parse(
            ErrorKind::Image,
            "YUV packing requires a valid canvas (and an even UYVY width)",
        ));
    }
    let area = width
        .checked_mul(height)
        .ok_or_else(|| crate::Error::parse(ErrorKind::Image, "YUV size overflow"))?;
    let size = area
        .checked_mul(2)
        .filter(|n| *n < u32::MAX as usize)
        .ok_or_else(|| crate::Error::parse(ErrorKind::Image, "YUV size overflow"))?;
    if planar {
        check_i420_chroma(width, height, area, size)?;
    }
    let mut output = Vec::new();
    output
        .try_reserve_exact(size)
        .map_err(|_| crate::Error::parse(ErrorKind::Image, "unable to allocate YUV thumbnail"))?;
    output.resize(size, 0);
    let components = |x: usize, y: usize| {
        let (r, g, b) = if x >= horizontal_padding
            && x - horizontal_padding < image.width
            && y >= vertical_padding
            && y - vertical_padding < image.height
        {
            let offset =
                (y - vertical_padding) * image.row_stride + (x - horizontal_padding) * channels;
            (
                i32::from(image.pixels[offset]),
                i32::from(image.pixels[offset + 1]),
                i32::from(image.pixels[offset + 2]),
            )
        } else {
            (0, 0, 0)
        };
        let y = ((66 * r + 129 * g + 25 * b + 128) >> 8) + 16;
        let u = ((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128;
        let v = ((112 * r - 94 * g - 18 * b + 128) >> 8) + 128;
        (y as u8, u as u8, v as u8)
    };
    if planar {
        for y in 0..height {
            for x in 0..width {
                let (luma, u, v) = components(x, y);
                output[y * width + x] = luma;
                let chroma = (y / 2) * (width / 2) + x / 2;
                output[area + chroma] = u;
                output[area + area / 4 + chroma] = v;
            }
        }
    } else {
        for y in 0..height {
            let row = if y % 2 == 0 {
                (y / 2) * width * 2
            } else {
                area + (y / 2) * width * 2
            };
            for x in (0..width).step_by(2) {
                let (y0, u, v) = components(x, y);
                let (y1, _, _) = components(x + 1, y);
                output[row + x * 2..row + x * 2 + 4].copy_from_slice(&[u, y0, v, y1]);
            }
        }
    }
    Ok(output)
}

/// A UYVY image stored in an even-sized physical canvas.
///
/// `logical_width` and `logical_height` describe the requested canvas;
/// `stored_width` and `stored_height` include a black right column and/or
/// bottom row when needed. Rows use libgpod's even-field-first ordering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaddedUyvyThumbnail {
    pub logical_width: usize,
    pub logical_height: usize,
    pub stored_width: usize,
    pub stored_height: usize,
    pub bytes: Vec<u8>,
}

/// Pack UYVY with an explicit even physical canvas for an odd logical size.
///
/// This layout is useful only when the consumer agrees to the returned stored
/// dimensions. It is not automatically used for an odd-sized device format:
/// libgpod does not define a safe on-device odd-width representation.
pub fn pack_uyvy_padded_canvas(
    image: &ThumbnailPixels<'_>,
    format: &ArtworkFormat,
    horizontal_padding: usize,
    vertical_padding: usize,
) -> Result<PaddedUyvyThumbnail> {
    if !matches!(format.format, ThumbFormat::UyvyLe | ThumbFormat::UyvyBe) {
        return Err(image_err("padded canvas requires a UYVY format"));
    }
    let width = usize::try_from(format.width).map_err(|_| image_err("invalid target width"))?;
    let height = usize::try_from(format.height).map_err(|_| image_err("invalid target height"))?;
    if width == 0
        || height == 0
        || horizontal_padding
            .checked_add(image.width)
            .is_none_or(|n| n > width)
        || vertical_padding
            .checked_add(image.height)
            .is_none_or(|n| n > height)
    {
        return Err(image_err("image does not fit the logical UYVY canvas"));
    }
    let stored_width = width
        .checked_add(width % 2)
        .ok_or_else(|| image_err("UYVY width overflow"))?;
    let stored_height = height
        .checked_add(height % 2)
        .ok_or_else(|| image_err("UYVY height overflow"))?;
    let mut physical_format = format.clone();
    physical_format.width =
        i32::try_from(stored_width).map_err(|_| image_err("UYVY width overflow"))?;
    physical_format.height =
        i32::try_from(stored_height).map_err(|_| image_err("UYVY height overflow"))?;
    let bytes = pack_yuv_thumbnail(
        image,
        &physical_format,
        horizontal_padding,
        vertical_padding,
    )?;
    Ok(PaddedUyvyThumbnail {
        logical_width: width,
        logical_height: height,
        stored_width,
        stored_height,
        bytes,
    })
}

/// Pack already-scaled and rotated RGB/RGBA pixels as a padded RGB565,
/// RGB555 or recursively arranged RGB555 iPod thumbnail.
///
/// `horizontal_padding` and `vertical_padding` place the image within the
/// target canvas. Scaling, rotation, image decoding and `.ithmb` file layout
/// are separate steps. Source alpha is ignored, matching libgpod's packer.
pub fn pack_rgb_thumbnail(
    image: &ThumbnailPixels<'_>,
    format: &ArtworkFormat,
    horizontal_padding: usize,
    vertical_padding: usize,
) -> Result<Vec<u8>> {
    let (rgb555, little, recursive) = match format.format {
        ThumbFormat::Rgb565Le | ThumbFormat::Rgb565Le90 => (false, true, false),
        ThumbFormat::Rgb565Be | ThumbFormat::Rgb565Be90 => (false, false, false),
        ThumbFormat::Rgb555Le | ThumbFormat::Rgb555Le90 => (true, true, false),
        ThumbFormat::Rgb555Be | ThumbFormat::Rgb555Be90 => (true, false, false),
        ThumbFormat::RecRgb555Le | ThumbFormat::RecRgb555Le90 => (true, true, true),
        ThumbFormat::RecRgb555Be | ThumbFormat::RecRgb555Be90 => (true, false, true),
        _ => {
            return Err(crate::Error::parse(
                ErrorKind::Image,
                "unsupported thumbnail packing format",
            ))
        }
    };
    let width = usize::try_from(format.width)
        .map_err(|_| crate::Error::parse(ErrorKind::Image, "invalid target width"))?;
    let height = usize::try_from(format.height)
        .map_err(|_| crate::Error::parse(ErrorKind::Image, "invalid target height"))?;
    let alignment = usize::try_from(format.row_bytes_alignment)
        .map_err(|_| crate::Error::parse(ErrorKind::Image, "invalid row alignment"))?
        / 2;
    let channels = match image.layout {
        PixelLayout::Rgb => 3usize,
        PixelLayout::Rgba => 4usize,
    };
    let row_len = image
        .width
        .checked_mul(channels)
        .ok_or_else(|| crate::Error::parse(ErrorKind::Image, "source row overflow"))?;
    let required = image
        .height
        .checked_sub(1)
        .and_then(|n| n.checked_mul(image.row_stride))
        .and_then(|n| n.checked_add(row_len));
    if width == 0
        || height == 0
        || image.width == 0
        || image.height == 0
        || image.row_stride < row_len
        || required.is_none_or(|n| n > image.pixels.len())
        || horizontal_padding
            .checked_add(image.width)
            .is_none_or(|n| n > width)
        || vertical_padding
            .checked_add(image.height)
            .is_none_or(|n| n > height)
    {
        return Err(crate::Error::parse(
            ErrorKind::Image,
            "invalid thumbnail dimensions or pixel buffer",
        ));
    }
    let aligned = if alignment == 0 {
        width
    } else {
        width
            .checked_add((alignment - width % alignment) % alignment)
            .ok_or_else(|| crate::Error::parse(ErrorKind::Image, "thumbnail row overflow"))?
    };
    if recursive && width != height {
        return Err(crate::Error::parse(
            ErrorKind::Image,
            "recursive RGB555 requires a square canvas",
        ));
    }
    let size = aligned
        .checked_mul(height)
        .and_then(|n| n.checked_mul(2))
        .filter(|n| *n < u32::MAX as usize)
        .ok_or_else(|| crate::Error::parse(ErrorKind::Image, "thumbnail size overflow"))?;
    let mut output = Vec::new();
    output
        .try_reserve_exact(size)
        .map_err(|_| crate::Error::parse(ErrorKind::Image, "unable to allocate thumbnail"))?;
    let pixel = |rgb: &[u8], alpha_bit: u16| -> u16 {
        let r = u16::from(rgb[0] >> 3);
        let b = u16::from(rgb[2] >> 3);
        if rgb555 {
            (alpha_bit << 15) | (r << 10) | (u16::from(rgb[1] >> 3) << 5) | b
        } else {
            (r << 11) | (u16::from(rgb[1] >> 2) << 5) | b
        }
    };
    let background = pixel(&format.back_color, u16::from(format.back_color[3] & 1));
    for y in 0..height {
        for x in 0..aligned {
            let packed = if y >= vertical_padding
                && y - vertical_padding < image.height
                && x >= horizontal_padding
                && x - horizontal_padding < image.width
            {
                let offset =
                    (y - vertical_padding) * image.row_stride + (x - horizontal_padding) * channels;
                pixel(&image.pixels[offset..offset + channels], 1)
            } else {
                background
            };
            let bytes = if little {
                packed.to_le_bytes()
            } else {
                packed.to_be_bytes()
            };
            output.extend_from_slice(&bytes);
        }
    }
    if recursive {
        fn rearrange(
            source: &[u8],
            target: &mut [u8],
            dest: usize,
            stride: usize,
            x: usize,
            y: usize,
            side: usize,
        ) {
            if side == 1 {
                let offset = (y * stride + x) * 2;
                target[dest * 2..dest * 2 + 2].copy_from_slice(&source[offset..offset + 2]);
            } else {
                let half = side / 2;
                let area = half * half;
                rearrange(source, target, dest, stride, x, y, half);
                rearrange(source, target, dest + area, stride, x, y + half, half);
                rearrange(source, target, dest + 2 * area, stride, x + half, y, half);
                rearrange(
                    source,
                    target,
                    dest + 3 * area,
                    stride,
                    x + half,
                    y + half,
                    half,
                );
            }
        }
        let mut reordered = Vec::new();
        reordered.try_reserve_exact(size).map_err(|_| {
            crate::Error::parse(ErrorKind::Image, "unable to allocate recursive thumbnail")
        })?;
        // C allocates only width*height pixels but reports an aligned size.
        // Zero-initialize the full reported slot instead of reading past it.
        reordered.resize(size, 0);
        rearrange(&output, &mut reordered, 0, aligned, 0, 0, width);
        Ok(reordered)
    } else {
        Ok(output)
    }
}

/// Binary byte order used by iTunesDB/ArtworkDB-style records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ByteOrder {
    #[default]
    Little,
    Big,
}

impl ByteOrder {
    /// Numeric value matching GLib's `G_LITTLE_ENDIAN` / `G_BIG_ENDIAN`.
    pub fn as_glib_value(self) -> i32 {
        match self {
            Self::Little => 1234,
            Self::Big => 4321,
        }
    }

    fn u32_at(self, data: &[u8], off: usize) -> Option<u32> {
        let bytes: [u8; 4] = data.get(off..off + 4)?.try_into().ok()?;
        Some(match self {
            Self::Little => u32::from_le_bytes(bytes),
            Self::Big => u32::from_be_bytes(bytes),
        })
    }

    fn i32_at(self, data: &[u8], off: usize) -> Option<i32> {
        self.u32_at(data, off).map(|value| value as i32)
    }

    fn i16_at(self, data: &[u8], off: usize) -> Option<i16> {
        let bytes: [u8; 2] = data.get(off..off + 2)?.try_into().ok()?;
        Some(match self {
            Self::Little => i16::from_le_bytes(bytes),
            Self::Big => i16::from_be_bytes(bytes),
        })
    }

    fn magic_matches(self, data: &[u8], magic: &[u8; 4]) -> bool {
        let Some(bytes) = data.get(..4) else {
            return false;
        };
        match self {
            Self::Little => bytes == magic,
            Self::Big => bytes == [magic[3], magic[2], magic[1], magic[0]],
        }
    }
}

/// Thumbnail metadata for one image item stored on an iPod.
///
/// Mirrors the fields populated by `ipod_image_new_from_mhni()`.
#[derive(Debug, Clone, PartialEq)]
pub struct IpodImageItem {
    pub format: ArtworkFormat,
    pub offset: u32,
    pub size: u32,
    pub width: i16,
    pub height: i16,
    pub horizontal_padding: i16,
    pub vertical_padding: i16,
}

/// Return the byte order used by one libgpod thumbnail pixel format.
///
/// Mirrors `itdb_thumb_get_byteorder()` in `itdb_thumb.c`.
pub fn thumb_format_byte_order(format: ThumbFormat) -> ByteOrder {
    match format {
        ThumbFormat::UyvyLe
        | ThumbFormat::I420Le
        | ThumbFormat::Rgb565Le
        | ThumbFormat::Rgb565Le90
        | ThumbFormat::Rgb555Le
        | ThumbFormat::Rgb555Le90
        | ThumbFormat::RecRgb555Le
        | ThumbFormat::RecRgb555Le90
        | ThumbFormat::Rgb888Le
        | ThumbFormat::Rgb888Le90
        | ThumbFormat::ExperimentalLe => ByteOrder::Little,
        ThumbFormat::UyvyBe
        | ThumbFormat::I420Be
        | ThumbFormat::Rgb565Be
        | ThumbFormat::Rgb565Be90
        | ThumbFormat::Rgb555Be
        | ThumbFormat::Rgb555Be90
        | ThumbFormat::RecRgb555Be
        | ThumbFormat::RecRgb555Be90
        | ThumbFormat::Rgb888Be
        | ThumbFormat::Rgb888Be90
        | ThumbFormat::ExperimentalBe => ByteOrder::Big,
    }
}

/// Return true for thumbnail formats whose libgpod enum name ends in `_90`.
pub fn thumb_format_is_rotated(format: ThumbFormat) -> bool {
    matches!(
        format,
        ThumbFormat::Rgb565Le90
            | ThumbFormat::Rgb565Be90
            | ThumbFormat::Rgb555Le90
            | ThumbFormat::Rgb555Be90
            | ThumbFormat::RecRgb555Le90
            | ThumbFormat::RecRgb555Be90
            | ThumbFormat::Rgb888Le90
            | ThumbFormat::Rgb888Be90
    )
}

/// Resolve an artwork/photo format ID using libgpod's cover-art-first order.
///
/// Mirrors `image_format_from_id()` in `db-image-parser.c`: cover-art formats
/// are searched first, then photo formats. Chapter-image formats are not part
/// of the original lookup.
pub fn image_format_from_id(
    capabilities: &DeviceCapabilities<'_>,
    format_id: i32,
) -> Option<ArtworkFormat> {
    capabilities
        .cover_art_formats()
        .into_iter()
        .find(|format| format.format_id == format_id)
        .or_else(|| {
            capabilities
                .photo_formats()
                .into_iter()
                .find(|format| format.format_id == format_id)
        })
}

/// Parse one `mhni` header into iPod thumbnail metadata.
///
/// Returns `Ok(None)` when the `format_id` is unknown, matching libgpod's
/// warning-and-null behavior in `ipod_image_new_from_mhni()`.
pub fn ipod_image_from_mhni(
    mhni: &[u8],
    capabilities: &DeviceCapabilities<'_>,
    byte_order: ByteOrder,
) -> Result<Option<IpodImageItem>> {
    const MHNI_HEADER_MIN_LEN: usize = 36;

    if mhni.len() < MHNI_HEADER_MIN_LEN {
        return Err(image_err("mhni header is truncated"));
    }
    if !byte_order.magic_matches(mhni, b"mhni") {
        return Err(image_err("missing mhni magic"));
    }

    let header_len = byte_order
        .u32_at(mhni, 4)
        .ok_or_else(|| image_err("missing mhni header length"))?;
    if header_len < MHNI_HEADER_MIN_LEN as u32 {
        return Err(image_err("mhni header length is too small"));
    }

    let raw_format_id = byte_order
        .i32_at(mhni, 16)
        .ok_or_else(|| image_err("missing mhni format id"))?;
    let format_id = raw_format_id as i16 as i32;
    let Some(format) = image_format_from_id(capabilities, format_id) else {
        return Ok(None);
    };

    Ok(Some(IpodImageItem {
        format,
        offset: byte_order
            .u32_at(mhni, 20)
            .ok_or_else(|| image_err("missing mhni ithmb offset"))?,
        size: byte_order
            .u32_at(mhni, 24)
            .ok_or_else(|| image_err("missing mhni image size"))?,
        vertical_padding: byte_order
            .i16_at(mhni, 28)
            .ok_or_else(|| image_err("missing mhni vertical padding"))?,
        horizontal_padding: byte_order
            .i16_at(mhni, 30)
            .ok_or_else(|| image_err("missing mhni horizontal padding"))?,
        height: byte_order
            .i16_at(mhni, 32)
            .ok_or_else(|| image_err("missing mhni image height"))?,
        width: byte_order
            .i16_at(mhni, 34)
            .ok_or_else(|| image_err("missing mhni image width"))?,
    }))
}

fn image_err(message: impl Into<String>) -> Error {
    Error::parse(ErrorKind::Image, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DeviceCapabilities, IpodGeneration};

    #[test]
    fn yuv_padding_matches_black_canvas_and_respects_rgb_stride() {
        let pixels = [255, 0, 0, 0, 255, 0, 99, 99, 0, 0, 255, 255, 255, 255];
        let image = ThumbnailPixels {
            pixels: &pixels,
            width: 2,
            height: 2,
            row_stride: 8,
            layout: PixelLayout::Rgb,
        };
        let mut canvas = vec![0u8; 6 * 4 * 3];
        for y in 0..2 {
            let dest = ((y + 1) * 6 + 2) * 3;
            canvas[dest..dest + 6].copy_from_slice(&pixels[y * 8..y * 8 + 6]);
        }
        let full = ThumbnailPixels {
            pixels: &canvas,
            width: 6,
            height: 4,
            row_stride: 18,
            layout: PixelLayout::Rgb,
        };
        for pixel_format in [ThumbFormat::I420Le, ThumbFormat::UyvyBe] {
            let mut format = packing_format(pixel_format);
            format.width = 6;
            format.height = 4;
            assert_eq!(
                pack_yuv_thumbnail(&image, &format, 2, 1).unwrap(),
                pack_yuv_thumbnail(&full, &format, 0, 0).unwrap()
            );
        }
    }

    #[test]
    fn uyvy_odd_width_rejected_but_odd_image_fits_even_canvas() {
        let pixels = [255u8; 3 * 3 * 2];
        let image = ThumbnailPixels {
            pixels: &pixels,
            width: 3,
            height: 2,
            row_stride: 9,
            layout: PixelLayout::Rgb,
        };
        let mut format = packing_format(ThumbFormat::UyvyBe);
        format.width = 3;
        format.height = 2;
        assert!(pack_yuv_thumbnail(&image, &format, 0, 0).is_err());
        format.width = 4;
        assert_eq!(pack_yuv_thumbnail(&image, &format, 0, 0).unwrap().len(), 16);
    }

    #[test]
    fn padded_uyvy_canvas_encodes_odd_dimensions_without_overlapping_fields() {
        let pixels = [255, 0, 0, 0, 255, 0, 0, 0, 255];
        let image = ThumbnailPixels {
            pixels: &pixels,
            width: 3,
            height: 1,
            row_stride: 9,
            layout: PixelLayout::Rgb,
        };
        for pixel_format in [ThumbFormat::UyvyLe, ThumbFormat::UyvyBe] {
            let mut format = packing_format(pixel_format);
            format.width = 3;
            format.height = 1;
            let packed = pack_uyvy_padded_canvas(&image, &format, 0, 0).unwrap();
            assert_eq!(
                (
                    packed.logical_width,
                    packed.logical_height,
                    packed.stored_width,
                    packed.stored_height
                ),
                (3, 1, 4, 2)
            );
            assert_eq!(
                packed.bytes,
                [90, 82, 240, 144, 240, 41, 110, 16, 128, 16, 128, 16, 128, 16, 128, 16]
            );
            assert!(pack_uyvy_padded_canvas(&image, &format, 1, 0).is_err());
        }
    }

    #[test]
    fn logical_uyvy_builder_uses_physical_size_and_logical_metadata() {
        let pixels = [255, 0, 0, 0, 255, 0, 0, 0, 255];
        let image = ThumbnailPixels {
            pixels: &pixels,
            width: 3,
            height: 1,
            row_stride: 9,
            layout: PixelLayout::Rgb,
        };
        let mut format = packing_format(ThumbFormat::UyvyBe);
        format.width = 4;
        format.height = 2;
        format.padding = 20;
        let mut writer = IthmbBuilder::new(format, 1, IthmbKind::Artwork).unwrap();
        assert!(writer.push_logical_uyvy(&image, 2, 1).is_err());
        assert!(writer.as_bytes().is_empty());
        let first = writer.push_logical_uyvy(&image, 3, 1).unwrap();
        let second = writer.push_logical_uyvy(&image, 3, 1).unwrap();
        assert_eq!(
            (first.width, first.height, first.size, first.offset),
            (3, 1, 16, 0)
        );
        assert_eq!(second.offset, 20);
        assert_eq!(&writer.as_bytes()[16..20], &[0; 4]);
        assert_eq!(writer.as_bytes().len(), 40);
    }

    #[test]
    fn scaling_plan_matches_fit_crop_and_half_pixel_rounding() {
        let fit = thumbnail_scale_plan(400, 100, 100, 100, false).unwrap();
        assert_eq!(
            (fit.width, fit.height, fit.offset_x, fit.offset_y),
            (100, 25, 0, 0)
        );
        let crop = thumbnail_scale_plan(400, 100, 100, 100, true).unwrap();
        assert_eq!(
            (crop.width, crop.height, crop.offset_x, crop.offset_y),
            (100, 100, -150, 0)
        );
        let half = thumbnail_scale_plan(3, 2, 2, 2, true).unwrap();
        assert_eq!(half.offset_x, -1);
        assert!(thumbnail_scale_plan(0, 10, 10, 10, false).is_err());
    }

    #[test]
    fn right_angle_rotations_preserve_pixels_and_alpha() {
        let pixels = [
            1, 0, 0, 11, 2, 0, 0, 12, 9, 9, 9, 9, 3, 0, 0, 13, 4, 0, 0, 14, 9, 9, 9, 9, 5, 0, 0,
            15, 6, 0, 0, 16,
        ];
        let image = ThumbnailPixels {
            pixels: &pixels,
            width: 2,
            height: 3,
            row_stride: 12,
            layout: PixelLayout::Rgba,
        };
        for (rotation, expected) in [
            (ThumbnailRotation::None, vec![1, 2, 3, 4, 5, 6]),
            (
                ThumbnailRotation::Counterclockwise90,
                vec![2, 4, 6, 1, 3, 5],
            ),
            (ThumbnailRotation::HalfTurn, vec![6, 5, 4, 3, 2, 1]),
            (
                ThumbnailRotation::Counterclockwise270,
                vec![5, 3, 1, 6, 4, 2],
            ),
        ] {
            let result = rotate_thumbnail_pixels(&image, rotation).unwrap();
            assert_eq!(
                result
                    .pixels
                    .chunks_exact(4)
                    .map(|p| p[0])
                    .collect::<Vec<_>>(),
                expected
            );
            assert!(result.pixels.chunks_exact(4).all(|p| p[3] == p[0] + 10));
        }
        let invalid = ThumbnailPixels {
            row_stride: 7,
            ..image
        };
        assert!(rotate_thumbnail_pixels(&invalid, ThumbnailRotation::None).is_err());
    }

    fn packing_format(pixel_format: ThumbFormat) -> ArtworkFormat {
        ArtworkFormat {
            format_id: 1,
            width: 3,
            height: 2,
            format: pixel_format,
            padding: 0,
            crop: false,
            rotation: 0,
            back_color: [0, 0, 255, 0],
            display_width: 0,
            interlaced: false,
            color_adjustment: 0,
            gamma: 1.0,
            associated_format: 0,
            row_bytes_alignment: 8,
        }
    }

    #[test]
    fn ithmb_padded_slots_crop_and_seek() {
        let mut format = packing_format(ThumbFormat::Rgb565Be);
        format.height = 3;
        format.padding = 32;
        let mut file = IthmbBuilder::new(format.clone(), 1, IthmbKind::Photo).unwrap();
        let mut source = OwnedThumbnailPixels {
            pixels: vec![0, 0, 0],
            width: 1,
            height: 1,
            layout: PixelLayout::Rgb,
        };
        file.push(&source.as_view()).unwrap();
        source.pixels = vec![255, 131, 7];
        let item = file.push(&source.as_view()).unwrap();
        assert_eq!((item.offset, item.size), (32, 24));
        let image = item.image_item(&format).unwrap();
        let decoded = image.decode_ithmb(file.as_bytes()).unwrap();
        assert_eq!((decoded.width, decoded.height), (1, 1));
        assert_eq!(decoded.pixels, [248, 128, 0]);
        assert_eq!(
            image
                .read_ithmb(&mut std::io::Cursor::new(file.as_bytes()))
                .unwrap(),
            decoded
        );
        assert!(image.decode_ithmb(&file.as_bytes()[..55]).is_err());
        format.format_id += 1;
        assert!(item.image_item(&format).is_err());
    }

    #[test]
    fn ithmb_signed_crop_and_invalid_records() {
        let mut item = IpodImageItem {
            format: packing_format(ThumbFormat::Rgb555Le90),
            width: 5,
            height: 3,
            horizontal_padding: -2,
            vertical_padding: 1,
            offset: 0,
            size: 16,
        };
        let mut data = [0; 16];
        data[8..14].copy_from_slice(&[0, 252, 224, 131, 31, 128]);
        let decoded = item.decode_ithmb(&data).unwrap();
        assert_eq!((decoded.width, decoded.height), (3, 1));
        assert_eq!(
            item.decoded_rgb_dimensions().unwrap(),
            (decoded.width, decoded.height)
        );
        assert_eq!(decoded.pixels, [248, 0, 0, 0, 248, 0, 0, 0, 248]);
        item.horizontal_padding = i16::MIN;
        assert!(item.decoded_rgb_dimensions().is_err());
        assert!(item.decode_ithmb(&data).is_err());
        item.horizontal_padding = 0;
        item.offset = u32::MAX;
        assert!(item.decode_ithmb(&data).is_err());
        item.offset = 0;
        item.size = 15;
        assert!(item.decode_ithmb(&data).is_err());
        item.format.width = i32::MAX;
        item.format.height = i32::MAX;
        assert!(item.decode_ithmb(&data).is_err());
    }

    #[test]
    fn ithmb_rejects_invalid_layouts_before_reading_pixels() {
        for (encoding, w, h) in [
            (ThumbFormat::UyvyBe, 3, 2),
            (ThumbFormat::RecRgb555Le, 3, 3),
            (ThumbFormat::RecRgb555Be, 4, 2),
            (ThumbFormat::ExperimentalLe, 2, 2),
        ] {
            let mut format = packing_format(encoding);
            format.width = w;
            format.height = h;
            format.row_bytes_alignment = 0;
            let item = IpodImageItem {
                format,
                offset: 1,
                size: (w * h * 2) as u32,
                width: w as i16,
                height: h as i16,
                horizontal_padding: 0,
                vertical_padding: 0,
            };
            let mut input = std::io::Cursor::new([0u8; 32]);
            assert!(item.read_ithmb(&mut input).is_err(), "{encoding:?}");
            assert_eq!(input.position(), 0);
        }
    }

    #[test]
    fn ithmb_recursive_quadrants_and_rgb888_byte_order() {
        let mut item = IpodImageItem {
            format: packing_format(ThumbFormat::RecRgb555Be),
            width: 2,
            height: 2,
            horizontal_padding: 0,
            vertical_padding: 0,
            offset: 0,
            size: 8,
        };
        item.format.width = 2;
        item.format.row_bytes_alignment = 0;
        let rgb = item
            .decode_ithmb(&[124, 0, 0, 31, 3, 224, 127, 255])
            .unwrap();
        assert_eq!(rgb.pixels, [248, 0, 0, 0, 248, 0, 0, 0, 248, 248, 248, 248]);
        item.format.height = 1;
        item.height = 1;
        for (format, data) in [
            (ThumbFormat::Rgb888Be, [255, 1, 2, 3, 0, 4, 5, 6]),
            (ThumbFormat::Rgb888Le90, [3, 2, 1, 255, 6, 5, 4, 0]),
        ] {
            item.format.format = format;
            assert_eq!(item.decode_ithmb(&data).unwrap().pixels, [1, 2, 3, 4, 5, 6]);
        }
    }

    #[test]
    fn packs_rgb565_with_background_alignment_and_endianness() {
        let pixels = [255, 0, 0, 0, 255, 0];
        let image = ThumbnailPixels {
            pixels: &pixels,
            width: 2,
            height: 1,
            row_stride: 6,
            layout: PixelLayout::Rgb,
        };
        let le = pack_rgb_thumbnail(&image, &packing_format(ThumbFormat::Rgb565Le), 1, 0).unwrap();
        assert_eq!(
            le,
            [0x1f, 0, 0, 0xf8, 0xe0, 7, 0x1f, 0, 0x1f, 0, 0x1f, 0, 0x1f, 0, 0x1f, 0]
        );
        let be = pack_rgb_thumbnail(&image, &packing_format(ThumbFormat::Rgb565Be), 1, 0).unwrap();
        assert!(le
            .chunks_exact(2)
            .zip(be.chunks_exact(2))
            .all(|(a, b)| a[0] == b[1] && a[1] == b[0]));
    }

    #[test]
    fn packs_rgb555_ignoring_source_alpha_and_checks_buffers() {
        let pixels = [255, 0, 0, 0];
        let image = ThumbnailPixels {
            pixels: &pixels,
            width: 1,
            height: 1,
            row_stride: 4,
            layout: PixelLayout::Rgba,
        };
        let packed =
            pack_rgb_thumbnail(&image, &packing_format(ThumbFormat::Rgb555Be), 1, 0).unwrap();
        assert_eq!(&packed[..4], &[0, 0x1f, 0xfc, 0]);
        let truncated = ThumbnailPixels {
            pixels: &pixels[..3],
            ..image
        };
        assert!(
            pack_rgb_thumbnail(&truncated, &packing_format(ThumbFormat::Rgb555Le), 0, 0).is_err()
        );
        assert!(pack_rgb_thumbnail(&image, &packing_format(ThumbFormat::Rgb555Le), 3, 0).is_err());
        assert!(pack_rgb_thumbnail(&image, &packing_format(ThumbFormat::UyvyLe), 0, 0).is_err());
    }

    #[test]
    fn ithmb_builder_preserves_slot_offsets_and_metadata() {
        let mut format = packing_format(ThumbFormat::Rgb565Le);
        format.padding = 20;
        let pixels = [255, 0, 0, 0, 255, 0];
        let image = ThumbnailPixels {
            pixels: &pixels,
            width: 2,
            height: 1,
            row_stride: 6,
            layout: PixelLayout::Rgb,
        };
        let mut writer = IthmbBuilder::new(format.clone(), 1, IthmbKind::Artwork).unwrap();
        let first = writer.push(&image).unwrap();
        let second = writer.push(&image).unwrap();
        assert_eq!((first.offset, first.size, second.offset), (0, 16, 20));
        assert_eq!(
            (
                first.width,
                first.height,
                first.horizontal_padding,
                first.vertical_padding
            ),
            (2, 1, 0, 0)
        );
        assert_eq!(writer.filename(), ":F1_1.ithmb");
        assert_eq!(&writer.as_bytes()[16..20], &[0; 4]);
        assert_eq!(&writer.as_bytes()[..16], &writer.as_bytes()[20..36]);
        let mut photo = IthmbBuilder::new(format.clone(), 2, IthmbKind::Photo).unwrap();
        assert_eq!(photo.push(&image).unwrap().filename, ":Thumbs:F1_2.ithmb");
        format.padding = 4;
        let mut invalid = IthmbBuilder::new(format, 1, IthmbKind::Artwork).unwrap();
        assert!(invalid.push(&image).is_err());
        assert!(invalid.as_bytes().is_empty());
    }

    fn push_u32_le(out: &mut Vec<u8>, value: u32) {
        out.extend_from_slice(&value.to_le_bytes());
    }

    fn push_i16_le(out: &mut Vec<u8>, value: i16) {
        out.extend_from_slice(&value.to_le_bytes());
    }

    fn mhni(format_id: u32) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"mhni");
        push_u32_le(&mut out, 36);
        push_u32_le(&mut out, 36);
        push_u32_le(&mut out, 0);
        push_u32_le(&mut out, format_id);
        push_u32_le(&mut out, 0x1020_3040);
        push_u32_le(&mut out, 4096);
        push_i16_le(&mut out, 3);
        push_i16_le(&mut out, 5);
        push_i16_le(&mut out, 56);
        push_i16_le(&mut out, 56);
        out
    }

    #[test]
    fn thumb_byte_order_matches_libgpod_switch() {
        assert_eq!(
            thumb_format_byte_order(ThumbFormat::Rgb565Le),
            ByteOrder::Little
        );
        assert_eq!(
            thumb_format_byte_order(ThumbFormat::Rgb565Be90),
            ByteOrder::Big
        );
        assert_eq!(ByteOrder::Little.as_glib_value(), 1234);
        assert_eq!(ByteOrder::Big.as_glib_value(), 4321);
    }

    #[test]
    fn rotated_formats_are_detected_from_enum_variant() {
        assert!(thumb_format_is_rotated(ThumbFormat::Rgb888Le90));
        assert!(!thumb_format_is_rotated(ThumbFormat::Rgb888Le));
    }

    #[test]
    fn parses_mhni_using_cover_art_format_lookup() {
        let caps = DeviceCapabilities::new(IpodGeneration::Photo);
        let item = ipod_image_from_mhni(&mhni(1017), &caps, ByteOrder::Little)
            .unwrap()
            .unwrap();

        assert_eq!(item.format.format_id, 1017);
        assert_eq!(item.offset, 0x1020_3040);
        assert_eq!(item.size, 4096);
        assert_eq!(item.width, 56);
        assert_eq!(item.height, 56);
        assert_eq!(item.horizontal_padding, 5);
        assert_eq!(item.vertical_padding, 3);
    }

    #[test]
    fn unknown_mhni_format_returns_none() {
        let caps = DeviceCapabilities::new(IpodGeneration::Photo);
        assert!(ipod_image_from_mhni(&mhni(9999), &caps, ByteOrder::Little)
            .unwrap()
            .is_none());
    }

    #[test]
    fn rejects_truncated_mhni_header() {
        let caps = DeviceCapabilities::new(IpodGeneration::Photo);
        let err = ipod_image_from_mhni(b"mhni", &caps, ByteOrder::Little).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::Image);
    }
}
