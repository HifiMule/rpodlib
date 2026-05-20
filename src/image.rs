//! Image and thumbnail helpers ported from libgpod's artwork path.
//!
//! This module covers the bounded, format-level part of `db-image-parser.c`
//! and `itdb_thumb.c`: resolving `mhni` records to known device image formats
//! and exposing byte-order semantics for `ItdbThumbFormat`.

use crate::device::DeviceCapabilities;
use crate::sysinfo::{ArtworkFormat, ThumbFormat};
use crate::{Error, ErrorKind, Result};

/// Binary byte order used by iTunesDB/ArtworkDB-style records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ByteOrder {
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
