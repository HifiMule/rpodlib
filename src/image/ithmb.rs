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

//! Native .ithmb pixel decoding, following itdb_artwork.c.
use super::{
    image_err, thumb_format_byte_order, ByteOrder, IpodImageItem, OwnedThumbnailPixels, PixelLayout,
};
use crate::{ArtworkFormat, IpodThumbItem, Result, ThumbFormat};
use std::io::{ErrorKind, Read, Seek, SeekFrom};

impl IpodThumbItem {
    /// Resolve a stored thumbnail against the corresponding device format.
    pub fn image_item(&self, format: &ArtworkFormat) -> Result<IpodImageItem> {
        if self.format_id != format.format_id {
            return Err(image_err("thumbnail format ID mismatch"));
        }
        Ok(IpodImageItem {
            format: format.clone(),
            offset: self.offset,
            size: self.size,
            width: self.width,
            height: self.height,
            horizontal_padding: self.horizontal_padding,
            vertical_padding: self.vertical_padding,
        })
    }
}

impl IpodImageItem {
    /// Decode from an entire .ithmb file, applying the record offset and size.
    /// Returns tightly packed RGB in stored orientation without scaling.
    pub fn decode_ithmb(&self, file: &[u8]) -> Result<OwnedThumbnailPixels> {
        let data = file
            .get(self.offset as usize..)
            .and_then(|tail| tail.get(..self.size as usize))
            .ok_or_else(|| image_err("thumbnail record exceeds file"))?;
        Layout::new(self)?.decode(data)
    }

    /// Dimensions after validating the packed layout and visible crop.
    pub(crate) fn decoded_rgb_dimensions(&self) -> Result<(usize, usize)> {
        let layout = Layout::new(self)?;
        Ok((layout.width, layout.height))
    }

    /// Seek to this record and read only its packed pixels, excluding slot padding.
    pub fn read_ithmb(&self, file: &mut (impl Read + Seek)) -> Result<OwnedThumbnailPixels> {
        let layout = Layout::new(self)?;
        file.seek(SeekFrom::Start(self.offset.into()))?;
        // Allocate exactly the validated record size; read_to_end can grow
        // its capacity beyond the bytes promised by the memory plan.
        let mut data = Vec::new();
        let size = self.size as usize;
        data.try_reserve_exact(size)
            .map_err(|_| image_err("unable to allocate packed thumbnail record"))?;
        data.resize(size, 0);
        if let Err(error) = file.read_exact(&mut data) {
            return Err(if error.kind() == ErrorKind::UnexpectedEof {
                image_err("truncated thumbnail record")
            } else {
                error.into()
            });
        }
        layout.decode(&data)
    }
}

#[derive(Clone, Copy)]
enum Encoding {
    Rgb565,
    Rgb555,
    Recursive,
    Rgb888,
    Uyvy,
    I420,
}

struct Layout {
    encoding: Encoding,
    little: bool,
    stride: usize,
    area: usize,
    x: usize,
    y: usize,
    width: usize,
    height: usize,
}

fn visible_axis(canvas: usize, extent: i16, padding: i16) -> Result<(usize, usize)> {
    let start = padding.max(0) as usize;
    let visible = i32::from(extent) - i32::from(padding).abs();
    if visible <= 0 || start >= canvas {
        return Err(image_err("empty thumbnail crop"));
    }
    Ok((start, (visible as usize).min(canvas - start)))
}

impl Layout {
    fn new(item: &IpodImageItem) -> Result<Self> {
        use ThumbFormat::*;
        let f = &item.format;
        if f.width <= 0 || f.height <= 0 || f.row_bytes_alignment < 0 {
            return Err(image_err("invalid thumbnail canvas"));
        }
        let (w, h) = (f.width as usize, f.height as usize);
        let (x, width) = visible_axis(w, item.width, item.horizontal_padding)?;
        let (y, height) = visible_axis(h, item.height, item.vertical_padding)?;
        let encoding = match f.format {
            Rgb565Le | Rgb565Be | Rgb565Le90 | Rgb565Be90 => Encoding::Rgb565,
            Rgb555Le | Rgb555Be | Rgb555Le90 | Rgb555Be90 => Encoding::Rgb555,
            RecRgb555Le | RecRgb555Be | RecRgb555Le90 | RecRgb555Be90 => {
                if w != h || !w.is_power_of_two() {
                    return Err(image_err("recursive RGB555 requires a power-of-two square"));
                }
                Encoding::Recursive
            }
            Rgb888Le | Rgb888Be | Rgb888Le90 | Rgb888Be90 => Encoding::Rgb888,
            UyvyLe | UyvyBe => Encoding::Uyvy,
            I420Le | I420Be => Encoding::I420,
            ExperimentalLe | ExperimentalBe => {
                return Err(image_err("experimental thumbnail format"))
            }
        };
        let mut stride = w;
        let bytes = match encoding {
            Encoding::Rgb888 => 4,
            Encoding::I420 | Encoding::Uyvy => {
                if matches!(encoding, Encoding::Uyvy) && !w.is_multiple_of(2) {
                    return Err(image_err("UYVY requires even width"));
                }
                2
            }
            _ => {
                let align = (f.row_bytes_alignment as usize / 2).max(1);
                stride = w.div_ceil(align) * align;
                2
            }
        };
        if stride.checked_mul(h).and_then(|n| n.checked_mul(bytes)) != Some(item.size as usize) {
            return Err(image_err("thumbnail size does not match device format"));
        }
        // Odd canvas sizes can overlap chroma planes or fields in libgpod.
        // Match the writer when all accessed bytes remain inside the record.
        if matches!(encoding, Encoding::I420) {
            super::check_i420_chroma(w, h, w * h, item.size as usize)?;
        }
        Ok(Self {
            encoding,
            little: thumb_format_byte_order(f.format) == ByteOrder::Little,
            stride,
            area: w * h,
            x,
            y,
            width,
            height,
        })
    }

