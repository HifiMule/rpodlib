// SPDX-License-Identifier: LGPL-2.1-or-later
//
// Copyright (C) 2026 rpodlib contributors.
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

//! Scales thumbnails given as pixels, where GdkPixbuf is not configured.
use super::{
    image_err, rotate_thumbnail_pixels, thumbnail_scale_plan, GdkThumbnailProcessor,
    OwnedThumbnailPixels, PixelLayout, ThumbnailRotation,
};
use crate::{ArtworkFormat, Result, Thumb};

/// What turns pending thumbnails into pixels of a device format.
#[derive(Clone, Copy)]
pub(crate) enum ThumbnailScaler<'a> {
    Gdk(&'a GdkThumbnailProcessor),
    /// Only for thumbnails given as pixels.
    BuiltIn,
}

impl ThumbnailScaler<'_> {
    pub(crate) fn transform_thumb(
        self,
        thumb: &Thumb,
        format: &ArtworkFormat,
    ) -> Result<OwnedThumbnailPixels> {
        match (self, thumb) {
            (Self::Gdk(processor), _) => processor.transform_thumb(thumb, format),
            (Self::BuiltIn, Thumb::Pixbuf { pixels, rotation }) => {
                let angle = if *rotation == 0 {
                    pixels.exif_rotation
                } else {
                    *rotation
                };
                let rotation = match angle {
                    0 => return scale(&pixels.image, format),
                    90 => ThumbnailRotation::Counterclockwise90,
                    180 => ThumbnailRotation::HalfTurn,
                    270 => ThumbnailRotation::Counterclockwise270,
                    _ => return Err(image_err("rotation must be 0, 90, 180 or 270")),
                };
                let rotated = rotate_thumbnail_pixels(&pixels.image.as_view(), rotation)?;
                scale(&rotated, format)
            }
            (Self::BuiltIn, _) => Err(image_err("encoded thumbnails require GdkPixbuf")),
        }
    }
}

/// Source pixels and their weights for each target pixel along one axis. A
/// triangle as wide as a target pixel: bilinear when enlarging, and an
/// average of all covered pixels when reducing.
fn weights(source: usize, target: usize, offset: f64, scale: f64) -> Vec<(usize, Vec<f32>)> {
    let radius = (1.0 / scale).max(1.0);
    (0..target)
        .map(|position| {
            let center = (position as f64 + 0.5 - offset) / scale - 0.5;
            let first = (center - radius).ceil().clamp(0.0, (source - 1) as f64) as usize;
            let last = (center + radius).floor().clamp(0.0, (source - 1) as f64) as usize;
            let weight = |at: usize| (1.0 - (at as f64 - center).abs() / radius).max(0.0);
            let mut weights: Vec<f64> = (first..=last.max(first)).map(weight).collect();
            let sum: f64 = weights.iter().sum();
            if sum > 0.0 {
                weights.iter_mut().for_each(|weight| *weight /= sum);
            } else {
                let even = 1.0 / weights.len() as f64;
                weights.fill(even);
            }
            (first, weights.iter().map(|&weight| weight as f32).collect())
        })
        .collect()
}

fn scale(image: &OwnedThumbnailPixels, format: &ArtworkFormat) -> Result<OwnedThumbnailPixels> {
    let size = |value: usize| u32::try_from(value).map_err(|_| image_err("image is too large"));
    let target = |value: i32| u32::try_from(value).map_err(|_| image_err("invalid target size"));
    let plan = thumbnail_scale_plan(
        size(image.width)?,
        size(image.height)?,
        target(format.width)?,
        target(format.height)?,
        format.crop,
    )?;
    let channels = match image.layout {
        PixelLayout::Rgb => 3,
        PixelLayout::Rgba => 4,
    };
    let (width, height) = (plan.width as usize, plan.height as usize);
    let columns = weights(image.width, width, plan.offset_x.into(), plan.scale_x);
    let rows = weights(image.height, height, plan.offset_y.into(), plan.scale_y);
    // Columns first, and only for the rows that are used.
    let mut narrow = vec![0f32; width * image.height * channels];
    let row_length = image.width * channels;
    for (source, output) in image
        .pixels
        .chunks_exact(row_length)
        .zip(narrow.chunks_exact_mut(width * channels))
    {
        for ((first, weights), pixel) in columns.iter().zip(output.chunks_exact_mut(channels)) {
            let covered = source[first * channels..].chunks_exact(channels);
            for (weight, from) in weights.iter().zip(covered) {
                for (to, &from) in pixel.iter_mut().zip(from) {
                    *to += weight * f32::from(from);
                }
            }
        }
    }
    let mut pixels = Vec::with_capacity(width * height * channels);
    let mut line = vec![0f32; width * channels];
    for (first, weights) in &rows {
        line.fill(0.0);
        let covered = narrow[first * line.len()..].chunks_exact(width * channels);
        for (weight, from) in weights.iter().zip(covered) {
            for (to, from) in line.iter_mut().zip(from) {
                *to += weight * from;
            }
        }
        pixels.extend(line.iter().map(|value| value.round() as u8));
    }
    Ok(OwnedThumbnailPixels {
        pixels,
        width,
        height,
        layout: image.layout,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn format(width: i32, height: i32, crop: bool) -> ArtworkFormat {
        let mut format = crate::DeviceCapabilities::new(crate::IpodGeneration::Video1)
            .cover_art_formats()
            .remove(0);
        (format.width, format.height, format.crop) = (width, height, crop);
        format
    }

    fn gray(width: usize, values: &[u8]) -> OwnedThumbnailPixels {
        OwnedThumbnailPixels {
            pixels: values.iter().flat_map(|&value| [value; 3]).collect(),
            width,
            height: values.len() / width,
            layout: PixelLayout::Rgb,
        }
    }

    fn levels(image: &OwnedThumbnailPixels) -> Vec<u8> {
        image.pixels.chunks_exact(3).map(|pixel| pixel[0]).collect()
    }

    #[test]
    fn sizes_and_levels_are_kept_at_every_scale() {
        for (width, height) in [(1, 1), (7, 7), (200, 200), (640, 640), (1000, 3), (3, 1000)] {
            let image = gray(width, &vec![137; width * height]);
            for crop in [false, true] {
                let scaled = scale(&image, &format(200, 100, crop)).unwrap();
                let plan =
                    thumbnail_scale_plan(width as u32, height as u32, 200, 100, crop).unwrap();
                assert_eq!(
                    (scaled.width, scaled.height),
                    (plan.width as usize, plan.height as usize)
                );
                assert!(scaled.pixels.iter().all(|&value| value == 137));
            }
        }
    }

    #[test]
    fn reducing_averages_and_the_same_size_changes_nothing() {
        // A fine pattern becomes its average, and not one of its two levels.
        let pattern: Vec<u8> = (0..64 * 64).map(|at| if (at + at / 64) % 2 == 0 { 0 } else { 200 }).collect();
        let small = scale(&gray(64, &pattern), &format(8, 8, false)).unwrap();
        assert!(levels(&small).iter().all(|value| (95..=105).contains(value)));
        let same = scale(&gray(64, &pattern), &format(64, 64, false)).unwrap();
        assert_eq!(levels(&same), pattern);
    }

    #[test]
    fn cropping_keeps_the_middle_and_rotation_turns() {
        let image = gray(4, &[0, 100, 100, 0, 0, 100, 100, 0]);
        let middle = scale(&image, &format(2, 2, true)).unwrap();
        assert_eq!(levels(&middle), [100; 4]);
        let thumb = Thumb::new_from_pixels(gray(2, &[10, 20])).unwrap();
        let Thumb::Pixbuf { pixels, .. } = thumb else { unreachable!() };
        for (rotation, expected) in [(90, [20, 10]), (180, [20, 10]), (270, [10, 20])] {
            let thumb = Thumb::Pixbuf { pixels: pixels.clone(), rotation };
            let size = if rotation == 180 { (2, 1) } else { (1, 2) };
            let turned = ThumbnailScaler::BuiltIn
                .transform_thumb(&thumb, &format(size.0, size.1, false))
                .unwrap();
            assert_eq!(levels(&turned), expected, "{rotation}");
        }
    }

    #[test]
    fn it_scales_as_gdk_pixbuf_does() {
        if std::env::var_os("RPODLIB_GDK_PIXBUF_PATH").is_none() {
            return;
        }
        let processor = GdkThumbnailProcessor::from_environment().unwrap();
        let values: Vec<u8> = (0..300 * 200)
            .map(|at| (128.0 + 100.0 * ((at % 300) as f64 / 17.0).sin() * ((at / 300) as f64 / 11.0).cos()) as u8)
            .collect();
        let thumb = Thumb::new_from_pixels(gray(300, &values)).unwrap();
        for format in [format(100, 100, false), format(120, 120, true), format(450, 450, false)] {
            let ours = ThumbnailScaler::BuiltIn.transform_thumb(&thumb, &format).unwrap();
            let theirs = processor.transform_thumb(&thumb, &format).unwrap();
            assert_eq!((ours.width, ours.height), (theirs.width, theirs.height));
            let differences = ours.pixels.iter().zip(&theirs.pixels).map(|(a, b)| a.abs_diff(*b));
            let sum: u64 = differences.map(u64::from).sum();
            let mean = sum as f64 / ours.pixels.len() as f64;
            assert!(mean < 3.0, "{mean}");
        }
    }
}