    fn rgb_len(&self) -> Result<usize> {
        self.width
            .checked_mul(self.height)
            .and_then(|n| n.checked_mul(3))
            .ok_or_else(|| image_err("thumbnail size overflow"))
    }

    fn decode(&self, data: &[u8]) -> Result<OwnedThumbnailPixels> {
        let mut pixels = Vec::new();
        pixels
            .try_reserve_exact(self.rgb_len()?)
            .map_err(|_| image_err("unable to allocate thumbnail pixels"))?;
        for y in self.y..self.y + self.height {
            for x in self.x..self.x + self.width {
                pixels.extend_from_slice(&self.pixel(data, x, y));
            }
        }
        Ok(OwnedThumbnailPixels {
            pixels,
            width: self.width,
            height: self.height,
            layout: PixelLayout::Rgb,
        })
    }

    // Layout validation bounds every address against the complete packed canvas.
    fn pixel(&self, data: &[u8], x: usize, y: usize) -> [u8; 3] {
        let i = y * self.stride + x;
        match self.encoding {
            Encoding::Rgb888 => {
                let p = &data[4 * i..];
                if self.little {
                    [p[2], p[1], p[0]]
                } else {
                    [p[1], p[2], p[3]]
                }
            }
            Encoding::I420 => {
                let u = self.area + (y / 2) * (self.stride / 2) + x / 2;
                yuv(data[i], data[i], data[u], data[u + self.area / 4])
            }
            Encoding::Uyvy => {
                // Even rows precede odd rows. libgpod uses Y0 for both red channels.
                let pair = (y % 2) * self.area + (y / 2) * self.stride * 2 + (x / 2) * 4;
                let p = &data[pair..];
                yuv(p[1], p[1 + 2 * (x % 2)], p[0], p[2])
            }
            Encoding::Rgb565 | Encoding::Rgb555 | Encoding::Recursive => {
                let index = if matches!(self.encoding, Encoding::Recursive) {
                    quadrant_index(x, y)
                } else {
                    i
                };
                let pair = [data[2 * index], data[2 * index + 1]];
                let word = if self.little {
                    u16::from_le_bytes(pair)
                } else {
                    u16::from_be_bytes(pair)
                };
                let blue = ((word & 31) << 3) as u8;
                if matches!(self.encoding, Encoding::Rgb565) {
                    [
                        ((word >> 11) << 3) as u8,
                        (((word >> 5) & 63) << 2) as u8,
                        blue,
                    ]
                } else {
                    [
                        (((word >> 10) & 31) << 3) as u8,
                        (((word >> 5) & 31) << 3) as u8,
                        blue,
                    ]
                }
            }
        }
    }
}

// Recursive order: top left, bottom left, top right, bottom right.
fn quadrant_index(mut x: usize, mut y: usize) -> usize {
    let mut index = 0;
    let mut shift = 0;
    while x | y != 0 {
        index |= ((x & 1) * 2 + (y & 1)) << shift;
        shift += 2;
        x >>= 1;
        y >>= 1;
    }
    index
}

fn yuv(red_luma: u8, luma: u8, u: u8, v: u8) -> [u8; 3] {
    let y = (f64::from(luma) - 16.) * 1.164;
    let (u, v) = (f64::from(u) - 128., f64::from(v) - 128.);
    // The C limit8bit helper takes float after evaluating in double.
    let channel = |value: f64| value as f32 as u8;
    [
        channel((f64::from(red_luma) - 16.) * 1.164 + v * 1.596),
        channel(y - v * 0.813 - u * 0.391),
        channel(y + u * 2.018),
    ]
}
